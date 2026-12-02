//! Runs the system `git` binary. Every argument is passed separately to
//! `Command` (never through a shell). Intended to be called from background threads.

use crate::worktree_parser::{ChangedFile, WorktreeEntry, parse_status_porcelain_z, parse_worktree_list};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone)]
pub enum BranchChoice {
    ExistingBranch(String),
    NewBranch { name: String, base_branch: String },
}

#[derive(Debug, Clone)]
pub struct CreateWorktreeRequest {
    pub branch_choice: BranchChoice,
    pub destination: PathBuf,
}

/// Applies platform tweaks (hidden console on Windows) to a command.
pub fn prepare_background_command(command: &mut Command) {
    command.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = command;
    }
}

/// Runs `git -C <working_directory> <arguments...>`.
/// On failure returns git's stderr verbatim (or a description if stderr is empty).
pub fn run_git<I, S>(working_directory: &Path, arguments: I) -> Result<String, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(working_directory)
        .args(arguments)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0");
    prepare_background_command(&mut command);

    let output = command
        .output()
        .map_err(|error| format!("failed to start git: {error}"))?;
    let standard_output = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        Ok(standard_output)
    } else {
        let standard_error = String::from_utf8_lossy(&output.stderr).trim_end().to_string();
        if standard_error.is_empty() {
            Err(format!("git exited with {}", output.status))
        } else {
            Err(standard_error)
        }
    }
}

fn normalize_path(path: PathBuf) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(path.to_string_lossy().replace('/', "\\"))
    } else {
        path
    }
}

/// Returns the top-level directory of the work tree that contains `selected_directory`.
pub fn find_repository_root(selected_directory: &Path) -> Result<PathBuf, String> {
    let output = run_git(selected_directory, ["rev-parse", "--show-toplevel"])?;
    let root = output.trim();
    if root.is_empty() {
        return Err("git did not report a repository root".to_string());
    }
    Ok(normalize_path(PathBuf::from(root)))
}

/// `None` when the status cannot be read (callers must treat that as unsafe).
fn read_uncommitted_changes(worktree_path: &Path) -> Option<bool> {
    run_git(worktree_path, ["status", "--porcelain"])
        .ok()
        .map(|output| !output.trim().is_empty())
}

/// `git worktree list` only (no status reads).
pub fn list_worktrees_basic(repository_path: &Path) -> Result<Vec<WorktreeEntry>, String> {
    let output = run_git(repository_path, ["worktree", "list", "--porcelain"])?;
    let mut entries = parse_worktree_list(&output);
    for entry in &mut entries {
        entry.path = normalize_path(std::mem::take(&mut entry.path));
    }
    Ok(entries)
}

/// Lists worktrees and reads every status in parallel (one git process each).
/// Only `detailed_path` gets its full changed-file list; the others just a clean/dirty flag.
pub fn list_worktrees(
    repository_path: &Path,
    detailed_path: Option<&Path>,
) -> Result<Vec<WorktreeEntry>, String> {
    let mut entries = list_worktrees_basic(repository_path)?;
    std::thread::scope(|scope| {
        for entry in entries.iter_mut() {
            if entry.is_bare || entry.is_prunable || !entry.path.is_dir() {
                continue;
            }
            let detailed = detailed_path == Some(entry.path.as_path());
            scope.spawn(move || {
                let arguments: &[&str] = if detailed {
                    &["status", "--porcelain=v1", "-z", "--untracked-files=all"]
                } else {
                    &["status", "--porcelain=v1", "-z"]
                };
                if let Ok(output) = run_git(&entry.path, arguments) {
                    let files = parse_status_porcelain_z(&output);
                    entry.has_uncommitted_changes = Some(!files.is_empty());
                    if detailed {
                        entry.changed_files = Some(files);
                    }
                }
            });
        }
    });
    Ok(entries)
}

pub struct BranchLists {
    pub local: Vec<String>,
    /// Remote-tracking branches (e.g. `origin/feature`) without a local branch of that name.
    pub remote_only: Vec<String>,
}

/// One `for-each-ref` call for both local and remote branches.
pub fn list_branches(repository_path: &Path) -> Result<BranchLists, String> {
    let output = run_git(
        repository_path,
        ["for-each-ref", "--format=%(refname)", "refs/heads", "refs/remotes"],
    )?;
    let mut local = Vec::new();
    let mut remote = Vec::new();
    for line in output.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix("refs/heads/") {
            local.push(name.to_string());
        } else if let Some(name) = line.strip_prefix("refs/remotes/") {
            if !name.ends_with("/HEAD") && name.contains('/') {
                remote.push(name.to_string());
            }
        }
    }
    remote.retain(|name| match name.split_once('/') {
        Some((_, local_name)) => !local.iter().any(|existing| existing == local_name),
        None => false,
    });
    Ok(BranchLists {
        local,
        remote_only: remote,
    })
}

