//! A window, which is one tab: the title bar, the sidebar and the terminals.
//! Tabs are macOS window tabs, in macOS's tab bar (see tabs.rs).

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    div, point, prelude::*, px, relative, rgb, size, AnyElement, App, Axis, Bounds, ClipboardItem,
    Context, DisplayId, DragMoveEvent, ElementId, Entity, FocusHandle, FontWeight, Hsla,
    KeyDownEvent, MouseButton, Pixels, Point, SharedString, Size, Subscription,
    SystemWindowTabController, Task, TitlebarOptions, Window, WindowAppearance, WindowBounds,
    WindowOptions,
};
use hush_complete::paths::display_path;
use hush_complete::HistoryStore;
use hush_core::pty::PtyManager;

use crate::actions::*;
use crate::closing::{self, Closing};
use crate::colors::{Palette, DARK, LIGHT};
use crate::icons::Icon;
use crate::native_tooltip;
use crate::native_tooltip::native_tooltip;
use crate::panes::{Edge, Layout, Pane, Resize, Terminal};
use crate::settings::{Appearance, CurrentSettings, Settings, SettingsFile, DEFAULT_FONT_SIZE};
use crate::settings_panel::{self, PanelState};
use crate::sidebar::{self, ContextMenu, PathCommand, Sidebar, SidebarEvent};
use crate::tabs::{self, NativeWindow, TABBING_ID};
use crate::ui::{self, UI_FONT};
use crate::view::{self, Look, TerminalEvent, TerminalView};

/// Room for the traffic lights.
const TRAFFIC_LIGHTS: f32 = 78.;
const TOAST_TIME: Duration = Duration::from_millis(1600);
/// Letting a terminal go this close to an edge of the terminals puts it along
/// the whole edge, not next to the one terminal under the pointer.
const ALONG_EDGE: f32 = 32.;
const WINDOW_SIZE: Size<Pixels> = size(px(1100.), px(700.));
/// What all windows share. The settings themselves are the `CurrentSettings` global.
#[derive(Clone)]
pub struct Shared {
    pub pty: Arc<PtyManager>,
    pub settings_file: Rc<SettingsFile>,
    /// So a command typed in one window is suggested in the others.
    pub history: Rc<RefCell<HistoryStore>>,
}

/// Where a new window goes.
pub enum Place {
    /// Centered on the main display.
    Centered,
    /// At these bounds on a display.
    At {
        display: Option<DisplayId>,
        bounds: Bounds<Pixels>,
    },
    /// As the tab after this window's tab.
    TabOf(NativeWindow),
}

/// Opens a window at `place`. It runs a shell in `cwd`, running `run` at the
/// first prompt. Every window is a tab: macOS groups them into tab bars.
pub fn open_window(shared: Shared, cwd: String, run: Option<String>, place: Place, cx: &mut App) {
    let (display, bounds, group) = match place {
        Place::Centered => (None, Bounds::centered(None, WINDOW_SIZE, cx), None),
        Place::At { display, bounds } => (display, bounds, None),
        // macOS sizes and places a tab like the rest of its group.
        Place::TabOf(group) => (None, Bounds::centered(None, WINDOW_SIZE, cx), Some(group)),
    };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id: display,
        window_min_size: Some(size(px(520.), px(320.))),
        titlebar: Some(TitlebarOptions {
            title: Some("Hush".into()),
            appears_transparent: true,
            traffic_light_position: None,
        }),
        // A new tab shows up once it is in its tab bar, not as a window first.
        show: group.is_none(),
        tabbing_identifier: Some(TABBING_ID.into()),
        ..Default::default()
    };
    let handle = cx
        .open_window(options, |window, cx| {
            cx.new(|cx| Workspace::new(shared, cwd, run, window, cx))
        })
        .expect("failed to open the window");
    if let Some(group) = group {
        // Outside of any update, which drawing needs (see draw_now).
        cx.spawn(async move |cx| {
            let Ok(Some(tab)) = handle.update(cx, |_, window, _| NativeWindow::of(window)) else {
                return;
            };
            // Drawn while still hidden, so the tab never shows up empty.
            tab.draw_now();
            group.add_tab(&tab);
            tab.activate();
            let _ = cx.update(refresh_windows);
        })
        .detach();
    }
}

