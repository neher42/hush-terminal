//! macOS text input for the terminal: typed characters, dead keys (´ then e
//! makes é), Option characters and input methods (Japanese, Chinese, the emoji
//! picker) arrive here instead of as raw key presses.
//!
//! The terminal has no document to show the input method, so it only keeps the
//! text being composed ("marked text"), which is drawn at the cursor.

use std::ops::Range;

use gpui::{App, Bounds, Entity, InputHandler, Pixels, Point, UTF16Selection, Window};

use crate::view::TerminalView;

pub struct TerminalInput {
    pub view: Entity<TerminalView>,
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

impl InputHandler for TerminalInput {
    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<UTF16Selection> {
        let end = self.view.read(cx).marked_text().map_or(0, utf16_len);
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(&mut self, _window: &mut Window, cx: &mut App) -> Option<Range<usize>> {
        let marked = self.view.read(cx).marked_text()?;
        Some(0..utf16_len(marked))
    }

    fn text_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<String> {
        None
    }

    fn replace_text_in_range(
        &mut self,
        _replacement_range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut App,
    ) {
        self.view.update(cx, |view, cx| view.commit_text(text, cx));
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut App,
    ) {
        self.view
            .update(cx, |view, cx| view.set_marked_text(new_text, cx));
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut App) {
        self.view
            .update(cx, |view, cx| view.set_marked_text("", cx));
    }

    /// Where the input method shows its candidates: at the cursor.
    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<Bounds<Pixels>> {
        self.view.read(cx).cursor_bounds()
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<usize> {
        None
    }

    /// Holding a key repeats it, as terminals do, instead of offering accents.
    fn apple_press_and_hold_enabled(&mut self) -> bool {
        false
    }
}
