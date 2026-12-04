//! Searching a whole terminal: one search per screen, plus the rows on screen
//! for highlights (Ghostty's `TerminalSearch` and `ViewportSearch`).

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::term::{Term, TermMode};

use super::screen::{ScreenSearch, Select, Tick};
use super::{line_end, line_start, Highlight, Needle, ScreenKey, Text};
use crate::terminal::History;

pub(crate) struct TerminalSearch {
    needle_text: String,
    needle: Needle,
    /// Main and alternate screen.
    screens: [Option<ScreenSearch>; 2],
    pub key: ScreenKey,
    /// The terminal's epoch and size the searches started with; when either
    /// changes, row numbers changed and everything starts over.
    epoch: u64,
    size: (usize, usize),
    viewport: ViewportSearch,
}

/// The rows on screen, searched again whenever they might have changed.
#[derive(Default)]
struct ViewportSearch {
    /// What the copied rows were: grid generation, scroll position, epoch, screen.
    copied: Option<(u64, usize, u64, ScreenKey)>,
    pending: Option<Text>,
    matches: Vec<Highlight>,
    /// Matches changed and haven't been sent out yet.
    stale: bool,
}

impl TerminalSearch {
    pub fn new(needle: &str) -> Self {
        Self {
            needle_text: needle.to_owned(),
            needle: Needle::new(needle),
            screens: [None, None],
            key: ScreenKey::Primary,
            epoch: 0,
            size: (0, 0),
            viewport: ViewportSearch::default(),
        }
    }

    pub fn needle(&self) -> &str {
        &self.needle_text
    }

    pub fn screen(&self) -> Option<&ScreenSearch> {
        self.screens[self.key as usize].as_ref()
    }

    /// Copies what changed out of the terminal. Must be called with it locked.
    pub fn feed<T>(&mut self, term: &Term<T>, history: &History) {
        let grid = term.grid();
        let epoch = history.epoch();
        let size = (grid.columns(), grid.screen_lines());
        if epoch != self.epoch || size != self.size {
            self.epoch = epoch;
            self.size = size;
            self.screens = [None, None];
        }
        self.key = if term.mode().contains(TermMode::ALT_SCREEN) {
            ScreenKey::Alternate
        } else {
            ScreenKey::Primary
        };
        let base = history.base(term);
        let generation = history.generation();
        self.screens[self.key as usize]
            .get_or_insert_with(ScreenSearch::new)
            .feed(grid, base, generation);

        let offset = grid.display_offset();
        let copied = (generation, offset, epoch, self.key);
        if self.viewport.copied != Some(copied) {
            self.viewport.copied = Some(copied);
            // Whole lines, so a match crossing the top or bottom edge is found too.
            let top = line_start(grid, -(offset as i32));
            let bottom = line_end(grid, grid.screen_lines() as i32 - 1 - offset as i32);
            let mut text = Text::default();
            text.push_rows(grid, top..bottom + 1, base);
            self.viewport.pending = Some(text);
        }
    }

    /// Searches some of what was copied. Doesn't touch the terminal.
    pub fn tick(&mut self) -> Tick {
        let viewport = if let Some(text) = self.viewport.pending.take() {
            self.viewport.matches = text.find(&self.needle);
            self.viewport.stale = true;
            true
        } else {
            false
        };
        let screen = match self.screens[self.key as usize].as_mut() {
            Some(screen) => screen.tick(&self.needle),
            None => Tick::Blocked,
        };
        if viewport {
            Tick::Progress
        } else {
            screen
        }
    }

    pub fn is_complete(&self) -> bool {
        self.viewport.pending.is_none() && self.screen().is_some_and(ScreenSearch::is_complete)
    }

    /// The matches on screen, if they changed since the last call.
    pub fn take_viewport(&mut self) -> Option<&[Highlight]> {
        std::mem::take(&mut self.viewport.stale).then_some(&self.viewport.matches)
    }

    /// Moves the selected match and scrolls to it if it's out of view. Must be
    /// called with the terminal locked. Returns whether the view scrolled.
    pub fn select<T: EventListener>(
        &mut self,
        term: &mut Term<T>,
        history: &History,
        to: Select,
    ) -> bool {
        // Catch up with the terminal first, so the matches are current.
        self.feed(term, history);
        while self.tick() == Tick::Progress {}
        let Some(screen) = self.screens[self.key as usize].as_mut() else {
            return false;
        };
        if !screen.select(to) {
            return false;
        }
        let Some(selected) = screen.selected else {
            return false;
        };

        // Like Ghostty: scroll only if the match isn't already in view, and then
        // so that it's on the top row (or as close as the scrollback allows).
        let grid = term.grid();
        let base = history.base(term);
        let offset = grid.display_offset() as i64;
        let first = selected.start.row - base;
        let last = selected.end.row - base;
        let visible = -offset..grid.screen_lines() as i64 - offset;
        if visible.contains(&first) && visible.contains(&last) {
            return false;
        }
        let target = (-first).clamp(0, grid.history_size() as i64);
        term.scroll_display(Scroll::Delta((target - offset) as i32));
        // The view moved: look at the rows now on screen.
        self.feed(term, history);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::tests::TestTerm;

    fn run(search: &mut TerminalSearch, t: &TestTerm) {
        search.feed(&t.term, &t.history);
        loop {
            match search.tick() {
                Tick::Progress => {}
                Tick::Blocked => search.feed(&t.term, &t.history),
                Tick::Complete => break,
            }
        }
    }

    #[test]
    fn viewport_matches_follow_scrolling() {
        let mut t = TestTerm::new(20, 4, 100);
        t.write("old hit\n");
        for _ in 0..10 {
            t.write("filler\n");
        }
        t.write("new hit\n");
        let mut search = TerminalSearch::new("hit");
        run(&mut search, &t);
        assert_eq!(search.screen().unwrap().len(), 2);
        assert_eq!(search.take_viewport().unwrap().len(), 1);
        assert!(search.take_viewport().is_none());

        t.term.scroll_display(Scroll::Top);
        run(&mut search, &t);
        let on_screen = search.take_viewport().unwrap();
        assert_eq!(on_screen.len(), 1);
        assert_eq!(on_screen[0].start.row - t.base(), -9);
    }

    #[test]
    fn selecting_scrolls_to_matches_out_of_view() {
        let mut t = TestTerm::new(20, 4, 100);
        t.write("old hit\n");
        for _ in 0..10 {
            t.write("filler\n");
        }
        t.write("new hit\n");
        let mut search = TerminalSearch::new("hit");
        run(&mut search, &t);

        // The newest is on screen already.
        assert!(!search.select(&mut t.term, &t.history, Select::Next));
        // The old one is 9 lines above the screen and goes to the top row.
        assert!(search.select(&mut t.term, &t.history, Select::Next));
        assert_eq!(t.term.grid().display_offset(), 9);
    }

    #[test]
    fn screens_are_searched_separately() {
        let mut t = TestTerm::new(20, 4, 100);
        t.write("main hit\n");
        let mut search = TerminalSearch::new("hit");
        run(&mut search, &t);
        assert_eq!(search.screen().unwrap().len(), 1);

        t.write("\x1b[?1049h");
        t.write("alt\n");
        run(&mut search, &t);
        assert_eq!(search.key, ScreenKey::Alternate);
        assert_eq!(search.screen().unwrap().len(), 0);

        t.write("\x1b[?1049l");
        search.feed(&t.term, &t.history);
        assert_eq!(search.key, ScreenKey::Primary);
        assert_eq!(search.screen().unwrap().len(), 1);
    }
}
