//! The find bar in the corner of a terminal, like Ghostty's search overlay: a
//! field with the match count, buttons for the next and previous match, and a
//! close button. The searching itself happens on a thread (see `search`).

use std::time::Duration;

use futures::channel::mpsc::UnboundedReceiver;
use futures::StreamExt;
use gpui::{
    div, prelude::*, px, rgb, AnyElement, ClipboardItem, Context, FocusHandle, FontWeight,
    KeyDownEvent, MouseButton, Task, Window,
};
use hush_editor::{resolve_key, EditorCommand, Key, LineEditor};

use crate::actions::{
    Copy, Cut, Find, FindNext, FindPrevious, FindSelection, HideFind, Paste, SelectAll,
};
use crate::icons::Icon;
use crate::search::{
    Highlight, ScreenKey, SearchEvent, SearchThread, Select, SelectedMatch, ViewportMatches,
};
use crate::ui;
use crate::view::TerminalView;

/// Short needles match almost everywhere, so wait for a pause in typing before
/// searching for them. Same rule as Ghostty: under 3 characters, 300ms.
const DEBOUNCE: Duration = Duration::from_millis(300);
const DEBOUNCE_BELOW: usize = 3;

pub struct SearchBar {
    editor: LineEditor,
    focus: FocusHandle,
    /// Runs while there's a needle; dropped (which stops it) when it's cleared.
    thread: Option<SearchThread>,
    events: Option<Task<()>>,
    debounce: Option<Task<()>>,
    total: Option<usize>,
    selected: Option<SelectedMatch>,
    viewport: Option<ViewportMatches>,
}

/// What the terminal draws for a search.
pub struct Marks {
    pub matches: Vec<Highlight>,
    pub selected: Option<Highlight>,
    pub key: ScreenKey,
}

impl SearchBar {
    fn new(cx: &mut Context<TerminalView>) -> Self {
        Self {
            editor: LineEditor::new(),
            focus: cx.focus_handle(),
            thread: None,
            events: None,
            debounce: None,
            total: None,
            selected: None,
            viewport: None,
        }
    }

    pub fn marks(&self) -> Option<Marks> {
        let viewport = self.viewport.as_ref()?;
        let selected = self
            .selected
            .as_ref()
            .filter(|s| s.key == viewport.key)
            .map(|s| s.highlight);
        Some(Marks {
            matches: viewport.matches.clone(),
            selected,
            key: viewport.key,
        })
    }

    /// The view scrolled; the search thread should look at the new rows now.
    pub fn view_scrolled(&self) {
        if let Some(thread) = &self.thread {
            thread.refresh();
        }
    }

    fn count(&self) -> Option<String> {
        match (&self.selected, self.total) {
            (Some(selected), Some(total)) => Some(format!("{}/{}", selected.index + 1, total)),
            (Some(selected), None) => Some(format!("{}/?", selected.index + 1)),
            (None, Some(total)) => Some(format!("-/{total}")),
            (None, None) => None,
        }
    }
}

impl TerminalView {
    /// ⌘F: shows the find bar, or selects its text if it's already there.
    pub(crate) fn find(&mut self, _: &Find, window: &mut Window, cx: &mut Context<Self>) {
        let bar = self.search.get_or_insert_with(|| SearchBar::new(cx));
        bar.editor.select_all();
        window.focus(&bar.focus);
        cx.notify();
    }

    /// ⌘E: searches for the selected text.
    pub(crate) fn find_selection(
        &mut self,
        _: &FindSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(text) = self.terminal.term.lock().selection_to_string() else {
            return;
        };
        let needle = text
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("");
        if needle.is_empty() {
            return;
        }
        let bar = self.search.get_or_insert_with(|| SearchBar::new(cx));
        bar.editor.reset(needle);
        bar.editor.select_all();
        window.focus(&bar.focus);
        self.send_needle(needle.to_owned(), cx);
    }

    /// ⇧⌘F, Esc or the close button: hides the bar and stops searching.
    pub(crate) fn hide_find(&mut self, _: &HideFind, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.take().is_some() {
            window.focus(self.focus_handle());
            cx.notify();
        }
    }

    pub(crate) fn find_next(&mut self, _: &FindNext, _: &mut Window, cx: &mut Context<Self>) {
        self.navigate(Select::Next, cx);
    }

    pub(crate) fn find_previous(
        &mut self,
        _: &FindPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate(Select::Previous, cx);
    }

    fn navigate(&mut self, to: Select, cx: &mut Context<Self>) {
        let Some(bar) = self.search.as_mut() else {
            return;
        };
        // Don't wait out the typing pause when asked for a match.
        if bar.debounce.take().is_some() {
            let needle = bar.editor.text().to_owned();
            self.send_needle(needle, cx);
        }
        if let Some(thread) = self.search.as_ref().and_then(|bar| bar.thread.as_ref()) {
            thread.select(to);
        }
    }

