use std::collections::{BTreeSet, HashSet};

use crate::sources::CompletionSources;
use crate::specs::SHELL_BUILTINS;

/// What a command name runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandKind {
    Alias,
    Function,
    Builtin,
    /// An executable on `PATH`.
    Program,
    Missing,
}

/// The command names the shell knows: executables on `PATH`, builtins, functions and aliases.
#[derive(Debug, Clone, Default)]
pub struct CommandCatalog {
    path_var: String,
    executables: Option<HashSet<String>>,
    aliases: HashSet<String>,
    functions: HashSet<String>,
    known: Option<BTreeSet<String>>,
}

impl CommandCatalog {
    /// Reads `PATH` again when it changed. Lists folders, so keep it off the UI thread.
    pub fn set_path(&mut self, path_var: &str, sources: &dyn CompletionSources) {
        if path_var == self.path_var {
            return;
        }
        self.path_var = path_var.to_owned();
        self.set_executables(sources.executables(path_var));
    }

    /// For callers that list executables elsewhere, for example on a background thread.
    pub fn set_executables(&mut self, names: Vec<String>) {
        self.executables = Some(names.into_iter().collect());
        self.rebuild();
    }

    /// Aliases the shell reported.
    pub fn set_aliases(&mut self, names: Vec<String>) {
        self.aliases = names.into_iter().collect();
        self.rebuild();
    }

    /// Functions the shell reported.
    pub fn set_functions(&mut self, names: Vec<String>) {
        self.functions = names.into_iter().collect();
        self.rebuild();
    }

    /// Whether `name` is a command; `None` until the executables are known.
    pub fn is_known(&self, name: &str) -> Option<bool> {
        self.known.as_ref().map(|known| known.contains(name))
    }

    /// What `name` runs, looked up in zsh's order; `None` until the executables
    /// are known and `name` isn't an alias or function.
    pub fn kind(&self, name: &str) -> Option<CommandKind> {
        if self.aliases.contains(name) {
            return Some(CommandKind::Alias);
        }
        if self.functions.contains(name) {
            return Some(CommandKind::Function);
        }
        if SHELL_BUILTINS.contains(&name) {
            return Some(CommandKind::Builtin);
        }
        let executables = self.executables.as_ref()?;
        Some(if executables.contains(name) {
            CommandKind::Program
        } else {
            CommandKind::Missing
        })
    }

    /// Sorted names, or just the builtins until the executables are known.
    pub fn names(&self) -> Vec<String> {
        match &self.known {
            Some(known) => known.iter().cloned().collect(),
            None => SHELL_BUILTINS.iter().map(|&name| name.to_owned()).collect(),
        }
    }

    fn rebuild(&mut self) {
        let Some(executables) = &self.executables else {
            return;
        };
        let builtins = SHELL_BUILTINS.iter().map(|&name| name.to_owned());
        self.known = Some(
            executables
                .iter()
                .cloned()
                .chain(builtins)
                .chain(self.aliases.iter().cloned())
                .chain(self.functions.iter().cloned())
                .collect(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeSources;

    #[test]
    fn knows_builtins_executables_and_shell_names() {
        let mut catalog = CommandCatalog::default();
        assert_eq!(catalog.is_known("ls"), None);
        assert!(catalog.names().contains(&"cd".to_owned()));

        let sources = FakeSources {
            executables: vec!["zz-tool".into(), "ls".into()],
            ..Default::default()
        };
        catalog.set_aliases(vec!["gst".into()]);
        catalog.set_functions(vec!["mkcd".into()]);
        catalog.set_path("/bin", &sources);
        assert_eq!(catalog.is_known("ls"), Some(true));
        assert_eq!(catalog.is_known("gst"), Some(true));
        assert_eq!(catalog.is_known("mkcd"), Some(true));
        assert_eq!(catalog.is_known("nope"), Some(false));
        let names = catalog.names();
        assert_eq!(names.first().map(String::as_str), Some("alias"));
        assert_eq!(names.last().map(String::as_str), Some("zz-tool"));
    }

    #[test]
    fn tells_what_a_name_runs_in_zsh_order() {
        let mut catalog = CommandCatalog::default();
        catalog.set_aliases(vec!["ls".into()]);
        catalog.set_functions(vec!["cd".into(), "mkcd".into()]);
        assert_eq!(catalog.kind("ls"), Some(CommandKind::Alias));
        assert_eq!(catalog.kind("git"), None);

        catalog.set_executables(vec!["ls".into(), "git".into()]);
        assert_eq!(catalog.kind("cd"), Some(CommandKind::Function));
        assert_eq!(catalog.kind("echo"), Some(CommandKind::Builtin));
        assert_eq!(catalog.kind("git"), Some(CommandKind::Program));
        assert_eq!(catalog.kind("nope"), Some(CommandKind::Missing));
    }
}