pub fn list_stashes(repository_path: &Path) -> Vec<(String, String)> {
    run_git(repository_path, ["stash", "list", "--format=%gd%x09%gs"])
        .ok()
        .map(|output| {
            output
                .lines()
                .filter_map(|line| line.split_once('\t'))
                .map(|(reference, subject)| (reference.to_string(), subject.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

pub struct RepositorySnapshot {
    pub worktrees: Vec<WorktreeEntry>,
    pub local_branches: Vec<String>,
    pub remote_only_branches: Vec<String>,
    pub stashes: Vec<(String, String)>,
}

/// Everything the UI needs, gathered by independent git processes running in parallel.
pub fn load_repository(
    repository_path: &Path,
    detailed_path: Option<&Path>,
) -> Result<RepositorySnapshot, String> {
    std::thread::scope(|scope| {
        let worktrees = scope.spawn(|| list_worktrees(repository_path, detailed_path));
        let branches = scope.spawn(|| list_branches(repository_path));
        let stashes = scope.spawn(|| list_stashes(repository_path));
        let worktrees = worktrees
            .join()
            .unwrap_or_else(|_| Err("worker thread failed".to_string()))?;
        let branches = branches
            .join()
            .unwrap_or_else(|_| Err("worker thread failed".to_string()))?;
        Ok(RepositorySnapshot {
            worktrees,
            local_branches: branches.local,
            remote_only_branches: branches.remote_only,
            stashes: stashes.join().unwrap_or_default(),
        })
    })
}

pub fn list_local_branches(repository_path: &Path) -> Result<Vec<String>, String> {
    let output = run_git(
        repository_path,
        ["for-each-ref", "--format=%(refname:short)", "refs/heads"],
    )?;
    Ok(output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

/// Cheap local checks first, then git's own rules via `check-ref-format --branch`.
pub fn validate_branch_name(repository_path: &Path, branch_name: &str) -> Result<(), String> {
    if branch_name.is_empty() {
        return Err("branch name is empty".to_string());
    }
    if branch_name.starts_with('-') {
        return Err("branch name must not start with '-'".to_string());
    }
    if branch_name == "@" || branch_name.contains("@{") {
        return Err("branch name must not be '@' or contain '@{'".to_string());
    }
    if branch_name
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err("branch name must not contain spaces or control characters".to_string());
    }
    run_git(
        repository_path,
        ["check-ref-format", "--branch", branch_name],
    )
    .map(|_| ())
    .map_err(|error| format!("invalid branch name '{branch_name}': {error}"))
}

pub fn create_worktree(
    repository_path: &Path,
    request: &CreateWorktreeRequest,
) -> Result<String, String> {
    let destination = if request.destination.is_absolute() {
        request.destination.clone()
    } else {
        repository_path.join(&request.destination)
    };
    if destination.as_os_str().is_empty() {
        return Err("destination folder is empty".to_string());
    }
    if destination.exists() {
        let is_empty_directory = destination.is_dir()
            && std::fs::read_dir(&destination)
                .map(|mut entries| entries.next().is_none())
                .unwrap_or(false);
        if !is_empty_directory {
            return Err(format!(
                "destination {} already exists and is not an empty folder; nothing was changed",
                destination.display()
            ));
        }
    }

    let local_branches = list_local_branches(repository_path)?;
    let mut arguments: Vec<std::ffi::OsString> = vec!["worktree".into(), "add".into()];
    let created_branch_name = match &request.branch_choice {
        BranchChoice::ExistingBranch(branch_name) => {
            if !local_branches.contains(branch_name) {
                return Err(format!("branch '{branch_name}' does not exist"));
            }
            arguments.push(destination.clone().into_os_string());
            arguments.push(branch_name.into());
            branch_name.clone()
        }
        BranchChoice::NewBranch { name, base_branch } => {
            validate_branch_name(repository_path, name)?;
            if local_branches.contains(name) {
                return Err(format!("branch '{name}' already exists; pick it from the list instead"));
            }
            if !local_branches.contains(base_branch) {
                return Err(format!("base branch '{base_branch}' does not exist"));
            }
            arguments.push("-b".into());
            arguments.push(name.into());
            arguments.push(destination.clone().into_os_string());
            arguments.push(base_branch.into());
            name.clone()
        }
    };

    run_git(repository_path, arguments)?;
    Ok(format!("[worktree] created {created_branch_name} at {}", destination.display()))
}

/// Removes a worktree. Refuses (without touching anything) for the main worktree,
/// unknown paths, and — unless `force` — worktrees with uncommitted or unknown changes.
pub fn remove_worktree(
    repository_path: &Path,
    worktree_path: &Path,
    force: bool,
) -> Result<String, String> {
    let current_entries = list_worktrees(repository_path, None)?;
    let Some(entry) = current_entries
        .iter()
        .find(|entry| entry.path == worktree_path)
    else {
        return Err(format!(
            "worktree {} is not in git's list anymore; nothing was removed",
            worktree_path.display()
        ));
    };
    if entry.is_main {
        return Err("the main worktree can never be removed".to_string());
    }
    if !force {
        match entry.has_uncommitted_changes {
            Some(false) => {}
            Some(true) => {
                return Err(format!(
                    "refused: {} has uncommitted changes. Commit or stash them, or tick the force option to discard them.",
                    worktree_path.display()
                ));
            }
            None => {
                return Err(format!(
                    "refused: could not verify that {} is clean. Nothing was removed.",
                    worktree_path.display()
                ));
            }
        }
    }

    let mut arguments: Vec<&OsStr> = vec![OsStr::new("worktree"), OsStr::new("remove")];
    if force {
        arguments.push(OsStr::new("--force"));
    }
    arguments.push(OsStr::new("--"));
    arguments.push(worktree_path.as_os_str());
    run_git(repository_path, arguments)?;
    Ok(format!("[worktree] removed {}", worktree_path.display()))
}

pub fn prune_worktrees(repository_path: &Path) -> Result<String, String> {
    let output = run_git(repository_path, ["worktree", "prune", "--verbose"])?;
    let details = output.trim();
    if details.is_empty() {
        Ok("[prune] nothing to prune".to_string())
    } else {
        Ok(format!("[prune] {details}"))
    }
}

#[derive(Debug, Clone)]
pub enum CheckoutTarget {
    LocalBranch(String),
    /// A remote-tracking branch such as `origin/feature`; a local tracking branch is created.
    RemoteBranch(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeHandling {
    /// Stash the changes (tagged with the current branch) and leave them there.
    LeaveOnCurrentBranch,
    /// Stash, switch, then re-apply the changes on the target branch.
    BringToTargetBranch,
}

/// Validates the checkout and returns the git arguments plus the success message.
/// Nothing is modified here, so it is safe to call before stashing.
fn plan_checkout(
    repository_path: &Path,
    target: &CheckoutTarget,
) -> Result<(Vec<String>, String), String> {
    let (branch_lists, worktrees) = std::thread::scope(|scope| {
        let branches = scope.spawn(|| list_branches(repository_path));
        let worktrees = scope.spawn(|| list_worktrees_basic(repository_path));
        (
            branches
                .join()
                .unwrap_or_else(|_| Err("worker thread failed".to_string())),
            worktrees
                .join()
                .unwrap_or_else(|_| Err("worker thread failed".to_string())),
        )
    });
    let branch_lists = branch_lists?;
    let worktrees = worktrees?;
    let local_branches = branch_lists.local;
    match target {
        CheckoutTarget::LocalBranch(branch_name) => {
            if !local_branches.contains(branch_name) {
                return Err(format!("branch '{branch_name}' does not exist"));
            }
            if let Some(other) = worktrees.iter().find(|entry| {
                entry.branch_name.as_deref() == Some(branch_name.as_str())
                    && entry.path != repository_path
            }) {
                return Err(format!(
                    "branch '{branch_name}' is already checked out in worktree {}",
                    other.path.display()
                ));
            }
            Ok((
                vec!["checkout".into(), branch_name.clone(), "--".into()],
                format!("[branch] checked out {branch_name}"),
            ))
        }
        CheckoutTarget::RemoteBranch(remote_branch) => {
            if !branch_lists.remote_only.contains(remote_branch) {
                return Err(format!("remote branch '{remote_branch}' is not available"));
            }
            let local_name = remote_branch
                .split_once('/')
                .map(|(_, name)| name)
                .ok_or("invalid remote branch name")?;
            validate_branch_name(repository_path, local_name)?;
            Ok((
                vec![
                    "checkout".into(),
                    "--track".into(),
                    "-b".into(),
                    local_name.to_string(),
                    remote_branch.clone(),
                ],
                format!("[branch] checked out {local_name} (tracking {remote_branch})"),
            ))
        }
    }
}

fn autostash_marker(branch_label: &str) -> String {
    format!("opengit-autostash:{branch_label}")
}

/// Switches branch. Never forced. With uncommitted changes the user chooses
/// (`change_handling`) whether to leave them stashed or bring them along.
/// If anything fails after stashing, the changes are put back or remain in the stash.
pub fn checkout_branch(
    working_directory: &Path,
    target: &CheckoutTarget,
    current_branch_label: &str,
    change_handling: ChangeHandling,
) -> Result<String, String> {
    let (checkout_arguments, success_message) = plan_checkout(working_directory, target)?;
    let has_changes = match read_uncommitted_changes(working_directory) {
        Some(has_changes) => has_changes,
        None => return Err("could not read the status of the worktree; nothing was changed".into()),
    };
    if !has_changes {
        run_git(working_directory, &checkout_arguments)?;
        return Ok(success_message);
    }

    let stash_message = match change_handling {
        ChangeHandling::LeaveOnCurrentBranch => autostash_marker(current_branch_label),
        ChangeHandling::BringToTargetBranch => "opengit-carry".to_string(),
    };
    let stash_output = run_git(
        working_directory,
        ["stash", "push", "--include-untracked", "-m", stash_message.as_str()],
    )?;
    if !stash_output.contains("Saved working directory") {
        // Nothing was stashed (for example only ignored files changed): plain checkout.
        run_git(working_directory, &checkout_arguments)?;
        return Ok(success_message);
    }

    if let Err(checkout_error) = run_git(working_directory, &checkout_arguments) {
        return Err(match run_git(working_directory, ["stash", "pop"]) {
            Ok(_) => format!("{checkout_error}\n(your changes were restored)"),
            Err(pop_error) => format!(
                "{checkout_error}\nrestoring your changes failed, they are safe in stash@{{0}}:\n{pop_error}"
            ),
        });
    }

    match change_handling {
        ChangeHandling::LeaveOnCurrentBranch => Ok(format!(
            "{success_message}; changes left on {current_branch_label} (stashed)"
        )),
        ChangeHandling::BringToTargetBranch => match run_git(working_directory, ["stash", "pop"]) {
            Ok(_) => Ok(format!("{success_message}; your changes were brought along")),
            Err(pop_error) => Err(format!(
                "[branch] switched, but applying your changes failed. They are kept in stash@{{0}}:\n{pop_error}"
            )),
        },
    }
}

/// Reference (e.g. `stash@{1}`) of the stash OpenGit made when leaving `branch_name`.
pub fn find_autostash_in(stashes: &[(String, String)], branch_name: &str) -> Option<String> {
    let marker = autostash_marker(branch_name);
    stashes
        .iter()
        .find(|(_, subject)| subject.ends_with(&marker))
        .map(|(reference, _)| reference.clone())
}

/// `git stash pop <reference>`: on conflict git keeps the stash, so nothing is lost.
pub fn restore_autostash(worktree_path: &Path, reference: &str) -> Result<String, String> {
    run_git(worktree_path, ["stash", "pop", reference])?;
    Ok("[stash] restored your stashed changes".to_string())
}

const MAXIMUM_DIFF_BYTES: usize = 400_000;

/// Read-only diff of one file against HEAD (untracked files are shown as all-added).
pub fn read_file_diff(worktree_path: &Path, file: &ChangedFile) -> Result<String, String> {
    let mut text = if file.is_untracked() {
        use std::io::Read;
        let full_path = worktree_path.join(&file.path);
        let opened = std::fs::File::open(&full_path)
            .map_err(|error| format!("cannot read {}: {error}", full_path.display()))?;
        let mut bytes = Vec::new();
        opened
            .take(MAXIMUM_DIFF_BYTES as u64)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("cannot read {}: {error}", full_path.display()))?;
        if bytes.contains(&0) {
            return Ok("Binary file (untracked)".to_string());
        }
        let content = String::from_utf8_lossy(&bytes);
        let mut diff = format!("new file: {}\n@@ new file @@\n", file.path);
        for line in content.lines() {
            diff.push('+');
            diff.push_str(line);
            diff.push('\n');
        }
        diff
    } else {
        run_git(
            worktree_path,
            [
                "diff",
                "HEAD",
                "--no-color",
                "--no-ext-diff",
                "--",
                file.path.as_str(),
            ],
        )?
    };
    if text.trim().is_empty() {
        return Ok("(no textual changes)".to_string());
    }
    if text.len() > MAXIMUM_DIFF_BYTES {
        let mut cut = MAXIMUM_DIFF_BYTES;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("\n... diff truncated ...\n");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(directory: &Path, arguments: &[&str]) {
        run_git(directory, arguments).unwrap();
    }

    #[test]
    fn worktree_lifecycle_is_safe() {
        let root = std::env::temp_dir().join(format!("opengit-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let repository = root.join("project");
        std::fs::create_dir_all(&repository).unwrap();
        git(&repository, &["init", "-q", "-b", "main"]);
        git(&repository, &["config", "user.email", "t@example.com"]);
        git(&repository, &["config", "user.name", "t"]);
        std::fs::write(repository.join("a.txt"), "a").unwrap();
        git(&repository, &["add", "."]);
        git(&repository, &["commit", "-q", "-m", "first"]);
        git(&repository, &["branch", "other"]);
        let repository = find_repository_root(&repository).unwrap();

        // invalid names are rejected
        assert!(validate_branch_name(&repository, "bad name").is_err());
        assert!(validate_branch_name(&repository, "-x").is_err());
        assert!(validate_branch_name(&repository, "a..b").is_err());

        // create from new branch
        let destination = root.join("project-worktrees").join("feature-login");
        let request = CreateWorktreeRequest {
            branch_choice: BranchChoice::NewBranch {
                name: "feature/login".into(),
                base_branch: "main".into(),
            },
            destination: destination.clone(),
        };
        create_worktree(&repository, &request).unwrap();
        // destination now exists and is non-empty: refuse a second time
        assert!(create_worktree(&repository, &request).is_err());

        let worktrees = list_worktrees(&repository, None).unwrap();
        assert_eq!(worktrees.len(), 2);
        let linked = worktrees.iter().find(|entry| !entry.is_main).unwrap();
        assert_eq!(linked.branch_name.as_deref(), Some("feature/login"));
        assert_eq!(linked.has_uncommitted_changes, Some(false));

        // main worktree can never be removed, even forced
        assert!(remove_worktree(&repository, &repository, true).is_err());

        // checkout: other is free, feature/login is checked out elsewhere
        checkout_branch(&repository, &CheckoutTarget::LocalBranch("other".into()), "main", ChangeHandling::BringToTargetBranch).unwrap();
        assert!(
            checkout_branch(
                &repository,
                &CheckoutTarget::LocalBranch("feature/login".into()),
                "other",
                ChangeHandling::BringToTargetBranch,
            )
            .is_err()
        );

        // dirty worktree: refused without force, removed with force
        std::fs::write(linked.path.join("new.txt"), "x").unwrap();
        let error = remove_worktree(&repository, &linked.path, false).unwrap_err();
        assert!(error.contains("uncommitted"));
        assert!(linked.path.exists());
        remove_worktree(&repository, &linked.path, true).unwrap();
        assert!(!linked.path.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn switching_branch_with_changes_leaves_or_brings_them() {
        let root = std::env::temp_dir().join(format!("opengit-stash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let repository = root.join("project");
        std::fs::create_dir_all(&repository).unwrap();
        git(&repository, &["init", "-q", "-b", "main"]);
        git(&repository, &["config", "user.email", "t@example.com"]);
        git(&repository, &["config", "user.name", "t"]);
        std::fs::write(repository.join("a.txt"), "a").unwrap();
        git(&repository, &["add", "."]);
        git(&repository, &["commit", "-q", "-m", "first"]);
        git(&repository, &["branch", "other"]);
        let repository = find_repository_root(&repository).unwrap();
        let other = CheckoutTarget::LocalBranch("other".into());
        let main = CheckoutTarget::LocalBranch("main".into());

        // Leave: changes disappear from "other" and can be restored on main.
        std::fs::write(repository.join("a.txt"), "changed").unwrap();
        std::fs::write(repository.join("new.txt"), "untracked").unwrap();
        checkout_branch(&repository, &other, "main", ChangeHandling::LeaveOnCurrentBranch).unwrap();
        assert_eq!(std::fs::read_to_string(repository.join("a.txt")).unwrap(), "a");
        assert!(!repository.join("new.txt").exists());
        checkout_branch(&repository, &main, "other", ChangeHandling::LeaveOnCurrentBranch).unwrap();
        let reference = find_autostash_in(&list_stashes(&repository), "main").expect("stash for main");
        restore_autostash(&repository, &reference).unwrap();
        assert_eq!(std::fs::read_to_string(repository.join("a.txt")).unwrap(), "changed");
        assert!(repository.join("new.txt").exists());
        assert!(find_autostash_in(&list_stashes(&repository), "main").is_none());

        // Bring: changes follow to "other".
        checkout_branch(&repository, &other, "main", ChangeHandling::BringToTargetBranch).unwrap();
        assert_eq!(std::fs::read_to_string(repository.join("a.txt")).unwrap(), "changed");
        assert!(repository.join("new.txt").exists());

        let _ = std::fs::remove_dir_all(&root);
    }
}
