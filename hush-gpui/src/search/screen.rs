//! Searching one screen: its active area and its scrollback (Ghostty's
//! `ScreenSearch`).

use std::collections::VecDeque;

use alacritty_terminal::grid::{Dimensions, Grid};
use alacritty_terminal::term::cell::Cell;

use super::{line_start, Highlight, Needle, Text};

/// Rows of scrollback copied per turn while the terminal is locked.
const HISTORY_CHUNK: i32 = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tick {
    /// Searched something.
    Progress,
    /// Needs `feed` to copy more rows.
    Blocked,
    /// Caught up with the terminal as of the last `feed`.
    Complete,
}

/// Which way to move the selected match. Like Ghostty, "next" walks from the
/// newest match up to older ones, and both wrap around.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Select {
    Next,
    Previous,
}

pub(crate) struct ScreenSearch {
    /// Matches in the active area, oldest first. Replaced on each search of it.
    active: Vec<Highlight>,
    /// Matches in the scrollback, newest first. Scrollback never changes, so these
    /// only grow at the front (as lines scroll in) and at the back (as the search
    /// gets further back), and fall off the back when lines leave the scrollback.
    history: VecDeque<Highlight>,
    /// Row number where the active area starts. Everything above it has been
    /// handed to the scrollback search. `None` until the first feed.
    boundary: Option<i64>,
    /// The scrollback search has covered rows from here down to `boundary`.
    frontier: i64,
    /// The oldest row still in the scrollback, as of the last feed.
    top: i64,
    /// The grid's generation when the active area was last copied.
    generation: Option<u64>,
    /// Rows copied while locked, waiting to be searched unlocked.
    pending_active: Option<Text>,
    /// Rows that scrolled out of the active area since the last feed.
    pending_new: Option<Text>,
    /// The next chunk of older scrollback.
    pending_old: Option<Text>,
    pub selected: Option<Highlight>,
}

impl ScreenSearch {
    pub fn new() -> Self {
        Self {
            active: Vec::new(),
            history: VecDeque::new(),
            boundary: None,
            frontier: 0,
            top: 0,
            generation: None,
            pending_active: None,
            pending_new: None,
            pending_old: None,
            selected: None,
        }
    }

    /// Copies what changed since the last feed. Must be called with the terminal
    /// locked; `base` is the number of `Line(0)`.
    pub fn feed(&mut self, grid: &Grid<Cell>, base: i64, generation: u64) {
        let history = grid.history_size() as i32;
        self.top = base - i64::from(history);

        // Lines that fell out of the scrollback take their matches with them.
        while self.history.back().is_some_and(|m| m.start.row < self.top) {
            self.history.pop_back();
        }

        // The active area starts at the first row of the line on screen at the
        // top, so a line wrapping in from the scrollback is searched whole.
        let first = line_start(grid, 0);
        let active_start = base + i64::from(first);
        let boundary = *self.boundary.get_or_insert_with(|| {
            self.frontier = active_start;
            active_start
        });
        if active_start > boundary {
            // These rows left the active area. They were searched as part of it,
            // but those results are about to be replaced, so search them again as
            // scrollback, which won't change any more.
            let from = boundary.max(self.top);
            if from < active_start {
                let text = self.pending_new.get_or_insert_with(Text::default);
                text.push_rows(grid, (from - base) as i32..first, base);
            }
            self.boundary = Some(active_start);
        }

        if self.generation != Some(generation) {
            self.generation = Some(generation);
            let mut text = Text::default();
            text.push_rows(grid, first..grid.screen_lines() as i32, base);
            self.pending_active = Some(text);
        }

        if self.pending_old.is_none() && self.frontier > self.top {
            let end = (self.frontier - base) as i32;
            let start = line_start(grid, (end - HISTORY_CHUNK).max(-history));
            let mut text = Text::default();
            text.push_rows(grid, start..end, base);
            self.pending_old = Some(text);
            self.frontier = base + i64::from(start);
        }
    }

    /// Searches what `feed` copied. Doesn't touch the terminal.
    pub fn tick(&mut self, needle: &Needle) -> Tick {
        let mut progress = false;
        if let Some(text) = self.pending_new.take() {
            for found in text.find(needle) {
                self.history.push_front(found);
            }
            progress = true;
        }
        if let Some(text) = self.pending_active.take() {
            self.active = text.find(needle);
            progress = true;
        }
        if let Some(text) = self.pending_old.take() {
            for found in text.find(needle).into_iter().rev() {
                self.history.push_back(found);
            }
            progress = true;
        }
        if progress {
            // The selected match may be gone, if the active area changed under it.
            if self.selected_index().is_none() {
                self.selected = None;
            }
            Tick::Progress
        } else if self.frontier > self.top {
            Tick::Blocked
        } else {
            Tick::Complete
        }
    }

    pub fn is_complete(&self) -> bool {
        self.pending_active.is_none()
            && self.pending_new.is_none()
            && self.pending_old.is_none()
            && self.frontier <= self.top
    }

    pub fn len(&self) -> usize {
        self.active.len() + self.history.len()
    }

    /// Match `index`, counting from the newest.
    pub fn match_at(&self, index: usize) -> Option<Highlight> {
        let active = self.active.len();
        if index < active {
            Some(self.active[active - 1 - index])
        } else {
            self.history.get(index - active).copied()
        }
    }

