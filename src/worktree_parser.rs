//! Parses the output of `git worktree list --porcelain`.

use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorktreeEntry {
    pub path: PathBuf,
    pub head_commit: Option<String>,
    pub branch_name: Option<String>,
    /// The first entry reported by git is always the main worktree.
    pub is_main: bool,
    pub is_bare: bool,
    pub is_detached: bool,
    pub is_locked: bool,
    pub lock_reason: Option<String>,
    pub is_prunable: bool,
    pub prunable_reason: Option<String>,
    /// `None` means "unknown" (status could not be read); treated as unsafe to delete.
    pub has_uncommitted_changes: Option<bool>,
    /// Full changed-file list; only filled for the worktree currently shown in the UI.
    pub changed_files: Option<Vec<ChangedFile>>,
}

impl WorktreeEntry {
    pub fn display_name(&self) -> String {
        if let Some(branch_name) = &self.branch_name {
            return branch_name.clone();
        }
        if self.is_bare {
            return "(bare)".to_string();
        }
        match &self.head_commit {
            Some(commit) => {
                let short: String = commit.chars().take(7).collect();
                format!("(detached {short})")
            }
            None => "(no branch)".to_string(),
        }
    }
}

pub fn parse_worktree_list(porcelain_output: &str) -> Vec<WorktreeEntry> {
    let mut entries: Vec<WorktreeEntry> = Vec::new();
    let mut current: Option<WorktreeEntry> = None;

    for line in porcelain_output.lines() {
        if line.is_empty() {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            continue;
        }

        let (key, value) = match line.split_once(' ') {
            Some((key, value)) => (key, Some(value)),
            None => (line, None),
        };

        if key == "worktree" {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            current = Some(WorktreeEntry {
                path: PathBuf::from(value.unwrap_or_default()),
                ..WorktreeEntry::default()
            });
            continue;
        }

        let Some(entry) = current.as_mut() else {
            continue; // Line before any "worktree": ignore.
        };

        match key {
            "HEAD" => entry.head_commit = value.map(str::to_string),
            "branch" => {
                entry.branch_name = value.map(|reference| {
                    reference
                        .strip_prefix("refs/heads/")
                        .unwrap_or(reference)
                        .to_string()
                });
            }
            "detached" => entry.is_detached = true,
            "bare" => entry.is_bare = true,
            "locked" => {
                entry.is_locked = true;
                entry.lock_reason = value.filter(|reason| !reason.is_empty()).map(str::to_string);
            }
            "prunable" => {
                entry.is_prunable = true;
                entry.prunable_reason =
                    value.filter(|reason| !reason.is_empty()).map(str::to_string);
            }
            _ => {}
        }
    }

    if let Some(entry) = current.take() {
        entries.push(entry);
    }
    if let Some(first_entry) = entries.first_mut() {
        first_entry.is_main = true;
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_main_and_linked_worktrees() {
        let output = "worktree /home/user/project\nHEAD 1111111111111111111111111111111111111111\nbranch refs/heads/main\n\nworktree /home/user/project-worktrees/feature-login\nHEAD 2222222222222222222222222222222222222222\nbranch refs/heads/feature/login\n\n";
        let entries = parse_worktree_list(output);
        assert_eq!(entries.len(), 2);
        assert!(entries[0].is_main);
        assert_eq!(entries[0].branch_name.as_deref(), Some("main"));
        assert_eq!(entries[0].path, PathBuf::from("/home/user/project"));
        assert!(!entries[1].is_main);
        assert_eq!(entries[1].branch_name.as_deref(), Some("feature/login"));
        assert!(!entries[1].is_detached);
    }

    #[test]
    fn parses_detached_head() {
        let output = "worktree /a\nHEAD abcdef1234567890\nbranch refs/heads/main\n\nworktree /b\nHEAD abcdef1234567890\ndetached\n";
        let entries = parse_worktree_list(output);
        assert_eq!(entries.len(), 2);
        assert!(entries[1].is_detached);
        assert_eq!(entries[1].branch_name, None);
        assert_eq!(entries[1].display_name(), "(detached abcdef1)");
    }

    #[test]
    fn parses_locked_with_and_without_reason() {
        let output = "worktree /a\nHEAD 1\nbranch refs/heads/main\n\nworktree /b\nHEAD 2\nbranch refs/heads/x\nlocked\n\nworktree /c\nHEAD 3\nbranch refs/heads/y\nlocked on a usb drive\n";
        let entries = parse_worktree_list(output);
        assert!(!entries[0].is_locked);
        assert!(entries[1].is_locked);
        assert_eq!(entries[1].lock_reason, None);
        assert!(entries[2].is_locked);
        assert_eq!(entries[2].lock_reason.as_deref(), Some("on a usb drive"));
    }

    #[test]
    fn parses_bare_and_prunable() {
        let output = "worktree /repo.git\nbare\n\nworktree /gone\nHEAD 9\nbranch refs/heads/old\nprunable gitdir file points to non-existent location\n";
        let entries = parse_worktree_list(output);
        assert!(entries[0].is_bare);
        assert!(entries[0].is_main);
        assert_eq!(entries[0].display_name(), "(bare)");
        assert!(entries[1].is_prunable);
        assert_eq!(
            entries[1].prunable_reason.as_deref(),
            Some("gitdir file points to non-existent location")
        );
    }

    #[test]
    fn handles_crlf_empty_and_missing_trailing_blank_line() {
        assert!(parse_worktree_list("").is_empty());
        let entries =
            parse_worktree_list("worktree C:/repo\r\nHEAD 1\r\nbranch refs/heads/main\r\n");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].branch_name.as_deref(), Some("main"));
        assert_eq!(entries[0].path, PathBuf::from("C:/repo"));
    }

    #[test]
    fn keeps_paths_with_spaces_and_ignores_unknown_keys() {
        let output =
            "worktree /home/user/my project\nHEAD 1\nfuture-key value\nbranch refs/heads/main\n";
        let entries = parse_worktree_list(output);
        assert_eq!(entries[0].path, PathBuf::from("/home/user/my project"));
        assert_eq!(entries[0].branch_name.as_deref(), Some("main"));
    }
}

