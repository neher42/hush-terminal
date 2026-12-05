//! The mouse over the terminal: selecting text, clicking in the command line,
//! the block buttons, ⌘-clicking links, scrolling and dropping files, and
//! handing clicks and scrolls to programs that asked for the mouse.

use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::TermMode;
use gpui::{
    Context, ExternalPaths, Modifiers, ModifiersChangedEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, ScrollWheelEvent, Window,
};
use hush_complete::paths::{escape_shell_word, shell_path};

use super::TerminalView;
use crate::blocks;
use crate::keys::{self, Mods};
use crate::links::Link;
use crate::mouse::{self, Button, Gesture};

type Position = gpui::Point<Pixels>;

impl TerminalView {
    /// The grid cell under a window position, and which half of it.
    pub(super) fn point_at(&self, position: Position) -> Option<(Point, Side)> {
        let g = self.geometry?;
        let x = f32::from(position.x - g.origin.x) / f32::from(g.cell_width);
        let y = f32::from(position.y - g.origin.y) / f32::from(g.line_height);
        let col = x.max(0.0).min(f32::from(g.grid.cols) - 1.0);
        let row = y.max(0.0).min(f32::from(g.grid.rows) - 1.0) as i32;
        let side = if x - col.floor() > 0.5 {
            Side::Right
        } else {
            Side::Left
        };
        let offset = self.terminal.term.lock().grid().display_offset() as i32;
        Some((Point::new(Line(row - offset), Column(col as usize)), side))
    }

    /// The cell under a window position, counted from the top left of the screen.
    fn screen_cell(&self, position: Position) -> Option<mouse::Cell> {
        let g = self.geometry?;
        let x = f32::from(position.x - g.origin.x) / f32::from(g.cell_width);
        let y = f32::from(position.y - g.origin.y) / f32::from(g.line_height);
        Some(mouse::Cell {
            column: x.clamp(0.0, f32::from(g.grid.cols) - 1.0) as usize,
            row: y.clamp(0.0, f32::from(g.grid.rows) - 1.0) as usize,
        })
    }

    /// Hands a gesture to the running program if it asked for the mouse, and
    /// returns whether it did; Hush then leaves the gesture alone. Holding
    /// Shift keeps the mouse for selecting text, as in other terminals.
    fn report(&mut self, gesture: Gesture, position: Position, modifiers: &Modifiers) -> bool {
        let mode = self.mode();
        let owned = self.mouse_owner.is_some();
        if self.prompt.is_active() || (modifiers.shift && !owned) || !mouse::reports(mode, gesture)
        {
            return false;
        }
        let Some(cell) = self.screen_cell(position) else {
            return false;
        };
        if matches!(gesture, Gesture::Move(_)) && self.reported_cell == Some(cell) {
            return true;
        }
        self.reported_cell = Some(cell);
        let mods = Mods {
            ctrl: modifiers.control,
            alt: modifiers.alt,
            shift: modifiers.shift,
        };
        if let Some(bytes) = mouse::encode(gesture, mods, cell, mode) {
            self.terminal.write(&bytes);
        }
        true
    }

    /// Reports a press; the program then owns the gesture until the release.
    fn press(&mut self, event: &MouseDownEvent) -> bool {
        let Some(button) = Button::from_gpui(event.button) else {
            return false;
        };
        let reported = self.report(Gesture::Press(button), event.position, &event.modifiers);
        if reported {
            self.mouse_owner = Some(button);
        }
        reported
    }

    /// Reports the release of the button the program owns.
    fn release(&mut self, event: &MouseUpEvent) -> bool {
        let Some(button) = Button::from_gpui(event.button).filter(|b| self.mouse_owner == Some(*b))
        else {
            return false;
        };
        self.report(Gesture::Release(button), event.position, &event.modifiers);
        self.mouse_owner = None;
        self.reported_cell = None;
        true
    }

    /// The link under a window position, if any.
    fn link_under(&mut self, position: Position) -> Option<Link> {
        let (point, _) = self.point_at(position)?;
        let term = self.terminal.term.lock();
        self.links.link_at(&term, point)
    }

    /// Underlines the link under the mouse while ⌘ is held. Returns whether
    /// that changed.
    fn update_link(&mut self, command_held: bool) -> bool {
        let link = self
            .mouse
            .filter(|_| command_held)
            .and_then(|position| self.link_under(position));
        let changed = link != self.link;
        self.link = link;
        changed
    }

    /// Finds the block under the mouse. Returns whether it changed.
    pub(crate) fn update_hover(&mut self) -> bool {
        let hovered = self.mouse.and_then(|position| {
            let (point, _) = self.point_at(position)?;
            let term = self.terminal.term.lock();
            if term.mode().contains(TermMode::ALT_SCREEN) {
                return None;
            }
            let block = blocks::block_at(&term, point.line)?;
            let ran = self.blocks.get(block.id)?;
            (!ran.command.is_empty()).then_some(block)
        });
        let changed = hovered != self.hovered;
        self.hovered = hovered;
        changed
    }