    fn needle_changed(&mut self, cx: &mut Context<Self>) {
        let Some(bar) = self.search.as_mut() else {
            return;
        };
        let needle = bar.editor.text().to_owned();
        if needle.is_empty() || needle.chars().count() >= DEBOUNCE_BELOW {
            bar.debounce = None;
            self.send_needle(needle, cx);
            return;
        }
        bar.debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            let _ = this.update(cx, |view, cx| {
                if let Some(bar) = view.search.as_mut() {
                    bar.debounce = None;
                }
                view.send_needle(needle, cx);
            });
        }));
    }

    /// Hands the needle to the search thread, starting it for the first needle and
    /// stopping it when the needle is cleared.
    fn send_needle(&mut self, needle: String, cx: &mut Context<Self>) {
        let term = self.terminal.term.clone();
        let history = self.terminal.history.clone();
        let Some(bar) = self.search.as_mut() else {
            return;
        };
        if needle.is_empty() {
            bar.thread = None;
            bar.events = None;
            bar.total = None;
            bar.selected = None;
            bar.viewport = None;
            cx.notify();
            return;
        }
        if bar.thread.is_none() {
            let (thread, events) = SearchThread::spawn(term, history);
            bar.thread = Some(thread);
            bar.events = Some(cx.spawn(async move |this, cx| receive(this, events, cx).await));
        }
        if let Some(thread) = &bar.thread {
            thread.set_needle(&needle);
        }
    }

    fn search_event(&mut self, event: SearchEvent) {
        let Some(bar) = self.search.as_mut() else {
            return;
        };
        match event {
            SearchEvent::Total(total) => bar.total = Some(total),
            SearchEvent::Selected(selected) => bar.selected = selected,
            SearchEvent::Viewport(matches) => bar.viewport = Some(matches),
            SearchEvent::Scrolled => {
                self.update_hover();
            }
        }
    }

    fn search_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Nothing typed here reaches the terminal behind the bar.
        cx.stop_propagation();
        let Some(bar) = self.search.as_mut() else {
            return;
        };
        let keystroke = &event.keystroke;
        let m = &keystroke.modifiers;
        match keystroke.key.as_str() {
            "enter" if !m.platform && !m.control => {
                let to = if m.shift {
                    Select::Previous
                } else {
                    Select::Next
                };
                self.navigate(to, cx);
                return;
            }
            // Like Ghostty: Esc goes back to the terminal, or closes the bar if it's empty.
            "escape" => {
                if bar.editor.is_empty() {
                    self.hide_find(&HideFind, window, cx);
                } else {
                    window.focus(self.focus_handle());
                    cx.notify();
                }
                return;
            }
            "tab" => return,
            _ => {}
        }
        let key = Key {
            key: &keystroke.key,
            key_char: keystroke.key_char.as_deref(),
            ctrl: m.control,
            alt: m.alt,
            shift: m.shift,
            cmd: m.platform,
        };
        let editor = &mut bar.editor;
        let before = editor.text().to_owned();
        match resolve_key(&key, false) {
            Some(EditorCommand::Move {
                unit,
                direction,
                extend,
            }) => editor.move_by(unit, direction, extend),
            Some(EditorCommand::Delete { unit, direction }) => {
                editor.delete(unit, direction);
            }
            Some(EditorCommand::DeleteShellWord) => {
                editor.delete_shell_word();
            }
            Some(EditorCommand::Undo) => {
                editor.undo();
            }
            Some(EditorCommand::Redo) => {
                editor.redo();
            }
            Some(_) => {}
            None => {
                if let Some(text) = keystroke.key_char.as_deref() {
                    if !m.control && !m.platform {
                        editor.insert(text);
                    }
                }
            }
        }
        if editor.text() != before {
            self.needle_changed(cx);
        }
        cx.notify();
    }

    fn search_paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let Some(bar) = self.search.as_mut() else {
            return;
        };
        // One line: a needle can't match across a line break.
        let text = text.lines().next().unwrap_or("").to_owned();
        bar.editor.insert(&text);
        self.needle_changed(cx);
        cx.notify();
    }

    fn search_copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.search.as_ref().and_then(selected_text) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn search_cut(&mut self, _: &Cut, _: &mut Window, cx: &mut Context<Self>) {
        let Some(bar) = self.search.as_mut() else {
            return;
        };
        let Some(text) = selected_text(bar) else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        if let Some(range) = bar.editor.selection() {
            bar.editor.delete_range(range.start, range.end);
        }
        self.needle_changed(cx);
        cx.notify();
    }

    fn search_select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(bar) = self.search.as_mut() {
            bar.editor.select_all();
            cx.notify();
        }
    }

    pub(crate) fn render_search_bar(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let bar = self.search.as_ref()?;
        let palette = self.palette;
        let focused = bar.focus.is_focused(window);
        let text = bar.editor.text();
        let caret = || {
            div()
                .flex_none()
                .w(px(1.5))
                .h(px(15.))
                .bg(rgb(palette.accent))
        };

        let mut field_text = div()
            .flex()
            .items_center()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap();
        match bar.editor.selection().filter(|range| !range.is_empty()) {
            Some(range) => {
                let selection = rgb(palette.selection);
                field_text = field_text
                    .child(text[..range.start].to_owned())
                    .child(
                        div()
                            .bg(gpui::Rgba {
                                a: palette.selection_alpha + 0.15,
                                ..selection
                            })
                            .child(text[range.clone()].to_owned()),
                    )
                    .child(text[range.end..].to_owned());
            }
            None => {
                let cursor = bar.editor.cursor();
                field_text = field_text.child(text[..cursor].to_owned());
                if focused {
                    field_text = field_text.child(caret());
                }
                if text.is_empty() {
                    field_text =
                        field_text.child(div().text_color(rgb(palette.muted)).child("Search"));
                } else {
                    field_text = field_text.child(text[cursor..].to_owned());
                }
            }
        }

        let field = div()
            .id("search-field")
            .track_focus(&bar.focus)
            .key_context("SearchField")
            .on_key_down(cx.listener(Self::search_key_down))
            .on_action(cx.listener(Self::search_paste))
            .on_action(cx.listener(Self::search_copy))
            .on_action(cx.listener(Self::search_cut))
            .on_action(cx.listener(Self::search_select_all))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    cx.stop_propagation();
                    if let Some(bar) = view.search.as_ref() {
                        window.focus(&bar.focus);
                    }
                    cx.notify();
                }),
            )
            .cursor_text()
            .w(px(230.))
            .h(px(26.))
            .flex()
            .items_center()
            .gap(px(6.))
            .pl(px(8.))
            .pr(px(8.))
            .rounded(px(6.))
            .bg(gpui::Rgba {
                a: 0.08,
                ..rgb(palette.foreground)
            })
            .border_1()
            .border_color(if focused {
                rgb(palette.accent)
            } else {
                gpui::Rgba {
                    a: 0.,
                    ..rgb(palette.accent)
                }
            })
            .text_color(rgb(palette.foreground))
            .child(field_text)
            .children(bar.count().map(|count| {
                div()
                    .flex_none()
                    .text_size(px(11.))
                    .text_color(rgb(palette.muted))
                    .child(count)
            }));

        // Ghostty's up chevron goes to the next match, which is further up.
        let next = ui::icon_button("search-next", Icon::ChevronUp, false, palette)
            .on_click(cx.listener(|view, _, _, cx| view.navigate(Select::Next, cx)))
            .tooltip(ui::tooltip("Next match (⌘G)", palette));
        let previous = ui::icon_button("search-previous", Icon::ChevronDown, false, palette)
            .on_click(cx.listener(|view, _, _, cx| view.navigate(Select::Previous, cx)))
            .tooltip(ui::tooltip("Previous match (⇧⌘G)", palette));
        let close = ui::icon_button("search-close", Icon::Close, false, palette)
            .on_click(cx.listener(|view, _, window, cx| view.hide_find(&HideFind, window, cx)))
            .tooltip(ui::tooltip("Close (Esc)", palette));

        Some(
            div()
                .id("search-bar")
                .absolute()
                .top(px(0.))
                .right(px(0.))
                .cursor_default()
                .flex()
                .items_center()
                .gap(px(2.))
                .p(px(6.))
                .rounded(px(8.))
                .bg(rgb(palette.menu))
                .border_1()
                .border_color(rgb(palette.line))
                .shadow(ui::shadow(palette))
                .font_family(ui::UI_FONT)
                .text_size(px(13.))
                .font_weight(FontWeight::NORMAL)
                // Clicks on the bar stay on the bar.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(field)
                .child(next)
                .child(previous)
                .child(close)
                .into_any_element(),
        )
    }
}

fn selected_text(bar: &SearchBar) -> Option<String> {
    let range = bar.editor.selection().filter(|range| !range.is_empty())?;
    Some(bar.editor.text()[range].to_owned())
}

/// Applies what the search thread reports, a batch at a time.
async fn receive(
    this: gpui::WeakEntity<TerminalView>,
    mut events: UnboundedReceiver<SearchEvent>,
    cx: &mut gpui::AsyncApp,
) {
    while let Some(first) = events.next().await {
        let mut batch = vec![first];
        while let Ok(next) = events.try_recv() {
            batch.push(next);
        }
        let alive = this.update(cx, |view, cx| {
            for event in batch {
                view.search_event(event);
            }
            cx.notify();
        });
        if alive.is_err() {
            break;
        }
    }
}
