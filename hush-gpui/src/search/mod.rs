//! Find in the terminal (⌘F), built the way Ghostty builds it
//! (`src/terminal/search` in the Ghostty repository):
//!
//! - A search thread of its own, at low priority, so typing a needle never waits
//!   on a big scrollback. It takes the terminal lock only to copy rows out and
//!   searches the copies with the lock released (`thread.rs`).
//! - The screen is searched in two parts. The active area (the bottom screenful)
//!   can still change, so it's searched again whenever the grid changes. The
//!   scrollback can't, so it's searched once, newest to oldest, a chunk at a time,
//!   and as lines scroll into it only those are searched (`screen.rs`).
//! - The rows on screen are searched separately to draw highlights, so they show
//!   up at once even while the scrollback search is still going (`terminal.rs`).
//! - Matching is byte for byte, except that ASCII letters ignore case, and
//!   soft-wrapped lines are joined so a match can span the wrap.
//! - The main and alternate screens are searched separately, so opening and
//!   closing vim doesn't throw away a finished scrollback search.
//!
//! Matches name rows by number (see `terminal::History`), so they stay valid
//! while output scrolls.

mod screen;
mod terminal;
mod thread;

use std::ops::Range;

use alacritty_terminal::grid::{Dimensions, Grid};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use memchr::memmem::Finder;

pub use thread::{SearchEvent, SearchThread, Select, SelectedMatch, ViewportMatches};

/// Matches ignore the case of ASCII letters, like Ghostty's.
pub fn same_needle(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// A cell, with its row numbered so the number stays the same while output
/// scrolls: row `Line(n)` is number `History::base + n`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Spot {
    pub row: i64,
    pub col: u16,
}

/// A match, from its first cell to its last (inclusive).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Highlight {
    pub start: Spot,
    pub end: Spot,
}

impl Highlight {
    /// The columns this match covers on `row`, if any.
    pub fn columns_on(&self, row: i64, columns: u16) -> Option<Range<u16>> {
        if row < self.start.row || row > self.end.row {
            return None;
        }
        let first = if row == self.start.row {
            self.start.col
        } else {
            0
        };
        let last = if row == self.end.row {
            self.end.col
        } else {
            columns.saturating_sub(1)
        };
        Some(first..last + 1)
    }
}

/// Which of the two screens a search or a match belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenKey {
    Primary,
    Alternate,
}

/// The needle, ready to search with.
pub(crate) struct Needle {
    finder: Finder<'static>,
}

impl Needle {
    pub fn new(needle: &str) -> Self {
        let lower = needle.to_ascii_lowercase();
        Self {
            finder: Finder::new(lower.as_bytes()).into_owned(),
        }
    }

    fn len(&self) -> usize {
        self.finder.needle().len()
    }
}

/// Rows copied out of the grid as one string to search, with the cell every byte
/// came from. Like Ghostty's sliding window, but cut at line ends, so no match
/// can cross from one copy into the next (needles have no line breaks).
#[derive(Default)]
pub(crate) struct Text {
    /// ASCII letters lowercased, everything else as UTF-8.
    bytes: Vec<u8>,
    cells: Vec<Spot>,
}

impl Text {
    /// Copies `lines` of `grid`, where `Line(0)` is row number `base`. Soft-wrapped
    /// rows are joined; every other row ends in a line break.
    pub fn push_rows(&mut self, grid: &Grid<Cell>, lines: Range<i32>, base: i64) {
        let columns = grid.columns();
        for line in lines {
            let row = &grid[Line(line)];
            let number = base + i64::from(line);
            let wrapped = row[Column(columns - 1)].flags.contains(Flags::WRAPLINE);
            let end = if wrapped {
                columns
            } else {
                (0..columns)
                    .rposition(|col| !is_blank(&row[Column(col)]))
                    .map_or(0, |col| col + 1)
            };
            for col in 0..end {
                let cell = &row[Column(col)];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                let spot = Spot {
                    row: number,
                    col: col as u16,
                };
                self.push_char(cell.c, spot);
                for &c in cell.zerowidth().unwrap_or_default() {
                    self.push_char(c, spot);
                }
            }
            if !wrapped {
                let spot = Spot {
                    row: number,
                    col: end.saturating_sub(1) as u16,
                };
                self.bytes.push(b'\n');
                self.cells.push(spot);
            }
        }
    }

    fn push_char(&mut self, c: char, spot: Spot) {
        // Tabs and never-written cells show as blanks.
        let c = if c == '\t' || c == '\0' { ' ' } else { c };
        if c.is_ascii() {
            self.bytes.push(c.to_ascii_lowercase() as u8);
            self.cells.push(spot);
        } else {
            let mut buf = [0; 4];
            for &byte in c.encode_utf8(&mut buf).as_bytes() {
                self.bytes.push(byte);
                self.cells.push(spot);
            }
        }
    }

    /// Every match, first to last. Matches may overlap ("aa" is found twice in
    /// "aaa"), as in Ghostty, which moves one byte past each match.
    pub fn find(&self, needle: &Needle) -> Vec<Highlight> {
        let len = needle.len();
        let mut found = Vec::new();
        if len == 0 {
            return found;
        }
        let mut at = 0;
        while let Some(i) = needle.finder.find(&self.bytes[at..]) {
            let start = at + i;
            found.push(Highlight {
                start: self.cells[start],
                end: self.cells[start + len - 1],
            });
            at = start + 1;
        }
        found
    }
}

fn is_blank(cell: &Cell) -> bool {
    matches!(cell.c, ' ' | '\t' | '\0') && cell.zerowidth().is_none()
}

