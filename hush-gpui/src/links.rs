//! Links in the terminal, opened with ⌘-click: hyperlinks programs print with
//! OSC 8 (`ls --hyperlink`, gcc, cargo), and plain URLs in the text.

use std::ops::RangeInclusive;

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Boundary, Direction, Point};
use alacritty_terminal::term::search::{RegexIter, RegexSearch};
use alacritty_terminal::term::Term;

/// Schemes Hush opens. Output can't make it launch other apps through their
/// own URL schemes, and Hush's own block tags (`hush-prompt:`) never match.
const SCHEMES: [&str; 5] = ["http://", "https://", "ftp://", "file://", "mailto:"];

/// URLs in plain text, much like alacritty's default hint.
const URL: &str =
    r#"(https?://|ftp://|file://|mailto:)[^\u{0000}-\u{001F}\u{007F}-\u{009F}<>"\s{}\^⟨⟩`\\]+"#;

/// Punctuation that usually ends a sentence rather than the URL before it.
const TRAILING: &[char] = &['.', ',', ';', ':', '!', '?', '\'', '"'];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// The cells it covers.
    pub cells: RangeInclusive<Point>,
    pub target: String,
}

/// Finds links; keeps the compiled URL search between lookups.
pub struct LinkFinder {
    url: RegexSearch,
}

impl Default for LinkFinder {
    fn default() -> Self {
        Self {
            url: RegexSearch::new(URL).expect("the URL pattern compiles"),
        }
    }
}

impl LinkFinder {
    /// The link at `point`, if there is one Hush opens.
    pub fn link_at<T>(&mut self, term: &Term<T>, point: Point) -> Option<Link> {
        hyperlink_at(term, point).or_else(|| self.url_at(term, point))
    }

    fn url_at<T>(&mut self, term: &Term<T>, point: Point) -> Option<Link> {
        // Search the whole line, wrapped rows included.
        let start = term.line_search_left(point);
        let end = term.line_search_right(point);
        let found = RegexIter::new(start, end, Direction::Right, term, &mut self.url)
            .find(|found| found.contains(&point))?;
        let text = term.bounds_to_string(*found.start(), *found.end());
        let target = trim_url(&text);
        let trimmed = text.chars().count() - target.chars().count();
        let last = found.end().sub(term, Boundary::Grid, trimmed);
        (point <= last).then(|| Link {
            cells: *found.start()..=last,
            target: target.to_owned(),
        })
    }
}

/// An OSC 8 hyperlink: the run of cells around `point` that share it.
fn hyperlink_at<T>(term: &Term<T>, point: Point) -> Option<Link> {
    let link = term.grid()[point].hyperlink()?;
    if !opens(link.uri()) {
        return None;
    }
    let same = |at: Point| term.grid()[at].hyperlink().as_ref() == Some(&link);
    let (top, bottom) = (term.topmost_line(), term.bottommost_line());
    let mut start = point;
    loop {
        let before = start.sub(term, Boundary::Grid, 1);
        if before == start || before.line < top || !same(before) {
            break;
        }
        start = before;
    }
    let mut end = point;
    loop {
        let after = end.add(term, Boundary::Grid, 1);
        if after == end || after.line > bottom || !same(after) {
            break;
        }
        end = after;
    }
    Some(Link {
        cells: start..=end,
        target: link.uri().to_owned(),
    })
}

fn opens(uri: &str) -> bool {
    let lower = uri.to_ascii_lowercase();
    SCHEMES.iter().any(|scheme| lower.starts_with(scheme))
}

/// Drops sentence punctuation after a URL, and a closing parenthesis it
/// doesn't open itself, as in "(see https://example.com)".
fn trim_url(url: &str) -> &str {
    let mut url = url;
    loop {
        let before = url;
        url = url.trim_end_matches(TRAILING);
        if url.ends_with(')') && url.matches('(').count() < url.matches(')').count() {
            url = &url[..url.len() - 1];
        }
        if url == before {
            return url;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::index::{Column, Line};
    use alacritty_terminal::term::Config;
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    use crate::blocks::Tag;
    use crate::terminal::GridSize;

    fn term(cols: u16, text: &str) -> Term<VoidListener> {
        let size = GridSize {
            cols,
            rows: 5,
            cell_width: 8,
            cell_height: 16,
        };
        let mut term = Term::new(Config::default(), &size, VoidListener);
        Processor::<StdSyncHandler>::new().advance(&mut term, text.as_bytes());
        term
    }

    fn at(line: i32, column: usize) -> Point {
        Point::new(Line(line), Column(column))
    }

    #[test]
    fn finds_a_url_in_text() {
        let t = term(80, "see https://example.com/a?b=1. ok");
        let link = LinkFinder::default().link_at(&t, at(0, 10)).unwrap();
        assert_eq!(link.target, "https://example.com/a?b=1");
        assert_eq!(link.cells, at(0, 4)..=at(0, 28));
        assert_eq!(LinkFinder::default().link_at(&t, at(0, 1)), None);
        // The trimmed period isn't part of the link.
        assert_eq!(LinkFinder::default().link_at(&t, at(0, 29)), None);
    }

    #[test]
    fn follows_a_url_across_wrapped_rows() {
        let t = term(20, "go to https://example.com/long/path now");
        let link = LinkFinder::default().link_at(&t, at(1, 2)).unwrap();
        assert_eq!(link.target, "https://example.com/long/path");
    }

    #[test]
    fn trims_punctuation_and_unmatched_parentheses() {
        assert_eq!(trim_url("https://a.com/x)."), "https://a.com/x");
        assert_eq!(
            trim_url("https://en.wikipedia.org/wiki/Rust_(language)"),
            "https://en.wikipedia.org/wiki/Rust_(language)"
        );
        assert_eq!(trim_url("https://a.com/?q=1',"), "https://a.com/?q=1");
    }

    #[test]
    fn finds_osc8_hyperlinks() {
        let t = term(
            80,
            "ls: \x1b]8;;file:///tmp/notes.txt\x1b\\notes.txt\x1b]8;;\x1b\\ done",
        );
        let link = LinkFinder::default().link_at(&t, at(0, 6)).unwrap();
        assert_eq!(link.target, "file:///tmp/notes.txt");
        assert_eq!(link.cells, at(0, 4)..=at(0, 12));
    }

    #[test]
    fn ignores_other_schemes_and_hush_tags() {
        let t = term(80, "\x1b]8;;javascript:alert(1)\x1b\\click\x1b]8;;\x1b\\");
        assert_eq!(LinkFinder::default().link_at(&t, at(0, 1)), None);

        let mut t = term(80, "");
        t.grid_mut()
            .cursor
            .template
            .set_hyperlink(Some(Tag::Prompt.link(1)));
        Processor::<StdSyncHandler>::new().advance(&mut t, b"$ ");
        assert_eq!(LinkFinder::default().link_at(&t, at(0, 0)), None);
    }
}