/// One window, which is one tab: the sidebar and the terminals, split or not.
pub struct Workspace {
    shared: Shared,
    home: String,
    panes: Pane,
    /// The terminal that gets the keyboard, and whose folder the window shows.
    focused: Entity<TerminalView>,
    sidebar: Entity<Sidebar>,
    /// This window's copy of `CurrentSettings`, to see what changed.
    settings: Settings,
    settings_focus: Option<FocusHandle>,
    /// Accessibility permission, checked when the settings open.
    permission: Option<bool>,
    menu: Option<ContextMenu>,
    toast: Option<(SharedString, Task<()>)>,
    system_dark: bool,
    /// While this window, alone in its tab bar, is moved by its title bar: to see
    /// where it is let go.
    watching_move: bool,
    /// Where a dragged terminal goes if let go now.
    drop_target: Option<DropTarget>,
    /// Where the terminals are drawn.
    pane_area: Cell<Bounds<Pixels>>,
    _subscriptions: Vec<Subscription>,
}

/// Where a terminal dragged by its handle goes.
#[derive(Clone, PartialEq)]
enum DropTarget {
    /// At this side of a terminal, sharing its space.
    Next(Entity<TerminalView>, Edge),
    /// Along this side of all the terminals.
    Along(Edge),
}

/// A terminal dragged by its handle.
struct PaneDrag {
    view: Entity<TerminalView>,
    title: SharedString,
    palette: &'static Palette,
}

/// What follows the pointer while a terminal is dragged.
struct PaneDragPreview {
    title: SharedString,
    palette: &'static Palette,
}

impl Render for PaneDragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(10.))
            .py(px(5.))
            .rounded(px(8.))
            .bg(rgb(p.chrome))
            .border_1()
            .border_color(rgb(p.line))
            .shadow_md()
            .font_family(UI_FONT)
            .text_size(px(12.5))
            .text_color(rgb(p.foreground))
            .child(grip_dots(p))
            .child(self.title.clone())
    }
}

