//! Commands a project defines for its checkouts: where they come from, how
//! their layers combine, and the fingerprint a user's trust is tied to.

use kiln_core::project_commands::{CommandConfig, ProjectCommand};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::Path;

/// Commands a checkout carries for everyone who works in it.
pub const CONFIG_FILE: &str = ".kiln/commands.json";
pub const CONFIG_LIMIT: u64 = 128 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Checkout,
    App,
    Project,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Self::Checkout => CONFIG_FILE,
            Self::App => "App defaults",
            Self::Project => "Local project settings",
        }
    }
}

#[derive(Clone)]
pub struct Action {
    pub command: ProjectCommand,
    pub source: Source,
    /// Changes with the definition and where it came from; trust is given to one value.
    pub approval: String,
}

impl Action {
    pub fn new(command: ProjectCommand, source: Source) -> Self {
        let mut digest = Sha256::new();
        digest.update(source.label().as_bytes());
        digest.update([0]);
        digest.update(serde_json::to_vec(&command).expect("serializable command"));
        Self {
            command,
            source,
            approval: format!("{:x}", digest.finalize()),
        }
    }
}

/// The commands `dir` defines in [`CONFIG_FILE`]; none when there is no file.
pub fn read_config(dir: &Path) -> Result<CommandConfig, String> {
    let path = dir.join(CONFIG_FILE);
    let load = || -> io::Result<Vec<u8>> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NONBLOCK);
        }
        let file = options.open(&path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Expected a regular file",
            ));
        }
        let mut bytes = Vec::new();
        file.take(CONFIG_LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > CONFIG_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "File exceeds 128 KiB",
            ));
        }
        Ok(bytes)
    };
    let bytes = match load() {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(CommandConfig::default())
        }
        Err(error) => return Err(format!("{CONFIG_FILE}: {error}")),
    };
    let json = std::str::from_utf8(&bytes).map_err(|error| format!("{CONFIG_FILE}: {error}"))?;
    CommandConfig::parse(json).map_err(|error| format!("{CONFIG_FILE}: {error}"))
}

/// The commands of a checkout, its app defaults and the project's local
/// settings, highest layer last. A name, the setup role, and a shortcut slot
/// belong to the highest-priority definition.
pub fn resolve(
    shared: CommandConfig,
    defaults: &CommandConfig,
    local: Option<&CommandConfig>,
) -> Result<Vec<Action>, String> {
    let mut actions = BTreeMap::<String, Action>::new();
    for (config, source) in [
        (Some(&shared), Source::Checkout),
        (Some(defaults), Source::App),
        (local, Source::Project),
    ] {
        let Some(config) = config else { continue };
        config.validate()?;
        for command in &config.commands {
            if command.setup.is_some() {
                actions.retain(|_, action| action.command.setup.is_none());
            }
            if let Some(slot) = command.shortcut {
                // A higher layer owns this shortcut. The lower command stays available.
                for action in actions
                    .values_mut()
                    .filter(|action| action.command.shortcut == Some(slot))
                {
                    action.command.shortcut = None;
                }
            }
            actions.insert(command.name.clone(), Action::new(command.clone(), source));
        }
    }
    Ok(actions.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_core::project_commands::Setup;

    fn config(json: &str) -> CommandConfig {
        CommandConfig::parse(json).unwrap()
    }

    #[test]
    fn resolves_project_overrides_and_keeps_other_commands() {
        let shared = config(
            r#"{"commands":[
            {"name":"Install","command":"shared-install","setup":"wait"},
            {"name":"Dev","command":"shared-dev","shortcut":1},
            {"name":"Test","command":"shared-test"}
        ]}"#,
        );
        let defaults = config(
            r#"{"commands":[
            {"name":"Test","command":"default-test"}
        ]}"#,
        );
        let local = config(
            r#"{"commands":[
            {"name":"Setup","command":"local-setup","setup":"background"},
            {"name":"Debug","command":"local-debug","shortcut":1}
        ]}"#,
        );
        let actions = resolve(shared, &defaults, Some(&local)).unwrap();
        let actual: Vec<_> = actions
            .iter()
            .map(|action| {
                (
                    action.command.name.as_str(),
                    action.command.command.as_str(),
                    action.command.shortcut,
                )
            })
            .collect();
        assert_eq!(
            actual,
            [
                ("Debug", "local-debug", Some(1)),
                ("Dev", "shared-dev", None),
                ("Setup", "local-setup", None),
                ("Test", "default-test", None),
            ]
        );
    }

    #[test]
    fn approval_changes_with_script_source_and_lifecycle() {
        let command = config(r#"{"commands":[{"name":"Dev","command":"npm run dev"}]}"#)
            .commands
            .remove(0);
        let base = Action::new(command.clone(), Source::Checkout);
        let mut edited = command.clone();
        edited.command.push_str(" -- --port 8080");
        assert_ne!(
            base.approval,
            Action::new(edited, Source::Checkout).approval
        );
        assert_ne!(
            base.approval,
            Action::new(command.clone(), Source::Project).approval
        );
        let mut automatic = command;
        automatic.setup = Some(Setup::Wait);
        assert_ne!(
            base.approval,
            Action::new(automatic, Source::Checkout).approval
        );
    }
}
