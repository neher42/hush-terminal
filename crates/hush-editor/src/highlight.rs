use std::mem;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Plain,
    Command,
    UnknownCommand,
    /// Reserved words such as `if`, `for`, `do` and `{`.
    Keyword,
    Flag,
    String,
    Variable,
    Operator,
    Comment,
}

impl Style {
    /// ANSI palette index (8 = bright black), so colors follow the theme and
    /// zsh can match them.
    pub fn color(self) -> Option<u8> {
        match self {
            Style::Plain => None,
            Style::Command => Some(4),
            Style::UnknownCommand => Some(1),
            Style::Keyword => Some(6),
            Style::Flag => Some(5),
            Style::String => Some(2),
            Style::Variable => Some(3),
            Style::Operator | Style::Comment => Some(8),
        }
    }
}

/// A styled byte range of the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub style: Style,
}

/// Commands that run the command after them, e.g. `sudo git push`, with their
/// options that take a value, e.g. `sudo -u root ls`.
const PREFIX_COMMANDS: &[(&str, &[&str])] = &[
    (
        "sudo",
        &["-u", "-g", "-p", "-C", "-D", "-r", "-t", "-U", "-T", "-R"],
    ),
    ("doas", &["-u", "-C"]),
    ("env", &["-u", "-C", "-S", "-P"]),
    ("nice", &["-n"]),
    (
        "xargs",
        &[
            "-I", "-J", "-L", "-P", "-R", "-S", "-E", "-a", "-d", "-n", "-s",
        ],
    ),
    ("watch", &["-n"]),
    ("exec", &["-a"]),
    ("caffeinate", &["-t", "-w"]),
    ("nohup", &[]),
    ("command", &[]),
    ("builtin", &[]),
    ("noglob", &[]),
    ("nocorrect", &[]),
];

/// Commands whose arguments can be assignments, e.g. `export PATH=...`.
const DECLARATION_COMMANDS: &[&str] = &[
    "export", "local", "declare", "typeset", "readonly", "integer", "float",
];

/// Two-character control operators; the rest are single characters.
const CONTROL_OPERATORS: &[&str] = &[";;", ";&", ";|", "||", "|&", "&&", "&!", "&|"];

/// Redirection operators, longest first.
const REDIRECTIONS: &[&str] = &[
    "&>>", "&>", "<<<", "<<-", "<<", "<>", "<&", ">>&", ">>|", ">>!", ">>", ">|", ">!", ">&", "<",
    ">",
];

/// Splits a command into styled spans. `is_known` returns `None` while the
/// available commands are unknown, which counts as known. A command that ends
/// at `cursor` is never marked unknown because it is still being typed.
pub fn highlight(
    text: &str,
    is_known: impl Fn(&str) -> Option<bool>,
    cursor: Option<usize>,
) -> Vec<Span> {
    let mut highlighter = Highlighter {
        text,
        is_known,
        cursor,
        spans: Vec::new(),
        heredocs: Vec::new(),
    };
    highlighter.list(0, Close::End, Expect::Command);
    highlighter.spans
}

/// What ends a command list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Close {
    End,
    /// `)` of `$(...)`, `(...)` or `<(...)`.
    Paren,
    Backtick,
}

/// What the next word is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Expect {
    #[default]
    Command,
    Argument,
    /// The variable of `for` or `select`.
    LoopVar,
    /// The word `case` looks at.
    CaseWord,
    /// The name after `function`.
    FunctionName,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Redirect {
    File,
    HereDoc { strip_tabs: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InFor {
    Loop,
    Case,
}

/// Where the scanner is within one command list.
#[derive(Debug, Default)]
struct State {
    expect: Expect,
    /// Options that take a value, while the words after a prefix command such
    /// as `sudo` are still its options.
    prefix: Option<&'static [&'static str]>,
    /// The next word is the value of a prefix command's option.
    option_value: bool,
    /// The next word is a redirection target.
    redirect: Option<Redirect>,
    /// `in` would be a keyword here.
    want_in: Option<InFor>,
    /// Between `case ... in` and `esac`, before a pattern's `)`.
    case_patterns: bool,
    case_depth: usize,
    /// Inside `[[ ... ]]`.
    test_depth: usize,
    /// Inside `{ ... }`.
    brace_depth: usize,
    /// Arguments of `export` and the like can be assignments.
    declaration: bool,
}

impl State {
    fn new(expect: Expect) -> Self {
        State {
            expect,
            ..State::default()
        }
    }

    /// A new command starts, e.g. after `;`, `&&` or `then`.
    fn next_command(&mut self) {
        self.expect = Expect::Command;
        self.prefix = None;
        self.option_value = false;
        self.redirect = None;
        self.want_in = None;
        self.declaration = false;
    }
}

struct Highlighter<'a, F> {
    text: &'a str,
    is_known: F,
    cursor: Option<usize>,
    spans: Vec<Span>,
    /// Here-document delimiters whose bodies start on the next line, and
    /// whether they strip leading tabs (`<<-`).
    heredocs: Vec<(String, bool)>,
}

