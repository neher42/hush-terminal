//! The search thread (Ghostty's `search/Thread.zig`): takes messages from the
//! UI, searches in small steps between them, and reports what changed.

use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use alacritty_terminal::event::EventListener;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::Term;
use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};

pub use super::screen::Select;
use super::screen::Tick;
use super::terminal::TerminalSearch;
use super::{same_needle, Highlight, ScreenKey};
use crate::terminal::History;

/// How often to look for terminal changes that need searching again. Ghostty
/// uses the same 24ms (about 40 times a second).
const REFRESH: Duration = Duration::from_millis(24);

enum Message {
    /// Search for this instead; empty stops searching.
    Needle(String),
    Select(Select),
    /// The view scrolled: look at the rows on screen now, not at the next refresh.
    Refresh,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SelectedMatch {
    /// Counting from the newest match.
    pub index: usize,
    pub highlight: Highlight,
    pub key: ScreenKey,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ViewportMatches {
    pub key: ScreenKey,
    pub matches: Vec<Highlight>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SearchEvent {
    /// Matches found so far on the screen showing.
    Total(usize),
    Selected(Option<SelectedMatch>),
    /// Matches on the rows on screen, to highlight.
    Viewport(ViewportMatches),
    /// Selecting a match scrolled the view.
    Scrolled,
}

/// Handle to a running search thread. Dropping it ends the thread.
pub struct SearchThread {
    tx: mpsc::Sender<Message>,
}

impl SearchThread {
    pub fn spawn<T: EventListener + Send + 'static>(
        term: Arc<FairMutex<Term<T>>>,
        history: Arc<History>,
    ) -> (Self, UnboundedReceiver<SearchEvent>) {
        let (tx, rx) = mpsc::channel();
        let (events_tx, events) = unbounded();
        std::thread::Builder::new()
            .name("search".into())
            .spawn(move || {
                lower_priority();
                Worker {
                    term,
                    history,
                    events: events_tx,
                    search: None,
                    sent: Sent::default(),
                }
                .run(rx);
            })
            .expect("failed to start the search thread");
        (Self { tx }, events)
    }

    pub fn set_needle(&self, needle: &str) {
        let _ = self.tx.send(Message::Needle(needle.to_owned()));
    }

    pub fn select(&self, to: Select) {
        let _ = self.tx.send(Message::Select(to));
    }

    pub fn refresh(&self) {
        let _ = self.tx.send(Message::Refresh);
    }
}

/// What the UI was last told, so only changes are sent.
#[derive(Default)]
struct Sent {
    key: Option<ScreenKey>,
    total: Option<usize>,
    selected: Option<(usize, Highlight)>,
}

struct Worker<T: EventListener> {
    term: Arc<FairMutex<Term<T>>>,
    history: Arc<History>,
    events: UnboundedSender<SearchEvent>,
    search: Option<TerminalSearch>,
    sent: Sent,
}

impl<T: EventListener> Worker<T> {
    fn run(mut self, rx: mpsc::Receiver<Message>) {
        let mut last_feed = Instant::now();
        let mut fed_generation = None;
        loop {
            // While there's searching to do, only peek at messages; otherwise
            // sleep until a message comes or it's time to look for changes.
            let busy = self.search.as_ref().is_some_and(|s| !s.is_complete());
            let message = if busy {
                match rx.try_recv() {
                    Ok(message) => Some(message),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => return,
                }
            } else {
                match rx.recv_timeout(REFRESH.saturating_sub(last_feed.elapsed())) {
                    Ok(message) => Some(message),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            };

            let mut feed_now = false;
            match message {
                Some(Message::Needle(needle)) => {
                    self.change_needle(&needle);
                    fed_generation = None;
                }
                Some(Message::Select(to)) => self.select(to),
                Some(Message::Refresh) => feed_now = true,
                None => {}
            }
            let Some(search) = self.search.as_mut() else {
                continue;
            };

            // Ghostty's refresh timer: pick up new output and scrolling. Skips the
            // lock entirely when nothing was written.
            if feed_now || last_feed.elapsed() >= REFRESH {
                last_feed = Instant::now();
                let generation = self.history.generation();
                if feed_now || fed_generation != Some(generation) {
                    fed_generation = Some(generation);
                    search.feed(&self.term.lock(), &self.history);
                }
            }

            if !search.is_complete() && search.tick() == Tick::Blocked {
                search.feed(&self.term.lock(), &self.history);
            }
            self.notify();
        }
    }

    fn change_needle(&mut self, needle: &str) {
        if self
            .search
            .as_ref()
            .is_some_and(|s| same_needle(s.needle(), needle))
        {
            return;
        }
        if self.search.take().is_some() {
            self.sent = Sent::default();
            self.send(SearchEvent::Total(0));
            self.send(SearchEvent::Selected(None));
            self.send(SearchEvent::Viewport(ViewportMatches {
                key: ScreenKey::Primary,
                matches: Vec::new(),
            }));
        }
        if needle.is_empty() {
            return;
        }
        let mut search = TerminalSearch::new(needle);
        search.feed(&self.term.lock(), &self.history);
        self.search = Some(search);
    }

    fn select(&mut self, to: Select) {
        let Some(search) = self.search.as_mut() else {
            return;
        };
        let scrolled = search.select(&mut self.term.lock(), &self.history, to);
        if scrolled {
            self.send(SearchEvent::Scrolled);
        }
    }

    /// Tells the UI what changed since it was last told.
    fn notify(&mut self) {
        let Some(search) = self.search.as_mut() else {
            return;
        };
        let key = search.key;
        let mut events = Vec::new();
        if self.sent.key != Some(key) {
            // Another screen: everything shown is out of date.
            self.sent = Sent {
                key: Some(key),
                ..Sent::default()
            };
        }
        if let Some(matches) = search.take_viewport() {
            events.push(SearchEvent::Viewport(ViewportMatches {
                key,
                matches: matches.to_vec(),
            }));
        }
        if let Some(screen) = search.screen() {
            let total = screen.len();
            if self.sent.total != Some(total) {
                self.sent.total = Some(total);
                events.push(SearchEvent::Total(total));
            }
            let selected = screen.selected_index().zip(screen.selected);
            if self.sent.selected != selected {
                self.sent.selected = selected;
                events.push(SearchEvent::Selected(selected.map(|(index, highlight)| {
                    SelectedMatch {
                        index,
                        highlight,
                        key,
                    }
                })));
            }
        }
        for event in events {
            self.send(event);
        }
    }

    fn send(&self, event: SearchEvent) {
        let _ = self.events.unbounded_send(event);
    }
}

/// Search can wait for the shell and the UI, as in Ghostty.
#[cfg(target_os = "macos")]
fn lower_priority() {
    const QOS_CLASS_UTILITY: u32 = 0x11;
    extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, relative_priority: i32) -> i32;
    }
    // SAFETY: only changes the scheduling class of the calling thread.
    unsafe {
        pthread_set_qos_class_self_np(QOS_CLASS_UTILITY, 0);
    }
}

#[cfg(not(target_os = "macos"))]
fn lower_priority() {}

#[cfg(test)]
mod tests {
    use alacritty_terminal::event::VoidListener;