fn wraps(grid: &Grid<Cell>, line: i32) -> bool {
    grid[Line(line)][Column(grid.columns() - 1)]
        .flags
        .contains(Flags::WRAPLINE)
}

/// The first row of the line (as the program printed it) that `line` is part of.
pub(crate) fn line_start(grid: &Grid<Cell>, mut line: i32) -> i32 {
    let top = -(grid.history_size() as i32);
    while line > top && wraps(grid, line - 1) {
        line -= 1;
    }
    line
}

/// The last row of the line that `line` is part of.
pub(crate) fn line_end(grid: &Grid<Cell>, mut line: i32) -> i32 {
    let bottom = grid.screen_lines() as i32 - 1;
    while line < bottom && wraps(grid, line) {
        line += 1;
    }
    line
}

#[cfg(test)]
pub(crate) mod tests {
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::{Config, Term};
    use alacritty_terminal::vte::ansi::Processor;

    use super::*;
    use crate::terminal::{advance, GridSize, History};

    /// A terminal to search, fed like the PTY thread feeds the real one.
    pub struct TestTerm {
        pub term: Term<VoidListener>,
        pub history: History,
        parser: Processor,
    }

    impl TestTerm {
        pub fn new(cols: u16, rows: u16, scrollback: usize) -> Self {
            let size = GridSize {
                cols,
                rows,
                cell_width: 8,
                cell_height: 16,
            };
            let config = Config {
                scrolling_history: scrollback,
                ..Config::default()
            };
            Self {
                term: Term::new(config, &size, VoidListener),
                history: History::default(),
                parser: Processor::new(),
            }
        }

        pub fn write(&mut self, text: &str) {
            advance(
                &mut self.parser,
                &mut self.term,
                &self.history,
                text.replace('\n', "\r\n").as_bytes(),
            );
        }

        pub fn base(&self) -> i64 {
            self.history.base(&self.term)
        }

        /// Matches of `needle` in the whole grid, as `(line, column)` of their starts.
        pub fn find(&self, needle: &str) -> Vec<(i32, u16)> {
            let grid = self.term.grid();
            let mut text = Text::default();
            let top = -(grid.history_size() as i32);
            text.push_rows(grid, top..grid.screen_lines() as i32, self.base());
            text.find(&Needle::new(needle))
                .into_iter()
                .map(|m| ((m.start.row - self.base()) as i32, m.start.col))
                .collect()
        }
    }

    #[test]
    fn finds_ignoring_ascii_case() {
        let mut t = TestTerm::new(20, 4, 100);
        t.write("Hello World\nhello again");
        assert_eq!(t.find("HELLO"), vec![(0, 0), (1, 0)]);
        assert_eq!(t.find("o w"), vec![(0, 4)]);
        assert!(t.find("xyz").is_empty());
    }

    #[test]
    fn non_ascii_is_exact() {
        let mut t = TestTerm::new(20, 4, 100);
        t.write("Ärger ärger");
        assert_eq!(t.find("ärger"), vec![(0, 6)]);
        assert_eq!(t.find("rger"), vec![(0, 1), (0, 7)]);
    }

    #[test]
    fn matches_overlap() {
        let mut t = TestTerm::new(20, 4, 100);
        t.write("aaaa");
        assert_eq!(t.find("aa"), vec![(0, 0), (0, 1), (0, 2)]);
    }

    #[test]
    fn joins_soft_wrapped_rows_but_not_lines() {
        let mut t = TestTerm::new(10, 4, 100);
        // The first "needle" wraps from row 0 onto row 1; the second is split by
        // a real line break and doesn't count.
        t.write("xxxxxxxneedle\nnee\ndle");
        let grid = t.term.grid();
        let mut text = Text::default();
        text.push_rows(grid, 0..4, 0);
        let found = text.find(&Needle::new("needle"));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].start, Spot { row: 0, col: 7 });
        assert_eq!(found[0].end, Spot { row: 1, col: 2 });
        assert_eq!(line_start(grid, 1), 0);
        assert_eq!(line_end(grid, 0), 1);
    }

    #[test]
    fn wide_characters_take_one_match_cell() {
        let mut t = TestTerm::new(20, 4, 100);
        t.write("日本語 text");
        assert_eq!(t.find("本語"), vec![(0, 2)]);
        assert_eq!(t.find("text"), vec![(0, 7)]);
    }

    #[test]
    fn row_numbers_survive_scrolling() {
        let mut t = TestTerm::new(20, 3, 5);
        t.write("first\n");
        let before = t.base();
        // The cursor starts on the second of three rows: 3 of 4 line feeds scroll.
        t.write("a\nb\nc\nd\n");
        assert_eq!(t.base() - before, 3);
        // The history (5 lines) fills up here, and counting goes on.
        let epoch = t.history.epoch();
        for line in ["e", "f", "g", "h", "i", "j"] {
            t.write(&format!("{line}\n"));
        }
        assert_eq!(t.base() - before, 9);
        assert_eq!(t.history.epoch(), epoch);
        // More lines in one go than the history holds can't be followed.
        t.write("1\n2\n3\n4\n5\n6\n7\n");
        assert_ne!(t.history.epoch(), epoch);
    }

    #[test]
    fn clearing_history_starts_a_new_epoch() {
        let mut t = TestTerm::new(20, 3, 50);
        t.write("1\n2\n3\n4\n5\n");
        let epoch = t.history.epoch();
        t.write("\x1b[3J");
        t.write("6\n7\n8\n9\n");
        assert_ne!(t.history.epoch(), epoch);
    }
}