impl<F: Fn(&str) -> Option<bool>> Highlighter<'_, F> {
    /// Highlights commands from `start` until `close`; returns where it stopped.
    fn list(&mut self, start: usize, close: Close, expect: Expect) -> usize {
        let text = self.text;
        let mut state = State::new(expect);
        let mut i = start;
        while let Some(ch) = text[i..].chars().next() {
            let next = text[i + ch.len_utf8()..].chars().next();
            match ch {
                '\n' => {
                    i = self.heredoc_bodies(i + 1);
                    state.next_command();
                }
                '\\' if next == Some('\n') => i += 2,
                c if c.is_whitespace() => i += c.len_utf8(),
                '#' if i == start
                    || text[..i].ends_with(|c: char| c.is_whitespace() || ";|&(".contains(c)) =>
                {
                    let end = text[i..].find('\n').map_or(text.len(), |n| i + n);
                    self.push(i, end, Style::Comment);
                    i = end;
                }
                ')' => {
                    self.push(i, i + 1, Style::Operator);
                    i += 1;
                    if state.case_patterns {
                        state.case_patterns = false;
                        state.next_command();
                    } else if close == Close::Paren {
                        return i;
                    } else {
                        state.expect = Expect::Argument;
                    }
                }
                '`' if close == Close::Backtick => {
                    self.push(i, i + 1, Style::Operator);
                    return i + 1;
                }
                '(' => i = self.open_paren(&mut state, i),
                '&' if next == Some('>') => i = self.redirect(&mut state, i, i),
                ';' | '|' | '&' => {
                    let rest = &text[i..];
                    let len = if CONTROL_OPERATORS.iter().any(|op| rest.starts_with(op)) {
                        2
                    } else {
                        1
                    };
                    self.push(i, i + len, Style::Operator);
                    if state.case_depth > 0
                        && [";;", ";&", ";|"].iter().any(|op| rest.starts_with(op))
                    {
                        state.case_patterns = true;
                    }
                    state.next_command();
                    i += len;
                }
                '<' | '>' => i = self.redirect(&mut state, i, i),
                _ => {
                    // A file descriptor such as the 2 in `2>&1`.
                    let digits = text[i..]
                        .find(|c: char| !c.is_ascii_digit())
                        .map_or(text.len(), |n| i + n);
                    i = if digits > i && text[digits..].starts_with(['<', '>']) {
                        self.redirect(&mut state, i, digits)
                    } else {
                        self.word(&mut state, i, close)
                    };
                }
            }
        }
        i
    }

    fn open_paren(&mut self, state: &mut State, i: usize) -> usize {
        let rest = &self.text[i + 1..];
        if state.case_patterns {
            // The optional `(` before a case pattern.
            self.push(i, i + 1, Style::Operator);
            return i + 1;
        }
        if state.expect == Expect::Command && rest.starts_with('(') {
            state.expect = Expect::Argument;
            return self.arithmetic(i, 2);
        }
        if rest.starts_with(')') {
            // `name()` defines a function.
            self.push(i, i + 2, Style::Operator);
            state.next_command();
            return i + 2;
        }
        self.push(i, i + 1, Style::Operator);
        state.expect = Expect::Argument;
        self.list(i + 1, Close::Paren, Expect::Command)
    }

    /// A redirection whose file descriptor starts at `start` and operator at `op`.
    fn redirect(&mut self, state: &mut State, start: usize, op: usize) -> usize {
        let text = self.text;
        let token = REDIRECTIONS
            .iter()
            .find(|r| text[op..].starts_with(*r))
            .copied()
            .unwrap_or("");
        let end = op + token.len().max(1);
        if matches!(token, "<" | ">") && text[end..].starts_with('(') {
            // Process substitution: `<(...)`.
            self.push(start, end + 1, Style::Operator);
            return self.list(end + 1, Close::Paren, Expect::Command);
        }
        if token.ends_with('&') {
            // `2>&1` or `>&-` need no target.
            let fd_end = text[end..]
                .find(|c: char| !(c.is_ascii_digit() || c == '-'))
                .map_or(text.len(), |n| end + n);
            if fd_end > end {
                self.push(start, fd_end, Style::Operator);
                return fd_end;
            }
        }
        self.push(start, end, Style::Operator);
        state.redirect = Some(match token {
            "<<" => Redirect::HereDoc { strip_tabs: false },
            "<<-" => Redirect::HereDoc { strip_tabs: true },
            _ => Redirect::File,
        });
        end
    }

    fn word(&mut self, state: &mut State, start: usize, close: Close) -> usize {
        let mark = self.spans.len();
        let end = self.scan_word(start, close);
        if end == start {
            // Not reachable for the characters `list` hands over; never loop.
            return start + self.text[start..].chars().next().map_or(1, char::len_utf8);
        }
        self.classify(state, start, end, mark)
    }

    /// Finds the end of the word at `start`, marking strings, variables and
    /// substitutions inside it.
    fn scan_word(&mut self, start: usize, close: Close) -> usize {
        let text = self.text;
        let mut i = start;
        while let Some(ch) = text[i..].chars().next() {
            match ch {
                c if c.is_whitespace() => break,
                '`' if close == Close::Backtick => break,
                '`' => {
                    self.push(i, i + 1, Style::Operator);
                    i = self.list(i + 1, Close::Backtick, Expect::Command);
                }
                // A glob qualifier or group such as `*(.)` or `^(a|b)`.
                '(' if i > start
                    && !text[..i].ends_with(['$', '<', '>', '='])
                    && !text[i + 1..].starts_with(')') =>
                {
                    i = matching(text, i, '(', ')');
                }
                '|' | '&' | ';' | '<' | '>' | '(' | ')' => break,
                '\\' => i += 1 + text[i + 1..].chars().next().map_or(0, char::len_utf8),
                '\'' => {
                    let end = text[i + 1..].find('\'').map_or(text.len(), |n| i + n + 2);
                    self.push(i, end, Style::String);
                    i = end;
                }
                '"' => i = self.double_quoted(i, i, close),
                '$' => i = self.dollar(i, close),
                _ => i += ch.len_utf8(),
            }
        }
        i
    }

    /// Styles the word from `start` to `end`, whose inner spans begin at `mark`.
    fn classify(&mut self, state: &mut State, start: usize, end: usize, mark: usize) -> usize {
        let word = &self.text[start..end];
        if let Some(redirect) = state.redirect.take() {
            if let Redirect::HereDoc { strip_tabs } = redirect {
                self.restyle(mark, start, end, Style::String);
                self.heredocs.push((unquote(word), strip_tabs));
            }
            return end;
        }
        if state.case_patterns {
            if word == "esac" {
                self.restyle(mark, start, end, Style::Keyword);
                state.case_patterns = false;
                state.case_depth = state.case_depth.saturating_sub(1);
                state.expect = Expect::Argument;
            }
            return end;
        }
        if let Some(kind) = state.want_in.take() {
            if word == "in" {
                self.restyle(mark, start, end, Style::Keyword);
                if kind == InFor::Case {
                    state.case_patterns = true;
                    state.case_depth += 1;
                }
                return end;
            }
        }
        if mem::take(&mut state.option_value) {
            return end;
        }
        match state.expect {
            Expect::Command => return self.command(state, start, end, mark),
            Expect::Argument => self.argument(state, start, end, mark),
            Expect::LoopVar => {
                self.restyle(mark, start, end, Style::Variable);
                state.want_in = Some(InFor::Loop);
                state.expect = Expect::Argument;
            }
            Expect::CaseWord => {
                state.want_in = Some(InFor::Case);
                state.expect = Expect::Argument;
            }
            Expect::FunctionName => {
                self.restyle(mark, start, end, Style::Command);
                state.expect = Expect::Command;
            }
        }
        end
    }

    fn command(&mut self, state: &mut State, start: usize, end: usize, mark: usize) -> usize {
        let text = self.text;
        let word = &text[start..end];
        if let Some(options) = state.prefix {
            if word.starts_with('-') {
                self.restyle(mark, start, end, Style::Flag);
                state.option_value = options.contains(&word);
                return end;
            }
        }
        if let Some(len) = assignment_len(word) {
            self.prefix_span(mark, start, start + len, Style::Variable);
            if len == word.len() && text[end..].starts_with('(') {
                // An array: `list=(a b c)`.
                self.push(end, end + 1, Style::Operator);
                return self.list(end + 1, Close::Paren, Expect::Argument);
            }
            return end;
        }
        let expands = self.spans[mark..]
            .iter()
            .any(|s| matches!(s.style, Style::Variable | Style::Operator));
        if expands {
            // `$EDITOR file`: the command is only known when it runs.
            state.expect = Expect::Argument;
            return end;
        }
        if self.keyword(state, word) {
            self.restyle(mark, start, end, Style::Keyword);
            return end;
        }
        if word.len() > 1 && word.starts_with('!') {
            // History expansion such as `!!`.
            self.restyle(mark, start, end, Style::Variable);
            state.expect = Expect::Argument;
            return end;
        }

        let name = unquote(word);
        let known = (self.is_known)(&name).unwrap_or(true);
        let still_typing = self.cursor == Some(end);
        let defines_function = text[end..]
            .trim_start_matches([' ', '\t'])
            .starts_with("()");
        let style = if known || still_typing || defines_function || name.contains('/') {
            Style::Command
        } else {
            Style::UnknownCommand
        };
        self.restyle(mark, start, end, style);
        match PREFIX_COMMANDS.iter().find(|(prefix, _)| *prefix == name) {
            Some((_, options)) => state.prefix = Some(options),
            None => {
                state.prefix = None;
                state.expect = Expect::Argument;
                state.declaration = DECLARATION_COMMANDS.contains(&name.as_str());
            }
        }
        end
    }

    /// Updates the state for a reserved word in command position; false if
    /// `word` isn't one.
    fn keyword(&mut self, state: &mut State, word: &str) -> bool {
        match word {
            "if" | "then" | "else" | "elif" | "while" | "until" | "do" | "!" | "time"
            | "coproc" => state.next_command(),
            "{" => {
                state.brace_depth += 1;
                state.next_command();
            }
            "}" => {
                state.brace_depth = state.brace_depth.saturating_sub(1);
                state.expect = Expect::Argument;
            }
            "fi" | "done" => state.expect = Expect::Argument,
            "esac" => {
                state.case_depth = state.case_depth.saturating_sub(1);
                state.expect = Expect::Argument;
            }
            "[[" => {
                state.test_depth += 1;
                state.expect = Expect::Argument;
            }
            "for" | "select" | "foreach" => state.expect = Expect::LoopVar,
            "case" => state.expect = Expect::CaseWord,
            "function" => state.expect = Expect::FunctionName,
            _ => return false,
        }
        true
    }

    fn argument(&mut self, state: &mut State, start: usize, end: usize, mark: usize) {
        let word = &self.text[start..end];
        if state.test_depth > 0 && word == "]]" {
            state.test_depth -= 1;
            self.restyle(mark, start, end, Style::Keyword);
        } else if state.brace_depth > 0 && word == "}" {
            state.brace_depth -= 1;
            self.restyle(mark, start, end, Style::Keyword);
        } else if word.starts_with('-') {
            match word.find('=') {
                // `--color=auto`: the value keeps its own colors.
                Some(eq) if word.starts_with("--") => {
                    self.prefix_span(mark, start, start + eq + 1, Style::Flag);
                }
                _ => self.restyle(mark, start, end, Style::Flag),
            }
        } else if state.declaration {
            if let Some(len) = assignment_len(word) {
                self.prefix_span(mark, start, start + len, Style::Variable);
            }
        }
    }

    /// `$NAME`, `${...}`, `$(...)`, `$((...))` or `$'...'` at `i`.
    fn dollar(&mut self, i: usize, close: Close) -> usize {
        let text = self.text;
        let rest = &text[i + 1..];
        if rest.starts_with("((") {
            return self.arithmetic(i, 3);
        }
        if rest.starts_with('(') {
            self.push(i, i + 2, Style::Operator);
            return self.list(i + 2, Close::Paren, Expect::Command);
        }
        if rest.starts_with('{') {
            let end = matching(text, i + 1, '{', '}');
            self.push(i, end, Style::Variable);
            return end;
        }
        if rest.starts_with('\'') {
            let end = ansi_c_string_end(text, i + 2);
            self.push(i, end, Style::String);
            return end;
        }
        if rest.starts_with('"') {
            return self.double_quoted(i, i + 1, close);
        }
        let end = i + variable_len(&text[i..]);
        self.push(i, end, Style::Variable);
        end
    }

    /// A `"..."` string opening at `quote`, styled from `start`, with its
    /// variables and substitutions marked.
    fn double_quoted(&mut self, start: usize, quote: usize, close: Close) -> usize {
        let text = self.text;
        let mut segment = start;
        let mut i = quote + 1;
        while let Some(ch) = text[i..].chars().next() {
            match ch {
                '"' => {
                    self.push(segment, i + 1, Style::String);
                    return i + 1;
                }
                '\\' => i += 1 + text[i + 1..].chars().next().map_or(0, char::len_utf8),
                '$' if text[i + 1..].starts_with(|c: char| {
                    c.is_ascii_alphanumeric() || "_{(?!#@*$-".contains(c)
                }) =>
                {
                    self.push(segment, i, Style::String);
                    i = self.dollar(i, close);
                    segment = i;
                }
                '`' if close != Close::Backtick => {
                    self.push(segment, i, Style::String);
                    self.push(i, i + 1, Style::Operator);
                    i = self.list(i + 1, Close::Backtick, Expect::Command);
                    segment = i;
                }
                _ => i += ch.len_utf8(),
            }
        }
        self.push(segment, text.len(), Style::String);
        text.len()
    }

    /// `((...))` or `$((...))` at `i`, whose opening is `open_len` long.
    fn arithmetic(&mut self, i: usize, open_len: usize) -> usize {
        let text = self.text;
        self.push(i, i + open_len, Style::Operator);
        let mut depth = 0usize;
        let mut j = i + open_len;
        while let Some(ch) = text[j..].chars().next() {
            match ch {
                ')' if depth == 0 && text[j + 1..].starts_with(')') => {
                    self.push(j, j + 2, Style::Operator);
                    return j + 2;
                }
                '(' => {
                    depth += 1;
                    j += 1;
                }
                ')' => {
                    depth = depth.saturating_sub(1);
                    j += 1;
                }
                '$' => {
                    let end = j + variable_len(&text[j..]);
                    self.push(j, end, Style::Variable);
                    j = end;
                }
                // Names are variables in arithmetic.
                c if c.is_ascii_alphabetic() || c == '_' => {
                    let end = identifier_end(text, j);
                    self.push(j, end, Style::Variable);
                    j = end;
                }
                // Numbers such as 0x1f or 16#ff.
                c if c.is_ascii_digit() => {
                    j = text[j..]
                        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '#'))
                        .map_or(text.len(), |n| j + n);
                }
                _ => j += ch.len_utf8(),
            }
        }
        j
    }

    /// Skips the bodies of pending here-documents, which start at `i`.
    fn heredoc_bodies(&mut self, mut i: usize) -> usize {
        let text = self.text;
        for (delimiter, strip_tabs) in mem::take(&mut self.heredocs) {
            let body = i;
            loop {
                if i >= text.len() {
                    self.push(body, text.len(), Style::String);
                    return text.len();
                }
                let line_end = text[i..].find('\n').map_or(text.len(), |n| i + n);
                let line = &text[i..line_end];
                let line = if strip_tabs {
                    line.trim_start_matches('\t')
                } else {
                    line
                };
                i = (line_end + 1).min(text.len());
                if line == delimiter {
                    self.push(body, line_end, Style::String);
                    break;
                }
            }
        }
        i
    }

    fn push(&mut self, start: usize, end: usize, style: Style) {
        if end > start {
            self.spans.push(Span { start, end, style });
        }
    }

    /// Replaces the spans from `mark` with one span over the whole word.
    fn restyle(&mut self, mark: usize, start: usize, end: usize, style: Style) {
        self.spans.truncate(mark);
        self.push(start, end, style);
    }

    /// Styles the start of a word, keeping the spans from `mark` after `split`.
    fn prefix_span(&mut self, mark: usize, start: usize, split: usize, style: Style) {
        let rest: Vec<Span> = self
            .spans
            .drain(mark..)
            .filter(|span| span.start >= split)
            .collect();
        self.push(start, split, style);
        self.spans.extend(rest);
    }
}