/// One line of `git status --porcelain=v1 -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: String,
    pub index_status: char,
    pub worktree_status: char,
}

impl ChangedFile {
    pub fn is_untracked(&self) -> bool {
        self.index_status == '?'
    }

    /// One letter for the list: U untracked, M modified, A added, D deleted, R renamed.
    pub fn status_letter(&self) -> char {
        if self.is_untracked() {
            'U'
        } else if self.worktree_status != ' ' {
            self.worktree_status
        } else {
            self.index_status
        }
    }
}

pub fn parse_status_porcelain_z(output: &str) -> Vec<ChangedFile> {
    let mut files = Vec::new();
    let mut tokens = output.split('\0');
    while let Some(token) = tokens.next() {
        let characters: Vec<char> = token.chars().take(3).collect();
        if characters.len() < 3 || characters[2] != ' ' {
            continue;
        }
        let (index_status, worktree_status) = (characters[0], characters[1]);
        // Renames and copies are followed by an extra token holding the original path.
        if matches!(index_status, 'R' | 'C') || matches!(worktree_status, 'R' | 'C') {
            tokens.next();
        }
        files.push(ChangedFile {
            path: token.chars().skip(3).collect(),
            index_status,
            worktree_status,
        });
    }
    files
}

#[cfg(test)]
mod status_tests {
    use super::*;

    #[test]
    fn parses_status_with_rename_and_untracked() {
        let output = " M src/a.rs\0?? new file.txt\0R  new.rs\0old.rs\0A  b.rs\0 D gone.rs\0";
        let files = parse_status_porcelain_z(output);
        assert_eq!(files.len(), 5);
        assert_eq!(files[0].path, "src/a.rs");
        assert_eq!(files[0].status_letter(), 'M');
        assert!(files[1].is_untracked());
        assert_eq!(files[1].path, "new file.txt");
        assert_eq!(files[2].path, "new.rs");
        assert_eq!(files[2].status_letter(), 'R');
        assert_eq!(files[3].status_letter(), 'A');
        assert_eq!(files[4].status_letter(), 'D');
        assert!(parse_status_porcelain_z("").is_empty());
    }
}