    pub(super) fn mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus);
        if self.prompt.menu_open() {
            self.with_prompt(|prompt, env| {
                prompt.close_menu();
                prompt.render(env);
            });
        }
        if event.modifiers.platform {
            if let Some(link) = self.link_under(event.position) {
                cx.open_url(&link.target);
                return;
            }
        }
        if self.press(event) {
            return;
        }
        self.pressed = true;
        let Some((point, side)) = self.point_at(event.position) else {
            return;
        };
        let kind = match event.click_count {
            1 => None,
            2 => Some(SelectionType::Semantic),
            _ => Some(SelectionType::Lines),
        };
        let mut term = self.terminal.term.lock();
        term.selection = kind.map(|kind| Selection::new(kind, point, side));
        drop(term);
        self.drag_start = kind.is_none().then_some((point, side));
        cx.notify();
    }

    /// The middle and right buttons only matter to programs that asked for the mouse.
    pub(super) fn other_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus);
        self.press(event);
    }

    pub(super) fn other_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.release(event);
    }

    pub(super) fn mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mouse = Some(event.position);
        let hover_changed = self.update_hover();
        if self.update_link(event.modifiers.platform) || hover_changed {
            cx.notify();
        }
        let held = self.mouse_owner;
        if self.report(Gesture::Move(held), event.position, &event.modifiers) || held.is_some() {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) || !self.pressed {
            return;
        }
        let Some((point, side)) = self.point_at(event.position) else {
            return;
        };
        let mut term = self.terminal.term.lock();
        if term.selection.is_none() {
            let Some((start, start_side)) = self.drag_start else {
                return;
            };
            term.selection = Some(Selection::new(SelectionType::Simple, start, start_side));
        }
        if let Some(selection) = term.selection.as_mut() {
            selection.update(point, side);
        }
        cx.notify();
    }

    pub(super) fn mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.release(event) || !std::mem::take(&mut self.pressed) {
            return;
        }
        self.drag_start = None;
        let has_selection = self.terminal.term.lock().selection.is_some();
        if has_selection {
            self.with_prompt(|prompt, env| prompt.terminal_selection_changed(env));
        } else if let Some((point, _)) = self.point_at(event.position) {
            self.with_prompt(|prompt, env| {
                prompt.terminal_selection_changed(env);
                prompt.click(point, env);
            });
        }
        cx.notify();
    }

    pub(super) fn modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.update_link(event.modifiers.platform) {
            cx.notify();
        }
    }

    pub(super) fn scroll(
        &mut self,
        event: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(g) = self.geometry else {
            return;
        };
        let delta = f32::from(event.delta.pixel_delta(g.line_height).y);
        let lines = delta / f32::from(g.line_height) + self.scroll_remainder;
        self.scroll_remainder = lines.fract();
        let lines = lines.trunc() as i32;
        if lines == 0 {
            return;
        }
        let wheel = Gesture::Press(if lines > 0 {
            Button::WheelUp
        } else {
            Button::WheelDown
        });
        if self.report(wheel, event.position, &event.modifiers) {
            for _ in 1..lines.unsigned_abs() {
                self.report(wheel, event.position, &event.modifiers);
            }
            return;
        }
        let mode = self.mode();
        if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            // Full screen programs like less scroll with the arrow keys.
            let key = if lines > 0 { "up" } else { "down" };
            let app_cursor = mode.contains(TermMode::APP_CURSOR);
            if let Some(bytes) = keys::to_bytes(key, None, Mods::default(), app_cursor, false) {
                self.terminal
                    .write(&bytes.repeat(lines.unsigned_abs() as usize));
            }
        } else {
            self.terminal
                .term
                .lock()
                .scroll_display(Scroll::Delta(lines));
            if let Some(search) = &self.search {
                search.view_scrolled();
            }
        }
        self.update_hover();
        self.update_link(event.modifiers.platform);
        cx.notify();
    }

    pub(super) fn hover_changed(
        &mut self,
        hovered: &bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !hovered {
            self.mouse = None;
            self.update_hover();
            self.link = None;
            cx.notify();
        }
    }

    /// Files dropped on the terminal: their paths are typed at the prompt, or
    /// given to the running program, as Terminal.app does.
    pub(super) fn drop_paths(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus);
        let at_prompt = self.prompt.is_active();
        let words: Vec<String> = paths
            .paths()
            .iter()
            .map(|path| {
                let path = path.to_string_lossy();
                if at_prompt {
                    shell_path(&path, &self.cwd, &self.home)
                } else {
                    escape_shell_word(&path)
                }
            })
            .collect();
        if words.is_empty() {
            return;
        }
        self.paste(&format!("{} ", words.join(" ")));
        cx.notify();
    }
}