    /// Where the selected match is, counting from the newest.
    pub fn selected_index(&self) -> Option<usize> {
        let selected = self.selected?;
        let active = self.active.len();
        if let Ok(i) = self
            .active
            .binary_search_by(|m| m.start.cmp(&selected.start))
        {
            return (self.active[i] == selected).then_some(active - 1 - i);
        }
        let i = self
            .history
            .binary_search_by(|m| selected.start.cmp(&m.start))
            .ok()?;
        (self.history[i] == selected).then_some(active + i)
    }

    /// Moves the selection, wrapping around. Returns whether anything is selected.
    pub fn select(&mut self, to: Select) -> bool {
        let len = self.len();
        if len == 0 {
            self.selected = None;
            return false;
        }
        let index = match (self.selected_index(), to) {
            (None, Select::Next) => 0,
            (None, Select::Previous) => len - 1,
            (Some(i), Select::Next) => (i + 1) % len,
            (Some(i), Select::Previous) => (i + len - 1) % len,
        };
        self.selected = self.match_at(index);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::tests::TestTerm;

    fn feed(search: &mut ScreenSearch, t: &TestTerm) {
        search.feed(t.term.grid(), t.base(), t.history.generation());
    }

    fn run(search: &mut ScreenSearch, t: &TestTerm, needle: &Needle) {
        feed(search, t);
        loop {
            match search.tick(needle) {
                Tick::Progress => {}
                Tick::Blocked => feed(search, t),
                Tick::Complete => break,
            }
        }
    }

    /// Lines of the matches, newest first.
    fn lines(search: &ScreenSearch, t: &TestTerm) -> Vec<i64> {
        (0..search.len())
            .map(|i| search.match_at(i).unwrap().start.row - t.base())
            .collect()
    }

    #[test]
    fn searches_scrollback_newest_first() {
        let mut t = TestTerm::new(20, 4, 2000);
        for i in 0..1200 {
            t.write(&format!(
                "line {i}{}\n",
                if i % 100 == 0 { " hit" } else { "" }
            ));
        }
        let needle = Needle::new("hit");
        let mut search = ScreenSearch::new();
        run(&mut search, &t, &needle);
        assert_eq!(search.len(), 12);
        let found = lines(&search, &t);
        let mut sorted = found.clone();
        sorted.sort_unstable_by(|a, b| b.cmp(a));
        assert_eq!(found, sorted);
        // The newest is "line 1100 hit"; the screen starts at line 1197.
        assert_eq!(found[0], -97);
    }

    #[test]
    fn follows_new_output() {
        let mut t = TestTerm::new(20, 4, 100);
        t.write("one hit\n");
        let needle = Needle::new("hit");
        let mut search = ScreenSearch::new();
        run(&mut search, &t, &needle);
        assert_eq!(search.len(), 1);
        let first = search.match_at(0).unwrap();

        // Push the first match into the scrollback and add two more.
        for _ in 0..10 {
            t.write("filler\n");
        }
        t.write("two hit\nthree hit\n");
        run(&mut search, &t, &needle);
        assert_eq!(search.len(), 3);
        // The old match kept its number and is now the oldest.
        assert_eq!(search.match_at(2), Some(first));
        // The screen shows the last filler line, "two", "three" and the empty line.
        assert_eq!(lines(&search, &t), vec![2, 1, -10]);
    }

    #[test]
    fn drops_matches_that_leave_the_scrollback() {
        let mut t = TestTerm::new(20, 3, 10);
        t.write("old hit\n");
        let needle = Needle::new("hit");
        let mut search = ScreenSearch::new();
        run(&mut search, &t, &needle);
        assert_eq!(search.len(), 1);
        for _ in 0..30 {
            t.write("filler\n");
        }
        run(&mut search, &t, &needle);
        assert_eq!(search.len(), 0);
    }

    #[test]
    fn selection_walks_up_and_wraps() {
        let mut t = TestTerm::new(20, 4, 100);
        t.write("a hit\nb hit\nc hit\n");
        let needle = Needle::new("hit");
        let mut search = ScreenSearch::new();
        run(&mut search, &t, &needle);
        assert!(search.select(Select::Next));
        assert_eq!(search.selected_index(), Some(0));
        assert_eq!(search.selected.unwrap().start.row - t.base(), 2);
        search.select(Select::Next);
        search.select(Select::Next);
        assert_eq!(search.selected_index(), Some(2));
        search.select(Select::Next);
        assert_eq!(search.selected_index(), Some(0));
        search.select(Select::Previous);
        assert_eq!(search.selected_index(), Some(2));
    }

    #[test]
    fn selection_survives_scrolling() {
        let mut t = TestTerm::new(20, 4, 100);
        t.write("a hit\nb hit\n");
        let needle = Needle::new("hit");
        let mut search = ScreenSearch::new();
        run(&mut search, &t, &needle);
        search.select(Select::Next);
        let selected = search.selected;
        for _ in 0..10 {
            t.write("filler\n");
        }
        t.write("c hit\n");
        run(&mut search, &t, &needle);
        assert_eq!(search.selected, selected);
        assert_eq!(search.selected_index(), Some(1));
    }

    #[test]
    fn a_match_wrapping_out_of_the_scrollback_is_found_once() {
        let mut t = TestTerm::new(10, 3, 100);
        // "needle" wraps from one row to the next; then scroll it half out of view.
        t.write("xxxxxxxneedle\n");
        let needle = Needle::new("needle");
        let mut search = ScreenSearch::new();
        run(&mut search, &t, &needle);
        assert_eq!(search.len(), 1);
        t.write("1\n");
        run(&mut search, &t, &needle);
        assert_eq!(search.len(), 1);
        t.write("2\n3\n4\n");
        run(&mut search, &t, &needle);
        assert_eq!(search.len(), 1);
    }
}