    use super::*;
    use crate::search::tests::TestTerm;

    /// Waits for events until `done` says the latest state is what's expected.
    fn wait_for(
        events: &mut UnboundedReceiver<SearchEvent>,
        mut done: impl FnMut(&SearchEvent) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match events.try_recv() {
                Ok(event) if done(&event) => return,
                Ok(_) => {}
                Err(_) => std::thread::sleep(Duration::from_millis(2)),
            }
        }
        panic!("timed out");
    }

    fn shared(t: TestTerm) -> (Arc<FairMutex<Term<VoidListener>>>, Arc<History>) {
        (Arc::new(FairMutex::new(t.term)), Arc::new(t.history))
    }

    #[test]
    fn reports_totals_and_follows_output() {
        let mut t = TestTerm::new(20, 4, 1000);
        for i in 0..300 {
            t.write(&format!(
                "{i} {}\n",
                if i % 10 == 0 { "hit" } else { "miss" }
            ));
        }
        let (term, history) = shared(t);
        let (thread, mut events) = SearchThread::spawn(Arc::clone(&term), Arc::clone(&history));
        thread.set_needle("HIT");
        wait_for(&mut events, |e| *e == SearchEvent::Total(30));

        thread.select(Select::Next);
        wait_for(&mut events, |e| {
            matches!(
                e,
                SearchEvent::Selected(Some(SelectedMatch { index: 0, .. }))
            )
        });

        // New output is picked up by the refresh.
        {
            let mut term = term.lock();
            let mut parser = alacritty_terminal::vte::ansi::Processor::new();
            crate::terminal::advance(&mut parser, &mut term, &history, b"one more hit\r\n");
        }
        wait_for(&mut events, |e| *e == SearchEvent::Total(31));

        thread.set_needle("");
        wait_for(&mut events, |e| *e == SearchEvent::Total(0));
    }
}
