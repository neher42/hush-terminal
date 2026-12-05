use std::ops::Range;

use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor};
use gpui::{
    fill, point, px, relative, size, App, Bounds, Element, ElementId, Entity, Font, FontWeight,
    GlobalElementId, Hsla, InspectorElementId, IntoElement, LayoutId, Pixels, ShapedLine, Style,
    TextRun, UnderlineStyle, Window,
};

use crate::input::TerminalInput;
use crate::search::ScreenKey;
use crate::terminal::GridSize;
use crate::view::TerminalView;

/// Where the grid is drawn and how big its cells are.
#[derive(Debug, Clone, Copy)]
pub struct Geometry {
    pub origin: gpui::Point<Pixels>,
    pub cell_width: Pixels,
    pub line_height: Pixels,
    pub grid: GridSize,
}

/// Draws the terminal grid: one shaped line per row, plus cell backgrounds and the cursor.
pub struct TerminalElement {
    pub view: Entity<TerminalView>,
}

pub struct Frame {
    lines: Vec<ShapedLine>,
    backgrounds: Vec<(Bounds<Pixels>, Hsla)>,
    cursor: Option<Bounds<Pixels>>,
    /// Text an input method is composing, and the cells it covers.
    marked: Option<(ShapedLine, Bounds<Pixels>)>,
    line_height: Pixels,
}

impl IntoElement for TerminalElement {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = Frame;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Frame {
        let (font, font_size, palette, hovered, marked_text, link) = {
            let view = self.view.read(cx);
            (
                view.font.clone(),
                view.font_size,
                view.palette,
                view.hovered,
                view.marked_text().map(str::to_owned),
                view.link.as_ref().map(|link| link.cells.clone()),
            )
        };
        let text_system = window.text_system().clone();
        let font_id = text_system.resolve_font(&font);
        let cell_width = text_system
            .advance(font_id, font_size, 'm')
            .map(|s| s.width)
            .unwrap_or(px(8.));
        let line_height = (font_size * 1.3).round();

        let cols = (bounds.size.width / cell_width).floor().max(2.0) as u16;
        let rows = (bounds.size.height / line_height).floor().max(1.0) as u16;
        let grid = GridSize {
            cols,
            rows,
            cell_width: f32::from(cell_width).round() as u16,
            cell_height: f32::from(line_height) as u16,
        };
        let geometry = Geometry {
            origin: bounds.origin,
            cell_width,
            line_height,
            grid,
        };
        self.view
            .update(cx, |view, cx| view.set_geometry(geometry, cx));

        let bold = Font {
            weight: FontWeight::BOLD,
            ..font.clone()
        };
        let default_bg = Color::Named(NamedColor::Background);
        let (term, history, marks) = {
            let view = self.view.read(cx);
            (
                view.terminal.term.clone(),
                view.terminal.history.clone(),
                view.search_marks(),
            )
        };
        let term = term.lock();
        let content = term.renderable_content();
        let offset = content.display_offset as i32;
        let cursor_point = content.cursor.point;
        let cursor_shape = content.cursor.shape;
        let selection = content.selection;
        let selection_color = palette.selection();

        // Search matches on each row: the columns they cover, and whether it's the
        // selected match (listed last, so it wins where they overlap).
        let mut found: Vec<Vec<(Range<u16>, bool)>> = vec![Vec::new(); rows as usize];
        let screen = if term.mode().contains(TermMode::ALT_SCREEN) {
            ScreenKey::Alternate
        } else {
            ScreenKey::Primary
        };
        if let Some(marks) = marks.filter(|marks| marks.key == screen) {
            // Row number of the top row on screen.
            let top = history.base(&term) - i64::from(offset);
            let all = marks.matches.iter().map(|m| (m, false));
            for (highlight, selected) in all.chain(marks.selected.iter().map(|m| (m, true))) {
                let first = (highlight.start.row - top).max(0);
                let last = (highlight.end.row - top).min(i64::from(rows) - 1);
                for row in first..=last {
                    if let Some(columns) = highlight.columns_on(top + row, cols) {
                        found[row as usize].push((columns, selected));
                    }
                }
            }
        }