/// The end of the bracketed group opening at `open_at`, or of the text.
fn matching(text: &str, open_at: usize, open: char, close: char) -> usize {
    let mut depth = 0usize;
    for (n, c) in text[open_at..].char_indices() {
        if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                return open_at + n + 1;
            }
        }
    }
    text.len()
}

/// The end of a `$'...'` string whose contents start at `i`.
fn ansi_c_string_end(text: &str, mut i: usize) -> usize {
    while let Some(ch) = text[i..].chars().next() {
        match ch {
            '\'' => return i + 1,
            '\\' => i += 1 + text[i + 1..].chars().next().map_or(0, char::len_utf8),
            _ => i += ch.len_utf8(),
        }
    }
    text.len()
}

fn identifier_end(text: &str, start: usize) -> usize {
    text[start..]
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .map_or(text.len(), |n| start + n)
}

/// Length of the `$NAME`, `${...}` or `$?` style reference at the start of `s`.
fn variable_len(s: &str) -> usize {
    let rest = &s[1..];
    match rest.chars().next() {
        Some('{') => 1 + rest.find('}').map_or(rest.len(), |n| n + 1),
        Some(c) if c.is_ascii_alphabetic() || c == '_' => identifier_end(s, 1),
        Some(c) if c.is_ascii_digit() || "?!#@*$-".contains(c) => 2,
        _ => 1,
    }
}