impl Workspace {
    fn new(
        shared: Shared,
        cwd: String,
        run: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let home = dirs::home_dir()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/".to_owned());
        let settings = cx.global::<CurrentSettings>().0.clone();
        let system_dark = is_dark(window.appearance());
        let palette = palette_for(settings.appearance, system_dark);
        let font = gpui::font(settings.font.family());
        let sidebar = cx.new(|cx| {
            let mut sidebar = Sidebar::new(&home, palette, font, settings.show_git_status, cx);
            sidebar.set_pinned(&settings.pinned_folders, cx);
            sidebar
        });
        let subscriptions = vec![
            cx.subscribe_in(&sidebar, window, Self::on_sidebar_event),
            cx.observe_window_appearance(window, |ws, window, cx| {
                ws.system_dark = is_dark(window.appearance());
                ws.apply_look(cx);
            }),
            cx.observe_window_activation(window, |ws, window, cx| {
                if window.is_window_active() && ws.settings_focus.is_some() {
                    ws.check_permission(cx);
                }
                cx.notify();
            }),
            // gpui updates it when tabs open, close or move: the tab bar may have come
            // or gone, and the title bar leaves room for it.
            cx.observe_global::<SystemWindowTabController>(|_, cx| cx.notify()),
            cx.observe_window_bounds(window, |ws, window, cx| ws.window_moved(window, cx)),
            cx.observe_global::<CurrentSettings>(|ws, cx| {
                let settings = cx.global::<CurrentSettings>().0.clone();
                ws.apply_settings(settings, cx);
            }),
        ];
        let look = look_for(&settings, system_dark);
        let (focused, terminal) = Self::new_terminal(&shared, look, &cwd, run, window, cx);
        let panes = Layout::Leaf(terminal);
        let mut workspace = Self {
            shared,
            home,
            panes,
            focused,
            sidebar,
            settings,
            settings_focus: None,
            permission: None,
            menu: None,
            toast: None,
            system_dark,
            watching_move: false,
            drop_target: None,
            pane_area: Cell::default(),
            _subscriptions: subscriptions,
        };
        // Closing with the window's close button: ask first while a command runs,
        // then the other tabs drop this one.
        let this = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            let running = this
                .read_with(cx, |ws, cx| ws.running_commands(cx))
                .unwrap_or_default();
            if running.is_empty() {
                refresh_windows(cx);
                return true;
            }
            closing::confirm(Closing::Tab, &running, window, cx, |window, cx| {
                window.remove_window();
                refresh_windows(cx);
            });
            false
        });
        workspace.focus_pane(workspace.focused.clone(), window, cx);
        workspace
    }

    fn palette(&self) -> &'static Palette {
        palette_for(self.settings.appearance, self.system_dark)
    }

    fn look(&self) -> Look {
        look_for(&self.settings, self.system_dark)
    }

    fn active_view(&self) -> &Entity<TerminalView> {
        &self.focused
    }

    /// The commands still running in this tab's terminals.
    pub fn running_commands(&self, cx: &App) -> Vec<String> {
        self.panes
            .views()
            .iter()
            .filter_map(|view| view.read(cx).running_command().map(str::to_owned))
            .collect()
    }

    fn new_terminal(
        shared: &Shared,
        look: Look,
        cwd: &str,
        run: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<TerminalView>, Terminal) {
        let (pty, history) = (shared.pty.clone(), shared.history.clone());
        let view = cx.new(|cx| TerminalView::new(pty, cwd, history, look, run, cx));
        let events = cx.subscribe_in(&view, window, Self::on_terminal_event);
        (view.clone(), Terminal::new(view, events))
    }

    /// Opens a tab after this one, in `cwd`.
    fn open_tab(&mut self, cwd: &str, window: &mut Window, cx: &mut Context<Self>) {
        let place = match NativeWindow::of(window) {
            Some(group) => Place::TabOf(group),
            None => Place::Centered,
        };
        open_window(self.shared.clone(), cwd.to_owned(), None, place, cx);
    }

    /// Opens a terminal in the same folder next to the focused one.
    fn split(&mut self, axis: Axis, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.focused.clone();
        let cwd = target.read(cx).cwd().to_owned();
        let look = self.look();
        let (view, terminal) = Self::new_terminal(&self.shared, look, &cwd, None, window, cx);
        let edge = match axis {
            Axis::Horizontal => Edge::Right,
            Axis::Vertical => Edge::Bottom,
        };
        self.panes.split(&target, edge, terminal);
        self.focus_pane(view, window, cx);
    }

    /// Closes one terminal, and the tab with its last one.
    fn close_pane(
        &mut self,
        view: &Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.panes.contains(view) {
            return;
        }
        let order = self.panes.views();
        if !self.panes.remove(view) {
            // macOS selects the next tab; the app quits with its last window.
            window.remove_window();
            refresh_windows(cx);
            return;
        }
        if &self.focused == view {
            // The terminal before it takes the focus, or the next one when it was first.
            let at = order.iter().position(|v| v == view).unwrap_or(0);
            let next = order[if at > 0 { at - 1 } else { 1 }].clone();
            self.focus_pane(next, window, cx);
        } else {
            cx.notify();
        }
    }

    fn focus_pane(
        &mut self,
        view: Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focused = view;
        window.focus(self.focused.read(cx).focus_handle());
        self.location_changed(window, cx);
    }

    fn cycle_panes(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let views = self.panes.views();
        let len = views.len();
        if len > 1 {
            let at = views.iter().position(|v| v == &self.focused).unwrap_or(0);
            let next = if forward { at + 1 } else { at + len - 1 };
            self.focus_pane(views[next % len].clone(), window, cx);
        }
    }

    /// The active tab moved to another folder, or a different tab became active.
    fn location_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.active_view().read(cx);
        let cwd = view.cwd().to_owned();
        let title = view.title();
        if window.window_title() != title {
            // Also the tab's name in the tab bar.
            window.set_window_title(&title);
        }
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.set_cwd(&cwd, cx));
        cx.notify();
    }

    fn on_terminal_event(
        &mut self,
        view: &Entity<TerminalView>,
        event: &TerminalEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_active = view == self.active_view();
        match event {
            TerminalEvent::Changed if is_active => self.location_changed(window, cx),
            TerminalEvent::Changed => cx.notify(),
            TerminalEvent::CommandFinished if is_active => {
                self.sidebar.update(cx, |sidebar, cx| sidebar.refresh(cx))
            }
            TerminalEvent::CommandFinished => {}
            TerminalEvent::Exited => self.close_pane(view, window, cx),
            TerminalEvent::Notify(text) => self.show_toast(text.clone(), cx),
        }
    }

    fn on_sidebar_event(
        &mut self,
        _: &Entity<Sidebar>,
        event: &SidebarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SidebarEvent::Command(command) => self.run_path_command(command, window, cx),
            SidebarEvent::Menu(menu) => {
                self.menu = Some(menu.clone());
                cx.notify();
            }
            SidebarEvent::Notify(text) => self.show_toast(text.clone(), cx),
        }
    }

    fn run_path_command(
        &mut self,
        command: &PathCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu = None;
        let view = self.active_view().clone();
        match command {
            PathCommand::Insert { path, is_dir } => {
                view.update(cx, |view, cx| view.insert_path(path, *is_dir, cx))
            }
            PathCommand::Open(path) => view.update(cx, |view, cx| view.open_folder(path, cx)),
            PathCommand::OpenInNewTab(path) => self.open_tab(path, window, cx),
            PathCommand::Copy(path) => self.copy(path.clone(), format!("Copied {path}"), cx),
            PathCommand::TogglePin(path) => {
                let path = path.clone();
                self.update_settings(move |s| s.toggle_pin(&path), window, cx);
            }
            PathCommand::Reveal(path) => cx.reveal_path(Path::new(path)),
        }
        window.focus(self.active_view().read(cx).focus_handle());
        cx.notify();
    }

    /// Every settings change goes through here (menu, sidebar, settings dialog), so
    /// applying and saving stay in one place.
    pub fn update_settings(
        &mut self,
        change: impl FnOnce(&mut Settings),
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut settings = self.settings.clone();
        change(&mut settings);
        if settings == self.settings {
            return;
        }
        self.shared.settings_file.save(&settings);
        // Every window, this one included, picks it up from there.
        cx.set_global(CurrentSettings(settings));
    }

    fn apply_settings(&mut self, after: Settings, cx: &mut Context<Self>) {
        let before = std::mem::replace(&mut self.settings, after.clone());
        if after == before {
            return;
        }
        if (
            after.appearance,
            after.font,
            after.font_size,
            after.syntax_highlighting,
        ) != (
            before.appearance,
            before.font,
            before.font_size,
            before.syntax_highlighting,
        ) {
            self.apply_look(cx);
        }
        if after.pinned_folders != before.pinned_folders {
            self.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_pinned(&after.pinned_folders, cx)
            });
        }
        if after.show_git_status != before.show_git_status {
            self.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_show_git(after.show_git_status, cx)
            });
        }
        cx.notify();
    }

    fn apply_look(&mut self, cx: &mut Context<Self>) {
        let look = self.look();
        for view in self.panes.views() {
            view.update(cx, |view, cx| view.set_look(look.clone(), cx));
        }
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_look(look.palette, look.font.clone(), cx)
        });
        cx.notify();
    }

    fn copy(&mut self, text: String, confirmation: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.show_toast(confirmation.into(), cx);
    }

    fn show_toast(&mut self, text: SharedString, cx: &mut Context<Self>) {
        let hide = cx.spawn(async move |ws, cx| {
            cx.background_executor().timer(TOAST_TIME).await;
            let _ = ws.update(cx, |ws, cx| {
                ws.toast = None;
                cx.notify();
            });
        });
        self.toast = Some((text, hide));
        cx.notify();
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = cx.focus_handle();
        window.focus(&focus);
        self.settings_focus = Some(focus);
        self.check_permission(cx);
        cx.notify();
    }

    pub fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_focus = None;
        window.focus(self.active_view().read(cx).focus_handle());
        cx.notify();
    }

    fn check_permission(&mut self, cx: &mut Context<Self>) {
        let check = cx
            .background_executor()
            .spawn(async { hush_core::claude::has_permission() });
        cx.spawn(async move |ws, cx| {
            let granted = check.await;
            let _ = ws.update(cx, |ws, cx| {
                ws.permission = Some(granted);
                cx.notify();
            });
        })
        .detach();
    }

    /// Shows the tab `pick` chooses from this window's tabs and the index of this one.
    fn select_tab(
        &mut self,
        pick: impl FnOnce(usize, usize) -> usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tabs = window.tabbed_windows().unwrap_or_default();
        let this = window.window_handle().window_id();
        let Some(at) = tabs.iter().position(|tab| tab.id == this) else {
            return;
        };
        if let Some(tab) = tabs.get(pick(at, tabs.len())).filter(|tab| tab.id != this) {
            let _ = tab
                .handle
                .update(cx, |_, window, _| window.activate_window());
        }
    }

    fn cycle(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let pick = |at, len| (if forward { at + 1 } else { at + len - 1 }) % len;
        self.select_tab(pick, window, cx);
    }

    /// ⌘1–⌘8 pick a tab, ⌘9 the last one, as in browsers.
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if self.menu.is_some() && keystroke.key == "escape" {
            self.menu = None;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.settings_focus.is_some() && keystroke.key == "escape" {
            self.close_settings(window, cx);
            cx.stop_propagation();
            return;
        }
        let m = &keystroke.modifiers;
        if !m.platform || m.control || m.alt || m.shift {
            return;
        }
        if let Some(n) = keystroke
            .key
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=9).contains(n))
        {
            let pick = |_, len: usize| if n == 9 { len - 1 } else { n - 1 };
            self.select_tab(pick, window, cx);
            cx.stop_propagation();
        }
    }

    /// A terminal dragged over `over`: where it would go.
    fn pane_drag_moved(
        &mut self,
        over: &Entity<TerminalView>,
        event: &DragMoveEvent<PaneDrag>,
        cx: &mut Context<Self>,
    ) {
        let (pointer, bounds) = (event.event.position, event.bounds);
        if !bounds.contains(&pointer) {
            return;
        }
        let dragged = &event.drag(cx).view;
        let target = if let Some(edge) = along_edge(self.pane_area.get(), pointer) {
            Some(DropTarget::Along(edge))
        } else if dragged == over {
            None
        } else {
            Some(DropTarget::Next(
                over.clone(),
                Edge::nearest(bounds, pointer),
            ))
        };
        if self.drop_target != target {
            self.drop_target = target;
            cx.notify();
        }
    }

    /// A terminal let go over the terminals goes where the drop zone showed.
    fn pane_dropped(&mut self, drag: &PaneDrag, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.drop_target.take() else {
            return;
        };
        if !self.panes.contains(&drag.view) {
            return;
        }
        let moved = match target {
            DropTarget::Next(next_to, edge) => self.panes.move_next_to(&drag.view, &next_to, edge),
            DropTarget::Along(edge) => self.panes.move_to_edge(&drag.view, edge),
        };
        if moved {
            self.focus_pane(drag.view.clone(), window, cx);
        }
        cx.notify();
    }

    /// The terminals, with a handle to drag each by when there are several, and
    /// where a dragged one would go.
    fn render_panes(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = self.palette();
        let several = self.panes.leaves().len() > 1;
        let dragging = cx.has_active_drag();
        let drop_target = self.drop_target.clone().filter(|_| dragging);
        let ws = cx.entity().downgrade();
        let resize: Resize = Rc::new(move |path, index, at, min, _, cx| {
            let _ = ws.update(cx, |ws, cx| {
                ws.panes.set_divider(path, index, at, min);
                cx.notify();
            });
        });
        let mut terminal = |view: &Entity<TerminalView>| {
            let clicked = view.clone();
            let over = view.clone();
            let group = SharedString::from(format!("pane-{}", view.entity_id()));
            let zone = match &drop_target {
                Some(DropTarget::Next(target, edge)) if target == view => Some(*edge),
                _ => None,
            };
            div()
                .size_full()
                .relative()
                .group(group.clone())
                // Clicking a terminal focuses it; the window follows along.
                .capture_any_mouse_down(cx.listener(move |ws, _, window, cx| {
                    if ws.active_view() != &clicked {
                        ws.focus_pane(clicked.clone(), window, cx);
                    }
                }))
                .on_drag_move::<PaneDrag>(
                    cx.listener(move |ws, event, _, cx| ws.pane_drag_moved(&over, event, cx)),
                )
                .child(view.clone())
                .when(several, |el| {
                    let title = SharedString::from(view.read(cx).title());
                    el.child(pane_handle(view, title, group, p))
                })
                .children(zone.map(|edge| drop_zone(edge, 0.5, p)))
                .into_any_element()
        };
        let panes = self.panes.render(p, &mut terminal, &resize);
        let along = match &drop_target {
            Some(DropTarget::Along(edge)) => Some((*edge, self.panes.edge_share(*edge))),
            _ => None,
        };
        div()
            .size_full()
            .relative()
            .on_drag_move::<PaneDrag>(cx.listener(|ws, event: &DragMoveEvent<PaneDrag>, _, cx| {
                ws.pane_area.set(event.bounds);
                // Off the terminals: nowhere to go.
                if !event.bounds.contains(&event.event.position) && ws.drop_target.is_some() {
                    ws.drop_target = None;
                    cx.notify();
                }
            }))
            .on_drop(
                cx.listener(|ws, drag: &PaneDrag, window, cx| ws.pane_dropped(drag, window, cx)),
            )
            .child(panes)
            .children(along.map(|(edge, share)| drop_zone(edge, share, p)))
            .into_any_element()
    }

    /// A lone window let go over another window's title bar joins its tab bar.
    /// macOS only takes a tab dropped on a tab bar, and hides the tab bar of a
    /// window with one tab, so two lone windows couldn't otherwise be put together.
    fn window_moved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.watching_move || !tabs::left_button_down() {
            return;
        }
        let Some(native) = NativeWindow::of(window).filter(|native| native.tab_count() == 1) else {
            return;
        };
        self.watching_move = true;
        let size = native.size();
        cx.spawn(async move |ws, cx| {
            // macOS moves the window and keeps the mouse to itself until let go.
            while tabs::left_button_down() {
                cx.background_executor()
                    .timer(Duration::from_millis(30))
                    .await;
            }
            let _ = ws.update(cx, |ws, _| ws.watching_move = false);
            // Moved, not resized from an edge.
            if native.size() != size || native.tab_count() != 1 {
                return;
            }
            if let Some(target) = native.other_title_bar_under_pointer() {
                target.add_tab(&native);
                native.activate();
                let _ = cx.update(refresh_windows);
            }
        })
        .detach();
    }

    /// The tab's title and folder, in the middle of the title bar.
    fn render_title(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette();
        let view = self.active_view().read(cx);
        let title = view.title();
        let place = display_path(view.cwd(), &self.home);
        div().flex_1().min_w_0().flex().justify_center().child(
            div()
                .min_w_0()
                .flex()
                .items_center()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.secondary))
                        .child(title.clone()),
                )
                .when(place != title, |el| el.child(format!(" — {place}"))),
        )
    }

    /// The title bar, and room for macOS's tab bar under it when there are tabs.
    fn render_titlebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette();
        let (title_bar, tab_bar) =
            NativeWindow::of(window).map_or((32., 0.), |native| native.title_bar_heights());
        // The tab bar would cover gpui's tooltips, which open under the pointer.
        native_tooltip::begin_frame(window);
        let row = div()
            .flex_none()
            .h(px(title_bar))
            .flex()
            .items_center()
            .gap(px(6.))
            .pl(px(TRAFFIC_LIGHTS))
            .pr(px(8.))
            .child(
                ui::icon_button("toggle-sidebar", Icon::Sidebar, false, p)
                    .relative()
                    .child(native_tooltip("Folder tree  ⌘B"))
                    .on_click(cx.listener(|ws, _, window, cx| {
                        ws.update_settings(|s| s.sidebar_visible = !s.sidebar_visible, window, cx)
                    })),
            )
            .child(self.render_title(cx))
            // The tab bar has its own new tab button.
            .when(tab_bar == 0., |row| {
                row.child(
                    ui::icon_button("new-tab", Icon::Plus, false, p)
                        .relative()
                        .child(native_tooltip("New tab  ⌘T"))
                        .on_click(cx.listener(|ws, _, window, cx| ws.new_tab(&NewTab, window, cx))),
                )
            })
            .child(
                ui::icon_button("split", Icon::Split, false, p)
                    .relative()
                    .child(native_tooltip("Split  ⌘D"))
                    .on_click(
                        cx.listener(|ws, _, window, cx| ws.split(Axis::Horizontal, window, cx)),
                    ),
            )
            .child(
                ui::icon_button("copy-path", Icon::Copy, false, p)
                    .relative()
                    .child(native_tooltip("Copy path  ⌘⇧C"))
                    .on_click(cx.listener(|ws, _, window, cx| ws.copy_path(&CopyPath, window, cx))),
            );
        div()
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(p.chrome))
            .border_b_1()
            .border_color(rgb(p.line))
            .font_family(UI_FONT)
            .text_size(px(12.5))
            .text_color(rgb(p.muted))
            .child(row)
            .when(tab_bar > 0., |el| {
                el.child(div().flex_none().h(px(tab_bar)))
            })
    }

    // Menu actions.

    fn new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.active_view().read(cx).cwd().to_owned();
        self.open_tab(&cwd, window, cx);
    }

    /// A window in the same folder, a little below and right of this one.
    fn new_window(&mut self, _: &NewWindow, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.active_view().read(cx).cwd().to_owned();
        let place = place_from(window, point(px(30.), px(30.)), cx);
        open_window(self.shared.clone(), cwd, None, place, cx);
    }

    /// ⌘W closes the settings, the focused terminal, or the tab with its last
    /// terminal, asking first while a command runs in it.
    fn close(&mut self, _: &Close, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_focus.is_some() {
            self.close_settings(window, cx);
            return;
        }
        let view = self.active_view().clone();
        let closing = if self.panes.views().len() > 1 {
            Closing::Terminal
        } else {
            Closing::Tab
        };
        let running: Vec<String> = view
            .read(cx)
            .running_command()
            .map(str::to_owned)
            .into_iter()
            .collect();
        let this = cx.entity().downgrade();
        closing::confirm(closing, &running, window, cx, move |window, cx| {
            let _ = this.update(cx, |ws, cx| ws.close_pane(&view, window, cx));
        });
    }

    fn copy_path(&mut self, _: &CopyPath, _window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.active_view().read(cx).cwd().to_owned();
        self.copy(cwd.clone(), format!("Copied {cwd}"), cx);
    }

    fn appearance(&mut self, appearance: Appearance, window: &mut Window, cx: &mut Context<Self>) {
        self.update_settings(|s| s.appearance = appearance, window, cx);
    }

    fn font_size(
        &mut self,
        size: impl FnOnce(f32) -> f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_settings(
            |s| s.font_size = crate::settings::clamp_font_size(size(s.font_size)),
            window,
            cx,
        );
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette();
        let panes = self.render_panes(cx);
        let settings = self.settings_focus.clone().map(|focus| {
            div()
                .track_focus(&focus)
                .absolute()
                .inset_0()
                .child(settings_panel::render(
                    PanelState {
                        settings: &self.settings,
                        home: &self.home,
                        permission: self.permission,
                        palette: p,
                    },
                    cx,
                ))
        });
        let toast = self.toast.as_ref().map(|(text, _)| {
            div()
                .absolute()
                .bottom(px(16.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(ui::label(text.clone(), p))
        });
        let menu = self.menu.as_ref().map(|menu| {
            let ws = cx.entity().downgrade();
            sidebar::render_menu(menu, p, move |command, window, cx| {
                let _ = ws.update(cx, |ws, cx| ws.run_path_command(command, window, cx));
            })
        });
        div()
            .id("workspace")
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(rgb(p.background))
            .text_color(rgb(p.foreground))
            .capture_any_mouse_down(cx.listener(|ws, _, _, cx| {
                if ws.menu.take().is_some() {
                    cx.notify();
                }
            }))
            .capture_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(Self::new_tab))
            .on_action(cx.listener(Self::new_window))
            .on_action(cx.listener(Self::close))
            .on_action(
                cx.listener(|ws, _: &SplitRight, window, cx| {
                    ws.split(Axis::Horizontal, window, cx)
                }),
            )
            .on_action(
                cx.listener(|ws, _: &SplitDown, window, cx| ws.split(Axis::Vertical, window, cx)),
            )
            .on_action(cx.listener(Self::copy_path))
            .on_action(cx.listener(|ws, _: &NextTab, window, cx| ws.cycle(true, window, cx)))
            .on_action(cx.listener(|ws, _: &PreviousTab, window, cx| ws.cycle(false, window, cx)))
            .on_action(cx.listener(|ws, _: &NextPane, window, cx| ws.cycle_panes(true, window, cx)))
            .on_action(
                cx.listener(|ws, _: &PreviousPane, window, cx| ws.cycle_panes(false, window, cx)),
            )
            .on_action(cx.listener(|ws, _: &OpenSettings, window, cx| ws.open_settings(window, cx)))
            .on_action(cx.listener(|ws, _: &ToggleSidebar, window, cx| {
                ws.update_settings(|s| s.sidebar_visible = !s.sidebar_visible, window, cx)
            }))
            .on_action(cx.listener(|ws, _: &AppearanceSystem, window, cx| {
                ws.appearance(Appearance::System, window, cx)
            }))
            .on_action(cx.listener(|ws, _: &AppearanceLight, window, cx| {
                ws.appearance(Appearance::Light, window, cx)
            }))
            .on_action(cx.listener(|ws, _: &AppearanceDark, window, cx| {
                ws.appearance(Appearance::Dark, window, cx)
            }))
            .on_action(cx.listener(|ws, _: &BiggerText, window, cx| {
                ws.font_size(|size| size + 1.0, window, cx)
            }))
            .on_action(cx.listener(|ws, _: &SmallerText, window, cx| {
                ws.font_size(|size| size - 1.0, window, cx)
            }))
            .on_action(cx.listener(|ws, _: &ActualSize, window, cx| {
                ws.font_size(|_| DEFAULT_FONT_SIZE, window, cx)
            }))
            .on_action(|_: &Minimize, window, _| window.minimize_window())
            .on_action(|_: &Zoom, window, _| window.zoom_window())
            .child(self.render_titlebar(window, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .when(self.settings.sidebar_visible, |el| {
                        el.child(self.sidebar.clone())
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .relative()
                            .child(panes)
                            .children(toast),
                    ),
            )
            .children(settings)
            .children(menu)
    }
}

/// ⌘Q quits, asking first while commands run in any tab.
pub fn quit(cx: &mut App) {
    // Deferred: the menu can send this while a window is busy, and a busy
    // window can't be read.
    cx.defer(ask_and_quit);
}

fn ask_and_quit(cx: &mut App) {
    let windows: Vec<_> = cx
        .windows()
        .into_iter()
        .filter_map(|handle| handle.downcast::<Workspace>())
        .collect();
    let running: Vec<String> = windows
        .iter()
        .filter_map(|handle| handle.read(cx).ok())
        .flat_map(|ws| ws.running_commands(cx))
        .collect();
    let asking = cx
        .active_window()
        .and_then(|handle| handle.downcast::<Workspace>())
        .or_else(|| windows.first().copied());
    let Some(asking) = asking else {
        cx.quit();
        return;
    };
    let _ = asking.update(cx, |_, window, cx| {
        closing::confirm(Closing::App, &running, window, cx, |_, cx| cx.quit());
    });
}

/// A new window `offset` from this window's top left corner, on its display.
fn place_from(window: &Window, offset: Point<Pixels>, cx: &App) -> Place {
    match window.window_bounds() {
        WindowBounds::Windowed(bounds) => Place::At {
            display: window.display(cx).map(|display| display.id()),
            bounds: Bounds::new(bounds.origin + offset, WINDOW_SIZE),
        },
        _ => Place::Centered,
    }
}

/// The side of `area` that `pointer` is close to, if any.
fn along_edge(area: Bounds<Pixels>, pointer: Point<Pixels>) -> Option<Edge> {
    if !area.contains(&pointer) {
        return None;
    }
    [
        (pointer.x - area.left(), Edge::Left),
        (area.right() - pointer.x, Edge::Right),
        (pointer.y - area.top(), Edge::Top),
        (area.bottom() - pointer.y, Edge::Bottom),
    ]
    .into_iter()
    .map(|(distance, edge)| (f32::from(distance), edge))
    .filter(|(distance, _)| *distance < ALONG_EDGE)
    .min_by(|a, b| a.0.total_cmp(&b.0))
    .map(|(_, edge)| edge)
}

/// Three dots, the handle's grip.
fn grip_dots(p: &Palette) -> impl IntoElement {
    div()
        .flex()
        .gap(px(2.))
        .children((0..3).map(|_| div().size(px(3.)).rounded_full().bg(rgb(p.muted))))
}

/// The handle at the top of a terminal, shown while the pointer is over it, to
/// drag the terminal elsewhere: three dots in the padding above the first line,
/// so it never covers any text.
fn pane_handle(
    view: &Entity<TerminalView>,
    title: SharedString,
    group: SharedString,
    p: &'static Palette,
) -> impl IntoElement {
    let drag = PaneDrag {
        view: view.clone(),
        title,
        palette: p,
    };
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(
            div()
                .id(ElementId::Name(
                    format!("pane-handle-{}", view.entity_id()).into(),
                ))
                .h(px(view::PADDING))
                .px(px(10.))
                .flex()
                .items_center()
                .cursor_grab()
                // Shown while the pointer is over the terminal, which it still is
                // over the handle: occluding the terminal would hide the handle.
                // Pressing the handle starts a drag, not a selection.
                .invisible()
                .group_hover(group, |style| style.visible())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(grip_dots(p))
                .on_drag(drag, |drag, _, _, cx| {
                    cx.new(|_| PaneDragPreview {
                        title: drag.title.clone(),
                        palette: drag.palette,
                    })
                }),
        )
}

/// Where a dragged terminal would go: `share` of the space along `edge`.
fn drop_zone(edge: Edge, share: f32, p: &Palette) -> impl IntoElement {
    let accent: Hsla = rgb(p.accent).into();
    let zone = div()
        .absolute()
        .bg(Hsla { a: 0.18, ..accent })
        .border_2()
        .border_color(Hsla { a: 0.6, ..accent })
        .rounded(px(6.));
    match edge {
        Edge::Left => zone.top_0().bottom_0().left_0().w(relative(share)),
        Edge::Right => zone.top_0().bottom_0().right_0().w(relative(share)),
        Edge::Top => zone.left_0().right_0().top_0().h(relative(share)),
        Edge::Bottom => zone.left_0().right_0().bottom_0().h(relative(share)),
    }
}

/// Redraws every window, so title bars make room for the tab bar, or take it back,
/// after tabs open or close.
fn refresh_windows(cx: &mut App) {
    // Deferred: the window this is called from is busy until its update ends.
    cx.defer(|cx| {
        for handle in cx.windows() {
            let _ = handle.update(cx, |_, window, _| window.refresh());
        }
    });
}

fn is_dark(appearance: WindowAppearance) -> bool {
    matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

fn look_for(settings: &Settings, system_dark: bool) -> Look {
    Look {
        font: gpui::font(settings.font.family()),
        font_size: px(settings.font_size),
        palette: palette_for(settings.appearance, system_dark),
        syntax_highlighting: settings.syntax_highlighting,
    }
}

fn palette_for(appearance: Appearance, system_dark: bool) -> &'static Palette {
    match appearance {
        Appearance::Light => &LIGHT,
        Appearance::Dark => &DARK,
        Appearance::System if system_dark => &DARK,
        Appearance::System => &LIGHT,
    }
}
