mod actions;
mod block_bar;
mod blocks;
mod closing;
mod colors;
mod element;
mod icons;
mod input;
mod keys;
mod links;
mod mouse;
mod native_tooltip;
mod panes;
mod popup;
mod prompt;
mod search;
mod search_bar;
mod settings;
mod settings_panel;
mod sidebar;
mod tabs;
mod terminal;
mod tree;
mod ui;
mod view;
mod workspace;

use std::borrow::Cow;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{App, Application};
use hush_core::pty::PtyManager;
use hush_core::shell::ShellIntegration;

use crate::settings::{CurrentSettings, SettingsFile};
use crate::workspace::Shared;

/// The bundle identifier, also the name of the settings and sessions folder.
const APP_ID: &str = "dev.hush.terminal";

const FONTS: [&[u8]; 2] = [
    include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf"),
];

fn main() {
    // `hush-gpui --run "command"` runs a command at the first prompt (for benchmarks).
    let args: Vec<String> = std::env::args().collect();
    let run = args
        .iter()
        .position(|arg| arg == "--run")
        .and_then(|i| args.get(i + 1).cloned());

    let data_dir = dirs::data_dir()
        .expect("no application support folder")
        .join(APP_ID);
    let integration = ShellIntegration::install(&data_dir.join("shell-integration"))
        .expect("failed to install the shell integration");
    let pty = Arc::new(PtyManager::new(integration, data_dir.join("sessions")));
    let settings_file = SettingsFile::new(data_dir.join("settings.json"));

    Application::new()
        .with_assets(icons::Assets)
        .run(move |cx: &mut App| {
            cx.text_system()
                .add_fonts(FONTS.iter().map(|font| Cow::Borrowed(*font)).collect())
                .expect("bundled fonts load");
            actions::bind_keys(cx);
            cx.set_menus(actions::menus());
            cx.on_action(|_: &actions::Quit, cx| workspace::quit(cx));
            cx.on_action(|_: &actions::Hide, cx| cx.hide());
            cx.on_action(|_: &actions::HideOthers, cx| cx.hide_other_apps());
            cx.on_action(|_: &actions::ShowAll, cx| cx.unhide_other_apps());
            let quitting = pty.clone();
            cx.on_app_quit(move |_| {
                quitting.kill_all();
                async {}
            })
            .detach();

            cx.set_global(CurrentSettings(settings_file.load()));
            let shared = Shared {
                pty,
                settings_file: Rc::new(settings_file),
                history: Rc::default(),
            };
            let home = dirs::home_dir()
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_else(|| "/".to_owned());
            // The tab bar's new tab button opens a tab after the one it was clicked in.
            let async_cx = cx.to_async();
            tabs::use_native_tabs(move |clicked| {
                // Later, outside whatever AppKit is in the middle of.
                let cx = async_cx.clone();
                async_cx
                    .foreground_executor()
                    .spawn(async move {
                        let _ = cx.update(|cx| {
                            for handle in cx.windows() {
                                let _ = handle.update(cx, |_, window, cx| {
                                    if tabs::NativeWindow::of(window).as_ref() == Some(&clicked) {
                                        window.dispatch_action(Box::new(actions::NewTab), cx);
                                    }
                                });
                            }
                        });
                    })
                    .detach();
            });
            workspace::open_window(shared, home, run, workspace::Place::Centered, cx);
            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            cx.activate(true);
        });
}
