//! Asking before closing terminals that still run a command, as Terminal.app
//! does, so ⌘W or ⌘Q can't end an ssh session or a long build by accident.

use gpui::{App, PromptButton, PromptLevel, Window};

/// What is about to close.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closing {
    /// One terminal of a split.
    Terminal,
    /// A tab, with every terminal in it.
    Tab,
    /// The app, with every tab.
    App,
}

/// The question to ask: its message, detail and the button that goes ahead.
#[derive(Debug, PartialEq, Eq)]
pub struct Question {
    pub message: String,
    pub detail: String,
    pub confirm: &'static str,
}

/// The longest command shown in the question.
const SHOWN_COMMAND: usize = 40;

/// What to ask before closing, or `None` when nothing is running.
pub fn question(closing: Closing, running: &[String]) -> Option<Question> {
    let first = running.first()?;
    let message = match closing {
        Closing::Terminal => "Close this terminal?",
        Closing::Tab => "Close this tab?",
        Closing::App => "Quit Hush?",
    }
    .to_owned();
    let detail = match running {
        [_] => format!("“{}” is still running and will be stopped.", shorten(first)),
        _ => format!(
            "{} commands are still running and will be stopped.",
            running.len()
        ),
    };
    let confirm = match closing {
        Closing::App => "Quit",
        Closing::Terminal | Closing::Tab => "Close",
    };
    Some(Question {
        message,
        detail,
        confirm,
    })
}

fn shorten(command: &str) -> String {
    if command.chars().count() <= SHOWN_COMMAND {
        return command.to_owned();
    }
    let cut: String = command.chars().take(SHOWN_COMMAND - 1).collect();
    format!("{}…", cut.trim_end())
}

/// Runs `close` once the user agrees, or when nothing is running. Either way it
/// runs after the current update, so it may update the entity that called this.
pub fn confirm(
    closing: Closing,
    running: &[String],
    window: &mut Window,
    cx: &mut App,
    close: impl FnOnce(&mut Window, &mut App) + 'static,
) {
    let Some(question) = question(closing, running) else {
        window.defer(cx, close);
        return;
    };
    let buttons = [
        PromptButton::Ok(question.confirm.into()),
        PromptButton::Cancel("Cancel".into()),
    ];
    let answer = window.prompt(
        PromptLevel::Warning,
        &question.message,
        Some(&question.detail),
        &buttons,
        cx,
    );
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        if answer.await == Ok(0) {
            let _ = handle.update(cx, |_, window, cx| close(window, cx));
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_only_while_something_runs() {
        assert_eq!(question(Closing::Tab, &[]), None);
    }

    #[test]
    fn names_a_single_command() {
        let q = question(Closing::Terminal, &["ssh devbox".into()]).unwrap();
        assert_eq!(q.message, "Close this terminal?");
        assert_eq!(
            q.detail,
            "“ssh devbox” is still running and will be stopped."
        );
        assert_eq!(q.confirm, "Close");
    }

    #[test]
    fn counts_several_commands_when_quitting() {
        let q = question(Closing::App, &["vim".into(), "npm run dev".into()]).unwrap();
        assert_eq!(q.message, "Quit Hush?");
        assert_eq!(
            q.detail,
            "2 commands are still running and will be stopped."
        );
        assert_eq!(q.confirm, "Quit");
    }

    #[test]
    fn shortens_long_commands() {
        let long = "x".repeat(60);
        let q = question(Closing::Tab, &[long]).unwrap();
        assert!(q.detail.contains(&format!("{}…", "x".repeat(39))));
    }
}
