//! Opens a worktree folder in the file manager or the configured editor.
//! Programs are started directly (no shell); the path is always its own argument.

use crate::git_runner::prepare_background_command;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn open_in_file_manager(folder_path: &Path) -> Result<(), String> {
    ensure_folder_exists(folder_path)?;
    let program = if cfg!(target_os = "windows") {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut command = Command::new(program);
    command.arg(folder_path);
    spawn_detached(command, program)
}

pub fn open_in_editor(editor_command_line: &str, folder_path: &Path) -> Result<(), String> {
    ensure_folder_exists(folder_path)?;
    let mut parts = split_command_line(editor_command_line);
    if parts.is_empty() {
        return Err("editor command is empty; set it in the toolbar".to_string());
    }
    let program = parts.remove(0);
    let mut command = Command::new(resolve_program(&program));
    command.args(parts).arg(folder_path);
    prepare_background_command(&mut command);
    spawn_detached(command, &program)
}

fn ensure_folder_exists(folder_path: &Path) -> Result<(), String> {
    if folder_path.is_dir() {
        Ok(())
    } else {
        Err(format!("folder {} does not exist", folder_path.display()))
    }
}

fn spawn_detached(mut command: Command, display_name: &str) -> Result<(), String> {
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to start '{display_name}': {error}"))?;
    // Reap the child in the background so no zombie process is left behind.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Splits on whitespace; double quotes group words (so a program path may contain spaces).
pub fn split_command_line(command_line: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut inside_quotes = false;
    let mut has_content = false;
    for character in command_line.chars() {
        match character {
            '"' => {
                inside_quotes = !inside_quotes;
                has_content = true;
            }
            character if character.is_whitespace() && !inside_quotes => {
                if has_content {
                    parts.push(std::mem::take(&mut current));
                    has_content = false;
                }
            }
            character => {
                current.push(character);
                has_content = true;
            }
        }
    }
    if has_content {
        parts.push(current);
    }
    parts
}

/// Rust only auto-appends `.exe` on Windows, so `code` (code.cmd) must be resolved via PATHEXT.
#[cfg(windows)]
fn resolve_program(program: &str) -> PathBuf {
    let program_path = Path::new(program);
    if program_path.extension().is_some() {
        return program_path.to_path_buf();
    }
    let extensions = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    let has_directory = program_path
        .parent()
        .is_some_and(|parent| !parent.as_os_str().is_empty());
    let directories: Vec<PathBuf> = if has_directory {
        vec![PathBuf::new()]
    } else {
        std::env::var_os("PATH")
            .map(|paths| std::env::split_paths(&paths).collect())
            .unwrap_or_default()
    };
    for directory in directories {
        for extension in extensions.split(';').filter(|extension| !extension.is_empty()) {
            let candidate = directory.join(format!("{program}{extension}"));
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    program_path.to_path_buf()
}

#[cfg(not(windows))]
fn resolve_program(program: &str) -> PathBuf {
    PathBuf::from(program)
}

#[cfg(test)]
mod tests {
    use super::split_command_line;

    #[test]
    fn splits_plain_and_quoted_words() {
        assert_eq!(split_command_line("code"), vec!["code"]);
        assert_eq!(split_command_line("code -n"), vec!["code", "-n"]);
        assert_eq!(
            split_command_line("\"C:\\Program Files\\Editor\\ed.exe\" --new"),
            vec!["C:\\Program Files\\Editor\\ed.exe", "--new"]
        );
        assert!(split_command_line("   ").is_empty());
    }
}
