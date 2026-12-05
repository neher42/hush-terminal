//! Moving through the scrollback from the keyboard: to the previous or next
//! command (⌘↑, ⌘↓), or to either end (⌘Home, ⌘End).

use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::Line;
use gpui::{Context, Window};

use super::TerminalView;
use crate::actions::{ScrollToBottom, ScrollToNextCommand, ScrollToPreviousCommand, ScrollToTop};
use crate::blocks;

impl TerminalView {
    pub(super) fn previous_command(
        &mut self,
        _: &ScrollToPreviousCommand,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scroll = self.scroll_to_command(true);
        self.scroll_by(scroll, cx);
    }

    pub(super) fn next_command(
        &mut self,
        _: &ScrollToNextCommand,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scroll = self.scroll_to_command(false);
        self.scroll_by(scroll, cx);
    }

    pub(super) fn scroll_to_top(
        &mut self,
        _: &ScrollToTop,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.scroll_by(Scroll::Top, cx);
    }

    pub(super) fn scroll_to_bottom(
        &mut self,
        _: &ScrollToBottom,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.scroll_by(Scroll::Bottom, cx);
    }

    /// The scroll that puts the command before (or after) the top of the
    /// screen at the top, or goes to the end when there is none.
    fn scroll_to_command(&self, earlier: bool) -> Scroll {
        let term = self.terminal.term.lock();
        let top = Line(-(term.grid().display_offset() as i32));
        let starts = blocks::block_starts(&term);
        let target = if earlier {
            starts.iter().rev().find(|&&start| start < top)
        } else {
            starts.iter().find(|&&start| start > top)
        };
        match target {
            Some(start) => Scroll::Delta(top.0 - start.0),
            None if earlier => Scroll::Top,
            None => Scroll::Bottom,
        }
    }

    fn scroll_by(&mut self, scroll: Scroll, cx: &mut Context<Self>) {
        self.terminal.term.lock().scroll_display(scroll);
        if let Some(search) = &self.search {
            search.view_scrolled();
        }
        self.update_hover();
        cx.notify();
    }
}