/// Length of the `NAME=` or `NAME+=` at the start of an assignment.
fn assignment_len(word: &str) -> Option<usize> {
    let name_len = identifier_end(word, 0);
    if name_len == 0 || word.as_bytes()[0].is_ascii_digit() {
        return None;
    }
    let rest = &word[name_len..];
    if rest.starts_with('=') {
        Some(name_len + 1)
    } else if rest.starts_with("+=") {
        Some(name_len + 2)
    } else {
        None
    }
}

/// Characters a JavaScript regex `.` does not match.
fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Drops backslash escapes and one pair of surrounding quotes.
pub fn unquote(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut chars = word.chars().peekable();
    while let Some(c) = chars.next() {
        match chars.peek() {
            Some(&next) if c == '\\' && !is_line_terminator(next) => {
                out.push(next);
                chars.next();
            }
            _ => out.push(c),
        }
    }
    let bytes = out.as_bytes();
    let quoted = bytes.len() >= 2
        && matches!(bytes[0], b'"' | b'\'')
        && bytes[0] == bytes[bytes.len() - 1]
        && !out[1..out.len() - 1].contains(is_line_terminator);
    if quoted {
        out[1..out.len() - 1].to_string()
    } else {
        out
    }
}

/// zsh `region_highlight` entries for the colored spans, one per line. zsh
/// counts characters, so the byte offsets are converted to char offsets.
pub fn zsh_highlights(text: &str, spans: &[Span]) -> String {
    let chars = |offset: usize| text.char_indices().take_while(|&(i, _)| i < offset).count();
    spans
        .iter()
        .filter_map(|span| {
            let color = span.style.color()?;
            Some(format!(
                "{} {} fg={color}",
                chars(span.start),
                chars(span.end)
            ))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use Style::*;

    fn lookup(name: &str) -> Option<bool> {
        Some(
            [
                "git", "ls", "grep", "sudo", "echo", "npm", "cat", "make", "export", "date", "wc",
                "env",
            ]
            .contains(&name),
        )
    }

    fn styles(text: &str, cursor: Option<usize>) -> Vec<(&str, Style)> {
        let spans = highlight(text, lookup, cursor);
        for pair in spans.windows(2) {
            assert!(
                pair[0].end <= pair[1].start,
                "overlapping spans in {text:?}"
            );
        }
        spans
            .into_iter()
            .map(|s| (&text[s.start..s.end], s.style))
            .collect()
    }

    #[test]
    fn marks_the_command_flags_strings_and_variables() {
        assert_eq!(
            styles("git commit -m \"fix it\" $HOME", None),
            [
                ("git", Command),
                ("-m", Flag),
                ("\"fix it\"", String),
                ("$HOME", Variable),
            ]
        );
    }

    #[test]
    fn finds_commands_after_pipes_and_prefix_commands() {
        assert_eq!(
            styles("sudo ls | grep x && nope", None),
            [
                ("sudo", Command),
                ("ls", Command),
                ("|", Operator),
                ("grep", Command),
                ("&&", Operator),
                ("nope", UnknownCommand),
            ]
        );
    }

    #[test]
    fn skips_the_options_of_prefix_commands() {
        assert_eq!(
            styles("sudo -u root -E ls", None),
            [
                ("sudo", Command),
                ("-u", Flag),
                ("-E", Flag),
                ("ls", Command),
            ]
        );
        assert_eq!(
            styles("env -i FOO=1 git", None),
            [
                ("env", Command),
                ("-i", Flag),
                ("FOO=", Variable),
                ("git", Command),
            ]
        );
    }

    #[test]
    fn does_not_flag_a_command_while_it_is_still_being_typed() {
        assert_eq!(styles("gi", Some(2)), [("gi", Command)]);
        assert_eq!(styles("gi x", Some(2)), [("gi", Command)]);
        assert_eq!(styles("gi x", Some(4)), [("gi", UnknownCommand)]);
    }

    #[test]
    fn treats_unknown_availability_as_known() {
        let spans = highlight("anything", |_| None, None);
        assert_eq!(spans.iter().map(|s| s.style).collect::<Vec<_>>(), [Command]);
    }

    #[test]
    fn handles_assignments_paths_comments_and_new_lines() {
        assert_eq!(
            styles("FOO=\"a b\" ./run.sh # go\necho hi;# done", None),
            [
                ("FOO=", Variable),
                ("\"a b\"", String),
                ("./run.sh", Command),
                ("# go", Comment),
                ("echo", Command),
                (";", Operator),
                ("# done", Comment),
            ]
        );
    }

    #[test]
    fn marks_keywords_and_the_commands_inside_them() {
        assert_eq!(
            styles("if git diff; then echo hi; else ls; fi", None),
            [
                ("if", Keyword),
                ("git", Command),
                (";", Operator),
                ("then", Keyword),
                ("echo", Command),
                (";", Operator),
                ("else", Keyword),
                ("ls", Command),
                (";", Operator),
                ("fi", Keyword),
            ]
        );
        assert_eq!(
            styles("for f in *.txt; do wc $f; done", None),
            [
                ("for", Keyword),
                ("f", Variable),
                ("in", Keyword),
                (";", Operator),
                ("do", Keyword),
                ("wc", Command),
                ("$f", Variable),
                (";", Operator),
                ("done", Keyword),
            ]
        );
        assert_eq!(
            styles("! grep -q x && { ls; }", None),
            [
                ("!", Keyword),
                ("grep", Command),
                ("-q", Flag),
                ("&&", Operator),
                ("{", Keyword),
                ("ls", Command),
                (";", Operator),
                ("}", Keyword),
            ]
        );
    }

    #[test]
    fn marks_tests_and_arithmetic() {
        assert_eq!(
            styles("[[ -f $x ]] && (( n += 2 ))", None),
            [
                ("[[", Keyword),
                ("-f", Flag),
                ("$x", Variable),
                ("]]", Keyword),
                ("&&", Operator),
                ("((", Operator),
                ("n", Variable),
                ("))", Operator),
            ]
        );
        assert_eq!(
            styles("echo $(( $a * 2 ))", None),
            [
                ("echo", Command),
                ("$((", Operator),
                ("$a", Variable),
                ("))", Operator),
            ]
        );
    }

    #[test]
    fn marks_case_statements() {
        assert_eq!(
            styles("case $1 in\n  a|b) ls;;\n  *) nope;;\nesac", None),
            [
                ("case", Keyword),
                ("$1", Variable),
                ("in", Keyword),
                ("|", Operator),
                (")", Operator),
                ("ls", Command),
                (";;", Operator),
                (")", Operator),
                ("nope", UnknownCommand),
                (";;", Operator),
                ("esac", Keyword),
            ]
        );
    }

    #[test]
    fn does_not_treat_redirection_targets_as_commands() {
        assert_eq!(
            styles("make 2>&1 >| out.log &> all < in", None),
            [
                ("make", Command),
                ("2>&1", Operator),
                (">|", Operator),
                ("&>", Operator),
                ("<", Operator),
            ]
        );
        assert_eq!(
            styles("ls >&- ; cat <(ls) >> \"$f\"", None),
            [
                ("ls", Command),
                (">&-", Operator),
                (";", Operator),
                ("cat", Command),
                ("<(", Operator),
                ("ls", Command),
                (")", Operator),
                (">>", Operator),
                ("\"", String),
                ("$f", Variable),
                ("\"", String),
            ]
        );
    }

    #[test]
    fn highlights_command_substitutions() {
        assert_eq!(
            styles("echo \"today: $(date +%F) $USER\" `nope`", None),
            [
                ("echo", Command),
                ("\"today: ", String),
                ("$(", Operator),
                ("date", Command),
                (")", Operator),
                (" ", String),
                ("$USER", Variable),
                ("\"", String),
                ("`", Operator),
                ("nope", UnknownCommand),
                ("`", Operator),
            ]
        );
        assert_eq!(
            styles("echo $(echo \")\" | wc -l) x", None),
            [
                ("echo", Command),
                ("$(", Operator),
                ("echo", Command),
                ("\")\"", String),
                ("|", Operator),
                ("wc", Command),
                ("-l", Flag),
                (")", Operator),
            ]
        );
    }

    #[test]
    fn does_not_flag_commands_that_come_from_expansions() {
        assert_eq!(styles("$EDITOR file", None), [("$EDITOR", Variable)]);
    }

    #[test]
    fn keeps_single_quotes_literal() {
        assert_eq!(
            styles("echo '$HOME' $'a\\'b' \"\\$x\"", None),
            [
                ("echo", Command),
                ("'$HOME'", String),
                ("$'a\\'b'", String),
                ("\"\\$x\"", String),
            ]
        );
    }

    #[test]
    fn marks_long_flag_values_and_declarations() {
        assert_eq!(
            styles("ls --color=$C -la", None),
            [
                ("ls", Command),
                ("--color=", Flag),
                ("$C", Variable),
                ("-la", Flag),
            ]
        );
        assert_eq!(
            styles("export PATH=\"$HOME/bin:$PATH\" EDITOR", None),
            [
                ("export", Command),
                ("PATH=", Variable),
                ("\"", String),
                ("$HOME", Variable),
                ("/bin:", String),
                ("$PATH", Variable),
                ("\"", String),
            ]
        );
        assert_eq!(
            styles("list=(a $b) PATH+=:x ls", None),
            [
                ("list=", Variable),
                ("(", Operator),
                ("$b", Variable),
                (")", Operator),
                ("PATH+=", Variable),
                ("ls", Command),
            ]
        );
    }

    #[test]
    fn marks_function_definitions() {
        assert_eq!(
            styles("greet() { echo hi }", None),
            [
                ("greet", Command),
                ("()", Operator),
                ("{", Keyword),
                ("echo", Command),
                ("}", Keyword),
            ]
        );
        assert_eq!(
            styles("function greet {", None),
            [("function", Keyword), ("greet", Command), ("{", Keyword)]
        );
    }

    #[test]
    fn styles_here_documents_as_strings() {
        assert_eq!(
            styles("cat <<-'EOF' | wc\n\tnot a command\n\tEOF\nls", None),
            [
                ("cat", Command),
                ("<<-", Operator),
                ("'EOF'", String),
                ("|", Operator),
                ("wc", Command),
                ("\tnot a command\n\tEOF", String),
                ("ls", Command),
            ]
        );
        assert_eq!(
            styles("cat <<EOF\nhello", None),
            [
                ("cat", Command),
                ("<<", Operator),
                ("EOF", String),
                ("hello", String),
            ]
        );
    }

    #[test]
    fn continues_the_command_after_a_line_continuation() {
        assert_eq!(
            styles("git \\\n  -C x", None),
            [("git", Command), ("-C", Flag)]
        );
    }

    #[test]
    fn keeps_glob_qualifiers_in_the_word() {
        assert_eq!(styles("ls *(.) | wc", None).len(), 3);
    }

    #[test]
    fn converts_spans_to_zsh_highlights_in_characters_not_bytes() {
        let text = "echo 😀 | grep x";
        let spans = [
            Span {
                start: 0,
                end: 4,
                style: Command,
            },
            Span {
                start: 10,
                end: 11,
                style: Operator,
            },
            Span {
                start: 12,
                end: 16,
                style: Command,
            },
        ];
        assert_eq!(
            zsh_highlights(text, &spans),
            "0 4 fg=4\n7 8 fg=8\n9 13 fg=4"
        );
    }

    #[test]
    fn highlights_multibyte_text_with_char_offsets_for_zsh() {
        let text = "echo ä 😀 | grep x";
        let spans = highlight(text, lookup, None);
        assert_eq!(
            styles(text, None),
            [("echo", Command), ("|", Operator), ("grep", Command)]
        );
        assert_eq!(
            zsh_highlights(text, &spans),
            "0 4 fg=4\n9 10 fg=8\n11 15 fg=4"
        );
    }

    #[test]
    fn steps_over_escaped_and_quoted_multibyte_chars() {
        assert_eq!(
            styles("echo \\ä \"ö $ü\" $Ü ${ä}", None),
            [
                ("echo", Command),
                ("\"ö $ü\"", String),
                ("$", Variable),
                ("${ä}", Variable),
            ]
        );
    }

    #[test]
    fn survives_unfinished_and_odd_input() {
        for text in [
            "echo $(",
            "echo \"$(ls",
            "((",
            "$((1",
            "`",
            "cat <<",
            "a=(",
            "<",
            "2>",
            "&>",
            "case x in",
            "for",
            "[[ x",
            "${",
            "$'",
            "echo \\",
            "ls *(",
            "}",
            ")",
            ";;",
            "ä|ö",
        ] {
            for cursor in [None, Some(text.len())] {
                let spans = highlight(text, lookup, cursor);
                for span in &spans {
                    assert!(span.start < span.end && span.end <= text.len(), "{text:?}");
                    assert!(text.is_char_boundary(span.start) && text.is_char_boundary(span.end));
                }
                for pair in spans.windows(2) {
                    assert!(
                        pair[0].end <= pair[1].start,
                        "overlapping spans in {text:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn never_panics_or_overlaps_on_random_input() {
        const PIECES: &[&str] = &[
            " ", "\n", "\t", "a", "ä", "😀", "1", "2", "-", "=", "$", "{", "}", "(", ")", "[[",
            "]]", "'", "\"", "`", "\\", "|", "&", ";", "<", ">", "#", "*", "if", "do", "in",
            "case", "for", "esac", "EOF", "<<",
        ];
        let mut seed = 0x2545_f491_u64;
        for _ in 0..20_000 {
            let mut text = std::string::String::new();
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            for _ in 0..(seed >> 60) + 1 {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                text += PIECES[(seed >> 33) as usize % PIECES.len()];
            }
            let spans = highlight(&text, lookup, Some(text.len()));
            for span in &spans {
                assert!(span.start < span.end && span.end <= text.len(), "{text:?}");
                assert!(text.is_char_boundary(span.start) && text.is_char_boundary(span.end));
            }
            for pair in spans.windows(2) {
                assert!(
                    pair[0].end <= pair[1].start,
                    "overlapping spans in {text:?}"
                );
            }
        }
    }

    #[test]
    fn unquotes_words() {
        assert_eq!(unquote("'ä b'"), "ä b");
        assert_eq!(unquote("a\\ä\\ b"), "aä b");
        assert_eq!(unquote("\"git\""), "git");
        assert_eq!(unquote("'a\nb'"), "'a\nb'");
    }
}