        let mut rows_text: Vec<(String, Vec<TextRun>)> =
            vec![(String::new(), Vec::new()); rows as usize];
        let mut backgrounds = Vec::new();
        if let Some(block) = hovered {
            let first = (block.start.0 + offset).max(0);
            let last = (block.end.0 + offset).min(i32::from(rows) - 1);
            if first <= last {
                backgrounds.push((
                    Bounds::new(
                        point(
                            bounds.origin.x,
                            bounds.origin.y + line_height * first as f32,
                        ),
                        size(bounds.size.width, line_height * (last - first + 1) as f32),
                    ),
                    gpui::rgb(palette.hover).into(),
                ));
            }
        }
        let mut selections = Vec::new();
        for indexed in content.display_iter {
            let row = indexed.point.line.0 + offset;
            if row < 0 || row >= i32::from(rows) {
                continue;
            }
            let cell = indexed.cell;
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }
            let (fg, bg) = if cell.flags.contains(Flags::INVERSE) {
                (cell.bg, cell.fg)
            } else {
                (cell.fg, cell.bg)
            };
            let x = bounds.origin.x + cell_width * indexed.point.column.0 as f32;
            let y = bounds.origin.y + line_height * row as f32;
            let width = if cell.flags.contains(Flags::WIDE_CHAR) {
                cell_width * 2.0
            } else {
                cell_width
            };
            let cell_bounds = Bounds::new(point(x, y), size(width, line_height));
            if selection.is_some_and(|s| s.contains(indexed.point)) {
                selections.push((cell_bounds, selection_color));
            }
            let column = indexed.point.column.0 as u16;
            let search = found[row as usize]
                .iter()
                .rev()
                .find(|(columns, _)| columns.contains(&column))
                .map(|&(_, selected)| palette.search_match(selected));
            if let Some((_, background)) = search {
                backgrounds.push((cell_bounds, background));
            } else if bg != default_bg {
                backgrounds.push((cell_bounds, palette.resolve(bg)));
            }
            // alacritty keeps tabs in the grid (for copying); they occupy a normal cell.
            let ch = if cell.flags.contains(Flags::HIDDEN) || cell.c == '\t' {
                ' '
            } else {
                cell.c
            };
            let color = search.map_or_else(|| palette.resolve(fg), |(text, _)| text);
            let is_bold = cell.flags.contains(Flags::BOLD);
            // The link under the mouse while ⌘ is held is underlined too.
            let in_link = link
                .as_ref()
                .is_some_and(|cells| cells.contains(&indexed.point));
            let underline =
                (in_link || cell.flags.intersects(Flags::ALL_UNDERLINES)).then(|| UnderlineStyle {
                    thickness: px(1.),
                    color: Some(color),
                    wavy: cell.flags.contains(Flags::UNDERCURL),
                });
            let (text, runs) = &mut rows_text[row as usize];
            text.push(ch);
            match runs.last_mut() {
                Some(run)
                    if run.color == color
                        && (run.font.weight == FontWeight::BOLD) == is_bold
                        && run.underline == underline =>
                {
                    run.len += ch.len_utf8();
                }
                _ => runs.push(TextRun {
                    len: ch.len_utf8(),
                    font: if is_bold { bold.clone() } else { font.clone() },
                    color,
                    background_color: None,
                    underline,
                    strikethrough: None,
                }),
            }
        }
        drop(term);
        backgrounds.extend(selections);

        let lines = rows_text
            .into_iter()
            .map(|(text, runs)| text_system.shape_line(text.into(), font_size, &runs, None))
            .collect();
        let cursor_row = cursor_point.line.0 + offset;
        let cursor_origin = point(
            bounds.origin.x + cell_width * cursor_point.column.0 as f32,
            bounds.origin.y + line_height * cursor_row as f32,
        );
        // Composing text sits at the cursor, underlined, over what's there.
        let marked = marked_text.map(|text| {
            let color = palette.resolve(Color::Named(NamedColor::Foreground));
            let run = TextRun {
                len: text.len(),
                font: font.clone(),
                color,
                background_color: None,
                underline: Some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(color),
                    wavy: false,
                }),
                strikethrough: None,
            };
            let line = text_system.shape_line(text.into(), font_size, &[run], None);
            let area = Bounds::new(cursor_origin, size(line.width, line_height));
            (line, area)
        });
        let cursor = (cursor_shape != CursorShape::Hidden
            && (0..i32::from(rows)).contains(&cursor_row))
        .then(|| {
            let shift = marked.as_ref().map_or(px(0.), |(line, _)| line.width);
            Bounds::new(
                point(cursor_origin.x + shift, cursor_origin.y),
                size(px(2.), line_height),
            )
        });
        Frame {
            lines,
            backgrounds,
            cursor,
            marked,
            line_height,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        frame: &mut Frame,
        window: &mut Window,
        cx: &mut App,
    ) {
        for (cell, color) in frame.backgrounds.drain(..) {
            window.paint_quad(fill(cell, color));
        }
        for (row, line) in frame.lines.iter().enumerate() {
            let origin = point(
                bounds.origin.x,
                bounds.origin.y + frame.line_height * row as f32,
            );
            let _ = line.paint(origin, frame.line_height, window, cx);
        }
        if let Some((line, area)) = &frame.marked {
            window.paint_quad(fill(*area, self.view.read(cx).palette.background()));
            let _ = line.paint(area.origin, frame.line_height, window, cx);
        }
        let focus = self.view.read(cx).focus_handle().clone();
        if focus.is_focused(window) {
            let input = TerminalInput {
                view: self.view.clone(),
            };
            window.handle_input(&focus, input, cx);
        }
        if let Some(cursor) = frame.cursor {
            let view = self.view.read(cx);
            // Faint in the terminals of a split that don't have the keyboard.
            let color = if view.focus_handle().contains_focused(window, cx) {
                view.palette.cursor()
            } else {
                view.palette.cursor().opacity(0.35)
            };
            window.paint_quad(fill(cursor, color));
        }
    }
}
