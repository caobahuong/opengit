//! Persistent settings stored in the operating system's config directory.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub repositories: Vec<PathBuf>,
    pub editor_command: String,
    /// `true` = side-by-side diff, `false` = unified diff.
    pub diff_split: bool,
    #[serde(skip)]
    saving_disabled: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            repositories: Vec::new(),
            editor_command: "code".to_string(),
            diff_split: false,
            saving_disabled: false,
        }
    }
}

fn config_file_path() -> Option<PathBuf> {
    dirs::config_dir().map(|directory| directory.join("OpenGit").join("config.json"))
}

impl AppConfig {
    /// Returns the loaded config and an optional warning for the message area.
    /// A corrupt file is never overwritten: it is renamed to `config.json.corrupt`
    /// (and if that fails, saving is disabled for this session).
    pub fn load() -> (Self, Option<String>) {
        let Some(path) = config_file_path() else {
            let config = Self {
                saving_disabled: true,
                ..Self::default()
            };
            return (
                config,
                Some("[config] no config directory found, settings will not be saved".into()),
            );
        };
        let content = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return (Self::default(), None);
            }
            Err(error) => {
                let config = Self {
                    saving_disabled: true,
                    ..Self::default()
                };
                return (
                    config,
                    Some(format!("[config] cannot read {}: {error}", path.display())),
                );
            }
        };
        match serde_json::from_str::<AppConfig>(&content) {
            Ok(config) => (config, None),
            Err(parse_error) => {
                let backup_path = path.with_extension("json.corrupt");
                let mut config = Self::default();
                let warning = match fs::rename(&path, &backup_path) {
                    Ok(()) => format!(
                        "[config] invalid config ({parse_error}); moved to {}",
                        backup_path.display()
                    ),
                    Err(rename_error) => {
                        config.saving_disabled = true;
                        format!(
                            "[config] invalid config ({parse_error}) and backup failed ({rename_error}); settings will not be saved"
                        )
                    }
                };
                (config, Some(warning))
            }
        }
    }

    /// Writes to a temporary file and renames it, so a crash never leaves half a file.
    pub fn save(&self) -> Result<(), String> {
        if self.saving_disabled {
            return Err("[config] saving is disabled to protect the existing config file".into());
        }
        let path = config_file_path().ok_or("[config] no config directory found")?;
        let parent = path.parent().ok_or("[config] invalid config path")?;
        fs::create_dir_all(parent)
            .map_err(|error| format!("[config] cannot create directory: {error}"))?;
        let content = serde_json::to_string_pretty(self)
            .map_err(|error| format!("[config] cannot serialize: {error}"))?;
        let temporary_path = path.with_extension("json.tmp");
        fs::write(&temporary_path, content).map_err(|error| {
            format!("[config] cannot write {}: {error}", temporary_path.display())
        })?;
        fs::rename(&temporary_path, &path)
            .map_err(|error| format!("[config] cannot replace {}: {error}", path.display()))
    }
}
