//! The egui user interface. All git work happens on background threads;
//! results come back through a channel and are applied at the start of each frame.

use crate::config::AppConfig;
use crate::git_runner::{
    self, BranchChoice, ChangeHandling, CheckoutTarget, CreateWorktreeRequest,
};
use crate::diff_parser::{self, CellKind, DiffLine, SplitRow};
use crate::launcher;
use crate::worktree_parser::{ChangedFile, WorktreeEntry};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

const MAXIMUM_MESSAGE_COUNT: usize = 200;

enum FolderPurpose {
    AddRepository,
    WorktreeDestination,
}

enum TaskResult {
    FolderPicked {
        purpose: FolderPurpose,
        folder: Option<PathBuf>,
    },
    RepositoryChecked {
        selected_folder: PathBuf,
        result: Result<PathBuf, String>,
    },
    WorktreesLoaded {
        repository: PathBuf,
        result: Result<git_runner::RepositorySnapshot, String>,
    },
    DiffLoaded {
        worktree: PathBuf,
        file_path: String,
        result: Result<String, String>,
    },
    OperationFinished {
        repository: PathBuf,
        result: Result<String, String>,
    },
}

struct StatusMessage {
    text: String,
    is_error: bool,
}

#[derive(Default)]
struct CreateWorktreeForm {
    use_new_branch: bool,
    existing_branch: String,
    new_branch_name: String,
    base_branch: String,
    destination_text: String,
    destination_is_custom: bool,
}

struct PendingCheckout {
    target: CheckoutTarget,
    target_label: String,
    current_label: String,
    directory: PathBuf,
    bring_changes: bool,
}

struct PendingRemoval {
    worktree_path: PathBuf,
    display_name: String,
    has_uncommitted_changes: Option<bool>,
    force_confirmed: bool,
}

enum PathAction {
    OpenEditor,
    OpenFolder,
    CopyPath,
}

enum RowAction {
    OpenFolder(PathBuf),
    OpenEditor(PathBuf),
    RequestRemoval(usize),
}

pub struct OpenGitApp {
    config: AppConfig,
    selected_repository_index: Option<usize>,
    worktrees: Vec<WorktreeEntry>,
    local_branches: Vec<String>,
    remote_branches: Vec<String>,
    repository_filter: String,
    current_worktree_path: Option<PathBuf>,
    changed_files: Vec<ChangedFile>,
    selected_changed_file: Option<String>,
    diff_text: Option<String>,
    diff_lines: Vec<DiffLine>,
    diff_split_rows: Vec<SplitRow>,
    diff_longest_line_chars: usize,
    diff_horizontal_offset: f32,
    branch_filter: String,
    messages: Vec<StatusMessage>,
    task_sender: Sender<TaskResult>,
    task_receiver: Receiver<TaskResult>,
    repaint_context: egui::Context,
    pending_task_count: usize,
    folder_dialog_is_open: bool,
    create_form: CreateWorktreeForm,
    pending_removal: Option<PendingRemoval>,
    pending_checkout: Option<PendingCheckout>,
    create_dialog_open: bool,
    restorable_stash: Option<String>,
    stashes: Vec<(String, String)>,
    shortened_path_cache: std::collections::HashMap<(String, u32), String>,
    last_activity: std::time::Instant,
    memory_trimmed: bool,
}

impl OpenGitApp {
    pub fn new(creation_context: &eframe::CreationContext<'_>) -> Self {
        creation_context
            .egui_ctx
            .set_visuals_of(egui::Theme::Dark, dark_visuals());
        creation_context
            .egui_ctx
            .set_visuals_of(egui::Theme::Light, light_visuals());
        install_system_fallback_fonts(&creation_context.egui_ctx);
        let (config, load_warning) = AppConfig::load();
        let (task_sender, task_receiver) = channel();
        let mut app = Self {
            config,
            selected_repository_index: None,
            worktrees: Vec::new(),
            local_branches: Vec::new(),
            remote_branches: Vec::new(),
            repository_filter: String::new(),
            current_worktree_path: None,
            changed_files: Vec::new(),
            selected_changed_file: None,
            diff_text: None,
            diff_lines: Vec::new(),
            diff_split_rows: Vec::new(),
            diff_longest_line_chars: 0,
            diff_horizontal_offset: 0.0,
            branch_filter: String::new(),
            messages: Vec::new(),
            task_sender,
            task_receiver,
            repaint_context: creation_context.egui_ctx.clone(),
            pending_task_count: 0,
            folder_dialog_is_open: false,
            create_form: CreateWorktreeForm::default(),
            pending_removal: None,
            pending_checkout: None,
            create_dialog_open: false,
            restorable_stash: None,
            stashes: Vec::new(),
            shortened_path_cache: std::collections::HashMap::new(),
            last_activity: std::time::Instant::now(),
            memory_trimmed: false,
        };
        if let Some(warning) = load_warning {
            app.push_error_text(warning);
        }
        if !app.config.repositories.is_empty() {
            app.select_repository(0);
        }
        app
    }

    // ----- messages -----

    fn push_info(&mut self, text: String) {
        eprintln!("{text}");
        self.push_message(text, false);
    }

    fn push_error(&mut self, prefix: &str, error: &str) {
        self.push_error_text(format!("[{prefix}] error:\n{error}"));
    }

    fn push_error_text(&mut self, text: String) {
        eprintln!("{text}");
        self.push_message(text, true);
    }

    fn push_message(&mut self, text: String, is_error: bool) {
        self.messages.push(StatusMessage { text, is_error });
        if self.messages.len() > MAXIMUM_MESSAGE_COUNT {
            self.messages.remove(0);
        }
    }

    // ----- background tasks -----

    fn spawn_task(&mut self, job: impl FnOnce() -> TaskResult + Send + 'static) {
        self.pending_task_count += 1;
        let sender = self.task_sender.clone();
        let context = self.repaint_context.clone();
        std::thread::spawn(move || {
            let result = job();
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    fn pick_folder(&mut self, purpose: FolderPurpose) {
        if self.folder_dialog_is_open {
            return;
        }
        self.folder_dialog_is_open = true;
        self.spawn_task(move || TaskResult::FolderPicked {
            purpose,
            folder: rfd::FileDialog::new().pick_folder(),
        });
    }

    fn selected_repository(&self) -> Option<PathBuf> {
        self.selected_repository_index
            .and_then(|index| self.config.repositories.get(index).cloned())
    }

    fn select_repository(&mut self, index: usize) {
        self.selected_repository_index = Some(index);
        self.current_worktree_path = None;
        self.changed_files.clear();
        self.selected_changed_file = None;
        self.diff_text = None;
        self.worktrees.clear();
        self.local_branches.clear();
        self.remote_branches.clear();
        self.create_form = CreateWorktreeForm::default();
        self.pending_removal = None;
        self.pending_checkout = None;
        self.restorable_stash = None;
        self.refresh();
    }

    fn refresh(&mut self) {
        let Some(repository) = self.selected_repository() else {
            return;
        };
        let detailed_path = self
            .current_worktree()
            .map(|entry| entry.path.clone())
            .unwrap_or_else(|| repository.clone());
        self.spawn_task(move || TaskResult::WorktreesLoaded {
            result: git_runner::load_repository(&repository, Some(&detailed_path)),
            repository,
        });
    }

    /// Takes the changed-file list of the current worktree out of the freshly loaded snapshot.
    fn apply_current_changes(&mut self) {
        let (files, needs_detail, branch_name) = match self.current_worktree() {
            Some(entry) => (
                entry
                    .changed_files
                    .clone()
                    .or_else(|| (entry.has_uncommitted_changes == Some(false)).then(Vec::new)),
                entry.changed_files.is_none() && entry.has_uncommitted_changes == Some(true),
                entry.branch_name.clone(),
            ),
            None => (None, false, None),
        };
        self.restorable_stash =
            branch_name.and_then(|branch| git_runner::find_autostash_in(&self.stashes, &branch));
        if needs_detail {
            // The worktree shown now differs from the one we detailed: load once more.
            self.refresh();
            return;
        }
        self.changed_files = files.unwrap_or_default();
        let selected_still_changed = self.selected_changed_file.clone().filter(|selected| {
            self.changed_files.iter().any(|file| &file.path == selected)
        });
        match selected_still_changed {
            Some(selected) => self.select_changed_file(selected),
            None => {
                self.selected_changed_file = None;
                self.diff_text = None;
            }
        }
    }

    fn save_config(&mut self) {
        if let Err(error) = self.config.save() {
            self.push_error_text(error);
        }
    }

    fn handle_task_result(&mut self, task_result: TaskResult) {
        self.pending_task_count = self.pending_task_count.saturating_sub(1);
        match task_result {
            TaskResult::FolderPicked { purpose, folder } => {
                self.folder_dialog_is_open = false;
                let Some(folder) = folder else { return };
                match purpose {
                    FolderPurpose::AddRepository => {
                        self.spawn_task(move || TaskResult::RepositoryChecked {
                            result: git_runner::find_repository_root(&folder),
                            selected_folder: folder,
                        });
                    }
                    FolderPurpose::WorktreeDestination => {
                        self.create_form.destination_text = folder.display().to_string();
                        self.create_form.destination_is_custom = true;
                    }
                }
            }
            TaskResult::RepositoryChecked {
                selected_folder,
                result,
            } => match result {
                Ok(root) => {
                    if let Some(index) = self
                        .config
                        .repositories
                        .iter()
                        .position(|existing| existing == &root)
                    {
                        self.push_info(format!("[repository] already in list: {}", root.display()));
                        self.select_repository(index);
                    } else {
                        self.push_info(format!("[repository] added {}", root.display()));
                        self.config.repositories.push(root);
                        self.save_config();
                        self.select_repository(self.config.repositories.len() - 1);
                    }
                }
                Err(error) => self.push_error_text(format!(
                    "[repository] {} is not a usable git repository:\n{error}",
                    selected_folder.display()
                )),
            },
            TaskResult::WorktreesLoaded { repository, result } => {
                if self.selected_repository().as_deref() != Some(repository.as_path()) {
                    return; // The user switched repository while this was loading.
                }
                match result {
                    Ok(snapshot) => {
                        self.worktrees = snapshot.worktrees;
                        self.local_branches = snapshot.local_branches;
                        self.remote_branches = snapshot.remote_only_branches;
                        self.stashes = snapshot.stashes;
                        self.fix_create_form_defaults();
                        self.apply_current_changes();
                    }
                    Err(error) => {
                        self.worktrees.clear();
                        self.local_branches.clear();
                        self.remote_branches.clear();
                        self.push_error("refresh", &error);
                    }
                }
            }
            TaskResult::DiffLoaded {
                worktree,
                file_path,
                result,
            } => {
                if self.current_worktree().map(|entry| &entry.path) != Some(&worktree)
                    || self.selected_changed_file.as_deref() != Some(file_path.as_str())
                {
                    return;
                }
                match result {
                    Ok(text) => {
                        self.diff_lines = diff_parser::parse_unified_diff(&text);
                        self.diff_split_rows = diff_parser::build_split_rows(&self.diff_lines);
                        self.diff_longest_line_chars = self
                            .diff_lines
                            .iter()
                            .map(|line| match line {
                                DiffLine::Meta(text) | DiffLine::Hunk(text) => text.chars().count(),
                                DiffLine::Context { text, .. }
                                | DiffLine::Added { text, .. }
                                | DiffLine::Removed { text, .. } => text.chars().count(),
                            })
                            .max()
                            .unwrap_or(0);
                        self.diff_text = Some(text);
                    }
                    Err(error) => {
                        self.diff_lines.clear();
                        self.diff_split_rows.clear();
                        self.diff_text = Some(String::new());
                        self.push_error("diff", &error);
                    }
                }
            }
            TaskResult::OperationFinished { repository, result } => {
                match result {
                    Ok(message) => self.push_info(message),
                    Err(error) => self.push_error("git", &error),
                }
                if self.selected_repository().as_deref() == Some(repository.as_path()) {
                    self.refresh();
                }
            }
        }
    }

    // ----- create form helpers -----

    fn branches_available_for_checkout(&self) -> Vec<String> {
        self.local_branches
            .iter()
            .filter(|branch| {
                !self
                    .worktrees
                    .iter()
                    .any(|entry| entry.branch_name.as_deref() == Some(branch.as_str()))
            })
            .cloned()
            .collect()
    }

    fn fix_create_form_defaults(&mut self) {
        let available = self.branches_available_for_checkout();
        if !available.contains(&self.create_form.existing_branch) {
            self.create_form.existing_branch = available.first().cloned().unwrap_or_default();
        }
        if !self.local_branches.contains(&self.create_form.base_branch) {
            self.create_form.base_branch = self
                .worktrees
                .first()
                .and_then(|main_entry| main_entry.branch_name.clone())
                .filter(|name| self.local_branches.contains(name))
                .or_else(|| self.local_branches.first().cloned())
                .unwrap_or_default();
        }
    }

    fn suggested_destination(repository: &Path, branch_name: &str) -> String {
        let trimmed = branch_name.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        let repository_name = repository
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "repository".to_string());
        let folder_name = trimmed.replace(['/', '\\'], "-");
        let base_directory = repository.parent().unwrap_or(repository);
        base_directory
            .join(format!("{repository_name}-worktrees"))
            .join(folder_name)
            .display()
            .to_string()
    }

    // ----- drawing -----

    fn remove_selected_repository(&mut self) {
        let Some(index) = self.selected_repository_index.take() else {
            return;
        };
        let removed = self.config.repositories.remove(index);
        self.push_info(format!("[repository] removed from list {}", removed.display()));
        self.save_config();
        self.worktrees.clear();
        self.local_branches.clear();
        self.remote_branches.clear();
        self.pending_removal = None;
        if !self.config.repositories.is_empty() {
            self.select_repository(index.min(self.config.repositories.len() - 1));
        }
    }

    /// The worktree chosen in the toolbar; falls back to the repository folder, then the first entry.
    fn current_worktree(&self) -> Option<&WorktreeEntry> {
        let repository = self.selected_repository();
        self.current_worktree_path
            .as_ref()
            .and_then(|path| self.worktrees.iter().find(|entry| &entry.path == path))
            .or_else(|| {
                self.worktrees
                    .iter()
                    .find(|entry| Some(&entry.path) == repository.as_ref())
            })
            .or_else(|| self.worktrees.first())
    }

    fn current_branch_name(&self) -> String {
        self.current_worktree()
            .map(WorktreeEntry::display_name)
            .unwrap_or_else(|| "-".to_string())
    }

    /// Top bar in the style of GitHub Desktop: repository and branch dropdowns, then actions.
    fn draw_toolbar(&mut self, ui: &mut egui::Ui) {
        let repository = self.selected_repository();
        let repository_name = repository
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "None".to_string());
        let branch_name = self.current_branch_name();
        let dark = ui.visuals().dark_mode;
        let current_worktree_directory = self
            .current_worktree()
            .map(|entry| entry.path.clone())
            .or_else(|| repository.clone());
        let worktree_label = current_worktree_directory
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "-".to_string());
        let mut chosen_worktree_path: Option<PathBuf> = None;

        let mut chosen_repository_index = None;
        let mut add_repository_requested = false;
        let mut remove_repository_requested = false;
        let mut checkout_target: Option<CheckoutTarget> = None;
        let mut refresh_requested = false;
        let mut prune_requested = false;
        let mut path_action: Option<(PathAction, PathBuf)> = None;
        let toolbar_context = ui.ctx().clone();
        let mut new_worktree_requested = false;
        let mut editor_command_edited = false;

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            ui.spacing_mut().button_padding = egui::vec2(16.0, 0.0);
            ui.spacing_mut().interact_size.y = NAVIGATION_BAR_HEIGHT;
            let widgets = &mut ui.visuals_mut().widgets;
            widgets.inactive.bg_stroke = egui::Stroke::NONE;
            widgets.hovered.bg_stroke = egui::Stroke::NONE;
            widgets.active.bg_stroke = egui::Stroke::NONE;
            widgets.open.bg_stroke = egui::Stroke::NONE;
            let repository_response = ui.menu_button(toolbar_caption(dark, "Current repository", &repository_name), |ui| {
                reset_menu_style(ui);
                ui.set_min_width(280.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.repository_filter)
                        .hint_text("Filter repositories")
                        .desired_width(f32::INFINITY),
                );
                let filter = self.repository_filter.to_lowercase();
                egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                    for (index, path) in self.config.repositories.iter().enumerate() {
                        let name = path
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.display().to_string());
                        if !filter.is_empty() && !name.to_lowercase().contains(&filter) {
                            continue;
                        }
                        let is_selected = self.selected_repository_index == Some(index);
                        if ui
                            .selectable_label(is_selected, name)
                            .on_hover_text(path.display().to_string())
                            .clicked()
                        {
                            chosen_repository_index = Some(index);
                            ui.close();
                        }
                    }
                });
                ui.separator();
                if ui
                    .add_enabled(!self.folder_dialog_is_open, egui::Button::new("Add repository…"))
                    .clicked()
                {
                    add_repository_requested = true;
                    ui.close();
                }
                if ui
                    .add_enabled(repository.is_some(), egui::Button::new("Remove from list"))
                    .on_hover_text("Files on disk are not touched")
                    .clicked()
                {
                    remove_repository_requested = true;
                    ui.close();
                }
            });
            if let Some(path) = repository.clone() {
                // A separate popup id: the default one is shared with the left-click menu,
                // and a plain context_menu would close that menu on every left click.
                let response = repository_response
                    .response
                    .on_hover_text("Right-click: open in editor, Explorer, copy path");
                egui::Popup::context_menu(&response)
                    .id(response.id.with("repository_context_menu"))
                    .show(|ui| path_context_menu(ui, &path, &mut path_action));
            }

            navigation_divider(ui);
            ui.add_enabled_ui(repository.is_some(), |ui| {
                if self.worktrees.is_empty() {
                    if ui
                        .button(toolbar_caption(dark, "Current worktree", "New worktree"))
                        .clicked()
                    {
                        new_worktree_requested = true;
                    }
                    return;
                }
                let worktree_response = ui.menu_button(toolbar_caption(dark, "Current worktree", &worktree_label), |ui| {
                    reset_menu_style(ui);
                    ui.set_min_width(320.0);
                    for entry in &self.worktrees {
                        let is_current = Some(&entry.path) == current_worktree_directory.as_ref();
                        let folder_name = entry
                            .path
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| entry.path.display().to_string());
                        let label = format!("{folder_name}  -  {}", entry.display_name());
                        if ui
                            .selectable_label(is_current, label)
                            .on_hover_text(entry.path.display().to_string())
                            .clicked()
                        {
                            chosen_worktree_path = Some(entry.path.clone());
                            ui.close();
                        }
                    }
                    ui.separator();
                    if ui.button("New worktree…").clicked() {
                        new_worktree_requested = true;
                        ui.close();
                    }
                });
                if let Some(path) = current_worktree_directory.clone() {
                    let response = worktree_response
                        .response
                        .on_hover_text("Right-click: open in editor, Explorer, copy path");
                    egui::Popup::context_menu(&response)
                        .id(response.id.with("worktree_context_menu"))
                        .show(|ui| path_context_menu(ui, &path, &mut path_action));
                }
            });

            navigation_divider(ui);
            ui.add_enabled_ui(repository.is_some(), |ui| {
                ui.menu_button(toolbar_caption(dark, "Current branch", &branch_name), |ui| {
                    reset_menu_style(ui);
                    ui.set_min_width(300.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.branch_filter)
                            .hint_text("Filter branches")
                            .desired_width(f32::INFINITY),
                    );
                    let filter = self.branch_filter.to_lowercase();
                    let matches_filter =
                        |name: &str| filter.is_empty() || name.to_lowercase().contains(&filter);
                    egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                        ui.weak("Local branches");
                        for branch in self.local_branches.iter().filter(|name| matches_filter(name)) {
                            let is_current = *branch == branch_name;
                            let checked_out_elsewhere = !is_current
                                && self.worktrees.iter().any(|entry| {
                                    entry.branch_name.as_deref() == Some(branch.as_str())
                                });
                            let label = if checked_out_elsewhere {
                                format!("{branch}  (in another worktree)")
                            } else if is_current {
                                format!("{branch}  (current)")
                            } else {
                                branch.clone()
                            };
                            if ui
                                .add_enabled(
                                    !checked_out_elsewhere,
                                    egui::Button::selectable(is_current, label),
                                )
                                .clicked()
                                && !is_current
                            {
                                checkout_target = Some(CheckoutTarget::LocalBranch(branch.clone()));
                                ui.close();
                            }
                        }
                        let remote_matches: Vec<&String> = self
                            .remote_branches
                            .iter()
                            .filter(|name| matches_filter(name))
                            .collect();
                        if !remote_matches.is_empty() {
                            ui.separator();
                            ui.weak("Remote branches (creates a tracking branch)");
                            for branch in remote_matches {
                                if ui.button(branch.as_str()).clicked() {
                                    checkout_target =
                                        Some(CheckoutTarget::RemoteBranch(branch.clone()));
                                    ui.close();
                                }
                            }
                        }
                    });
                });
            });

            navigation_divider(ui);
            if ui.button("Refresh").clicked() {
                refresh_requested = true;
            }
            if ui
                .add_enabled(repository.is_some(), egui::Button::new("Prune"))
                .on_hover_text("git worktree prune")
                .clicked()
            {
                prune_requested = true;
            }
            if self.pending_task_count > 0 {
                ui.add_space(10.0);
                ui.spinner();
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.menu_button("Settings", |ui| {
                    reset_menu_style(ui);
                    ui.set_min_width(240.0);
                    ui.strong("Theme");
                    let current_preference =
                        ui.ctx().options(|options| options.theme_preference);
                    ui.horizontal(|ui| {
                        for (label, preference) in [
                            ("Auto", egui::ThemePreference::System),
                            ("Light", egui::ThemePreference::Light),
                            ("Dark", egui::ThemePreference::Dark),
                        ] {
                            if ui
                                .selectable_label(current_preference == preference, label)
                                .clicked()
                            {
                                ui.ctx().set_theme(preference);
                            }
                        }
                    });
                    ui.separator();
                    ui.strong("Editor command");
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut self.config.editor_command)
                            .desired_width(f32::INFINITY),
                    );
                    if response.lost_focus() {
                        editor_command_edited = true;
                    }
                });
                navigation_divider(ui);
            });
        });

        if editor_command_edited {
            self.save_config();
        }
        if new_worktree_requested {
            self.create_dialog_open = true;
        }
        if let Some((action, path)) = path_action {
            match action {
                PathAction::OpenEditor => self.apply_row_action(Some(RowAction::OpenEditor(path))),
                PathAction::OpenFolder => self.apply_row_action(Some(RowAction::OpenFolder(path))),
                PathAction::CopyPath => {
                    toolbar_context.copy_text(path.display().to_string());
                    self.push_info(format!("[copy] {}", path.display()));
                }
            }
        }

        if let Some(path) = chosen_worktree_path {
            self.current_worktree_path = Some(path);
            self.changed_files.clear();
            self.selected_changed_file = None;
            self.diff_text = None;
            self.load_changes();
        }
        if let Some(index) = chosen_repository_index {
            if self.selected_repository_index != Some(index) {
                self.select_repository(index);
            }
        }
        if add_repository_requested {
            self.pick_folder(FolderPurpose::AddRepository);
        }
        if remove_repository_requested {
            self.remove_selected_repository();
        }
        if refresh_requested {
            self.refresh();
        }
        if let Some(repository) = repository {
            if prune_requested {
                let repository = repository.clone();
                self.spawn_task(move || TaskResult::OperationFinished {
                    result: git_runner::prune_worktrees(&repository),
                    repository,
                });
            }
            if let Some(target) = checkout_target {
                let checkout_directory =
                    current_worktree_directory.unwrap_or_else(|| repository.clone());
                if self.changed_files.is_empty() {
                    self.spawn_checkout(
                        repository,
                        checkout_directory,
                        target,
                        branch_name.clone(),
                        ChangeHandling::BringToTargetBranch,
                    );
                } else {
                    let target_label = match &target {
                        CheckoutTarget::LocalBranch(name) | CheckoutTarget::RemoteBranch(name) => {
                            name.clone()
                        }
                    };
                    self.pending_checkout = Some(PendingCheckout {
                        target,
                        target_label,
                        current_label: branch_name.clone(),
                        directory: checkout_directory,
                        bring_changes: false,
                    });
                }
            }
        }
    }

    fn draw_create_dialog(&mut self, context: &egui::Context, repository: &Path) {
        if !self.create_dialog_open {
            return;
        }
        let mut close_requested = false;
        #[allow(deprecated)]
        let dialog_id = egui::Id::new("create_worktree_dialog");
        let response = egui::Modal::new(dialog_id).show(context, |ui| {
            ui.set_width(520.0);
            ui.heading("New worktree");
            ui.add_space(8.0);
            self.draw_create_form(ui, repository);
            ui.add_space(10.0);
            if ui.button("Close").clicked() {
                close_requested = true;
            }
        });
        if response.should_close() || close_requested {
            self.create_dialog_open = false;
        }
    }

    fn draw_create_form(&mut self, ui: &mut egui::Ui, repository: &Path) {
        egui::Frame::NONE.show(ui, |ui| {
                let available_branches = self.branches_available_for_checkout();
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.create_form.use_new_branch, false, "Existing branch");
                    ui.radio_value(&mut self.create_form.use_new_branch, true, "New branch");
                });

                if self.create_form.use_new_branch {
                    ui.horizontal(|ui| {
                        ui.label("Name:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.create_form.new_branch_name)
                                .desired_width(200.0),
                        );
                        ui.label("from:");
                        egui::ComboBox::from_id_salt("base_branch")
                            .selected_text(self.create_form.base_branch.clone())
                            .show_ui(ui, |ui| {
                                for branch in &self.local_branches {
                                    ui.selectable_value(
                                        &mut self.create_form.base_branch,
                                        branch.clone(),
                                        branch,
                                    );
                                }
                            });
                    });
                } else if available_branches.is_empty() {
                    ui.weak("No free local branch (all are checked out in a worktree).");
                } else {
                    ui.horizontal(|ui| {
                        ui.label("Branch:");
                        egui::ComboBox::from_id_salt("existing_branch")
                            .selected_text(self.create_form.existing_branch.clone())
                            .show_ui(ui, |ui| {
                                for branch in &available_branches {
                                    ui.selectable_value(
                                        &mut self.create_form.existing_branch,
                                        branch.clone(),
                                        branch,
                                    );
                                }
                            });
                    });
                }

                let branch_for_path = if self.create_form.use_new_branch {
                    self.create_form.new_branch_name.clone()
                } else {
                    self.create_form.existing_branch.clone()
                };
                if !self.create_form.destination_is_custom {
                    self.create_form.destination_text =
                        Self::suggested_destination(repository, &branch_for_path);
                }

                ui.horizontal(|ui| {
                    ui.label("Folder:");
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut self.create_form.destination_text)
                            .desired_width(ui.available_width() - 80.0),
                    );
                    if response.changed() {
                        self.create_form.destination_is_custom = true;
                    }
                    if ui
                        .add_enabled(!self.folder_dialog_is_open, egui::Button::new("Browse…"))
                        .clicked()
                    {
                        self.pick_folder(FolderPurpose::WorktreeDestination);
                    }
                });

                let branch_choice = if self.create_form.use_new_branch {
                    BranchChoice::NewBranch {
                        name: self.create_form.new_branch_name.trim().to_string(),
                        base_branch: self.create_form.base_branch.clone(),
                    }
                } else {
                    BranchChoice::ExistingBranch(self.create_form.existing_branch.clone())
                };
                let branch_is_filled = match &branch_choice {
                    BranchChoice::ExistingBranch(name) => !name.is_empty(),
                    BranchChoice::NewBranch { name, base_branch } => {
                        !name.is_empty() && !base_branch.is_empty()
                    }
                };
                let destination_is_filled = !self.create_form.destination_text.trim().is_empty();
                if ui
                    .add_enabled(
                        branch_is_filled && destination_is_filled,
                        egui::Button::new("Create"),
                    )
                    .clicked()
                {
                    let request = CreateWorktreeRequest {
                        branch_choice,
                        destination: PathBuf::from(self.create_form.destination_text.trim()),
                    };
                    let repository = repository.to_path_buf();
                    self.spawn_task(move || TaskResult::OperationFinished {
                        result: git_runner::create_worktree(&repository, &request),
                        repository,
                    });
                    self.create_dialog_open = false;
                }
            });
    }

    fn draw_worktree_rows(&mut self, ui: &mut egui::Ui) {
        let dark = ui.visuals().dark_mode;
        let mut row_action: Option<RowAction> = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.worktrees.is_empty() {
                    ui.weak("No worktrees loaded.");
                }
                for (index, entry) in self.worktrees.iter().enumerate() {
                    ui.group(|ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(entry.display_name());
                            if entry.is_main {
                                ui.label(badge("main", tone(dark, 0x79b8ff, 0x0366d6)));
                            }
                            if entry.is_locked {
                                let text = match &entry.lock_reason {
                                    Some(reason) => format!("locked: {reason}"),
                                    None => "locked".to_string(),
                                };
                                ui.label(badge(&text, tone(dark, 0xffd33d, 0x735c0f)));
                            }
                            if entry.is_detached {
                                ui.label(badge("detached", tone(dark, 0xffea7f, 0x735c0f)));
                            }
                            if entry.is_prunable {
                                ui.label(badge("missing (prunable)", tone(dark, 0xf97583, 0xcb2431)));
                            }
                            match entry.has_uncommitted_changes {
                                Some(true) => {
                                    ui.label(badge("uncommitted changes", tone(dark, 0xffab70, 0xd15704)));
                                }
                                Some(false) => {
                                    ui.label(badge("clean", tone(dark, 0x85e89d, 0x22863a)));
                                }
                                None => {}
                            }
                        });
                        ui.weak(entry.path.display().to_string());
                        ui.horizontal(|ui| {
                            let folder_exists = entry.path.is_dir();
                            if ui
                                .add_enabled(folder_exists, egui::Button::new("Open folder"))
                                .clicked()
                            {
                                row_action = Some(RowAction::OpenFolder(entry.path.clone()));
                            }
                            if ui
                                .add_enabled(folder_exists, egui::Button::new("Open in editor"))
                                .clicked()
                            {
                                row_action = Some(RowAction::OpenEditor(entry.path.clone()));
                            }
                            if ui
                                .add_enabled(!entry.is_main, egui::Button::new("Delete…"))
                                .on_disabled_hover_text("The main worktree can never be removed")
                                .clicked()
                            {
                                row_action = Some(RowAction::RequestRemoval(index));
                            }
                        });
                    });
                }
            });

        self.apply_row_action(row_action);
    }

    fn apply_row_action(&mut self, row_action: Option<RowAction>) {
        match row_action {
            Some(RowAction::OpenFolder(path)) => match launcher::open_in_file_manager(&path) {
                Ok(()) => self.push_info(format!("[open] folder {}", path.display())),
                Err(error) => self.push_error("open", &error),
            },
            Some(RowAction::OpenEditor(path)) => {
                match launcher::open_in_editor(&self.config.editor_command, &path) {
                    Ok(()) => self.push_info(format!("[open] editor {}", path.display())),
                    Err(error) => self.push_error("open", &error),
                }
            }
            Some(RowAction::RequestRemoval(index)) => {
                if let Some(entry) = self.worktrees.get(index) {
                    self.pending_removal = Some(PendingRemoval {
                        worktree_path: entry.path.clone(),
                        display_name: entry.display_name(),
                        has_uncommitted_changes: entry.has_uncommitted_changes,
                        force_confirmed: false,
                    });
                }
            }
            None => {}
        }
    }

    fn load_changes(&mut self) {
        self.refresh();
    }

    fn select_changed_file(&mut self, file_path: String) {
        let Some(worktree) = self.current_worktree().map(|entry| entry.path.clone()) else {
            return;
        };
        let Some(file) = self
            .changed_files
            .iter()
            .find(|file| file.path == file_path)
            .cloned()
        else {
            return;
        };
        self.selected_changed_file = Some(file_path.clone());
        self.diff_text = None;
        self.spawn_task(move || TaskResult::DiffLoaded {
            result: git_runner::read_file_diff(&worktree, &file),
            worktree,
            file_path,
        });
    }

    fn draw_changes_panel(&mut self, ui: &mut egui::Ui) {
        let dark = ui.visuals().dark_mode;
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.strong("Changes");
            if ui.small_button("Refresh").clicked() {
                self.load_changes();
            }
        });
        ui.weak(format!("{} changed files", self.changed_files.len()));
        let mut restore_requested = false;
        if self.restorable_stash.is_some() {
            ui.group(|ui| {
                ui.label("You left changes on this branch.");
                if ui.button("Restore stashed changes").clicked() {
                    restore_requested = true;
                }
            });
        }
        ui.separator();
        let mut clicked_path: Option<String> = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.changed_files.is_empty() {
                    ui.weak("No local changes");
                }
                for file in &self.changed_files {
                    let is_selected =
                        self.selected_changed_file.as_deref() == Some(file.path.as_str());
                    let letter_color = match file.status_letter() {
                        'D' => tone(dark, 0xf97583, 0xcb2431),
                        'M' | 'R' => tone(dark, 0xffab70, 0xd15704),
                        _ => tone(dark, 0x85e89d, 0x22863a),
                    };
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(file.status_letter().to_string())
                                .monospace()
                                .color(letter_color),
                        );
                        let available_width = ui.available_width() - 24.0;
                        let key = (file.path.clone(), available_width.max(0.0) as u32);
                        let shortened = match self.shortened_path_cache.get(&key) {
                            Some(cached) => cached.clone(),
                            None => {
                                let computed = shorten_path_to_fit(ui, &file.path, available_width);
                                if self.shortened_path_cache.len() > 4000 {
                                    self.shortened_path_cache.clear();
                                }
                                self.shortened_path_cache.insert(key, computed.clone());
                                computed
                            }
                        };
                        if ui
                            .add(egui::Button::selectable(is_selected, shortened))
                            .on_hover_text(&file.path)
                            .clicked()
                        {
                            clicked_path = Some(file.path.clone());
                        }
                    });
                }
            });
        if let Some(path) = clicked_path {
            if self.selected_changed_file.as_deref() == Some(path.as_str()) {
                self.selected_changed_file = None;
                self.diff_text = None;
            } else {
                self.select_changed_file(path);
            }
        }
        if restore_requested {
            if let (Some(reference), Some(repository), Some(directory)) = (
                self.restorable_stash.clone(),
                self.selected_repository(),
                self.current_worktree().map(|entry| entry.path.clone()),
            ) {
                self.spawn_task(move || TaskResult::OperationFinished {
                    result: git_runner::restore_autostash(&directory, &reference),
                    repository,
                });
            }
        }
    }

    fn draw_diff_view(&mut self, ui: &mut egui::Ui) {
        let Some(file_path) = self.selected_changed_file.clone() else {
            return;
        };
        let dark = ui.visuals().dark_mode;
        let mut refresh_requested = false;
        let mut mode_changed = false;
        ui.horizontal(|ui| {
            if ui.button("Refresh").clicked() {
                refresh_requested = true;
            }
            for (label, is_split) in [("Split", true), ("Unified", false)] {
                if ui
                    .selectable_label(self.config.diff_split == is_split, label)
                    .clicked()
                    && self.config.diff_split != is_split
                {
                    self.config.diff_split = is_split;
                    mode_changed = true;
                }
            }
            let shortened = shorten_path_to_fit(ui, &file_path, ui.available_width() - 8.0);
            ui.strong(shortened).on_hover_text(&file_path);
        });
        ui.separator();

        if self.diff_text.is_none() {
            ui.spinner();
        } else {
            self.diff_horizontal_offset = self.draw_diff_rows(ui, dark);
        }

        if mode_changed {
            self.save_config();
        }
        if refresh_requested {
            self.load_changes();
        }
    }

    /// Both modes scroll horizontally. In split mode the two columns keep a fixed half-width
    /// each and their code scrolls together (line numbers stay in place). Line numbers are
    /// painted, the code itself is a selectable label so it can be highlighted and copied.
    /// Returns the horizontal scroll offset to use on the next frame.
    fn draw_diff_rows(&self, ui: &mut egui::Ui, dark: bool) -> f32 {
        let split = self.config.diff_split;
        let font_id = egui::TextStyle::Monospace.resolve(ui.style());
        let character_width = ui
            .painter()
            .layout_no_wrap("M".repeat(100), font_id.clone(), egui::Color32::WHITE)
            .size()
            .x
            / 100.0;
        let row_height = ui.text_style_height(&egui::TextStyle::Monospace) + 2.0;
        let gutter_width = if split {
            character_width * 6.0 + 8.0
        } else {
            character_width * 11.0 + 8.0
        };
        let text_width = character_width * (self.diff_longest_line_chars as f32 + 2.0);
        let weak_color = ui.visuals().weak_text_color();
        let hunk_color = tone(dark, 0x79b8ff, 0x0366d6);
        let added_background = tone(dark, 0x1c3a28, 0xe6ffed);
        let removed_background = tone(dark, 0x4a2128, 0xffeef0);
        let empty_background = tone(dark, 0x1c1f24, 0xf6f8fa);
        let horizontal_offset = self.diff_horizontal_offset;
        let row_count = if split {
            self.diff_split_rows.len()
        } else {
            self.diff_lines.len()
        };

        let output = egui::ScrollArea::both()
            .id_salt(if split { "split_diff_scroll" } else { "unified_diff_scroll" })
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
            .auto_shrink([false, false])
            .show_rows(ui, row_height, row_count, |ui, row_range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let viewport = ui.clip_rect();
                let row_width = viewport.width().max(gutter_width + text_width);

                for row_index in row_range {
                    let (row_rect, _) = ui
                        .allocate_exact_size(egui::vec2(row_width, row_height), egui::Sense::hover());
                    let painter = ui.painter_at(row_rect);

                    if split {
                        let column_width = (viewport.width() - 2.0) / 2.0;
                        let viewport_row = egui::Rect::from_min_size(
                            egui::pos2(viewport.min.x, row_rect.min.y),
                            egui::vec2(viewport.width(), row_height),
                        );
                        match &self.diff_split_rows[row_index] {
                            SplitRow::Meta(text) | SplitRow::Hunk(text) => {
                                let color = if matches!(&self.diff_split_rows[row_index], SplitRow::Hunk(_)) {
                                    hunk_color
                                } else {
                                    weak_color
                                };
                                code_label(
                                    ui,
                                    viewport_row.min + egui::vec2(4.0, 0.0),
                                    text_width.max(viewport.width()),
                                    row_height,
                                    viewport_row,
                                    text,
                                    Some(color),
                                );
                            }
                            SplitRow::Pair { left, right } => {
                                for (cell, left_edge) in [
                                    (left, viewport.min.x),
                                    (right, viewport.min.x + column_width + 2.0),
                                ] {
                                    let cell_rect = egui::Rect::from_min_size(
                                        egui::pos2(left_edge, row_rect.min.y),
                                        egui::vec2(column_width, row_height),
                                    );
                                    let Some(cell) = cell else {
                                        painter.rect_filled(cell_rect, 0.0, empty_background);
                                        continue;
                                    };
                                    let (background, sign) = match cell.kind {
                                        CellKind::Added => (Some(added_background), "+"),
                                        CellKind::Removed => (Some(removed_background), "-"),
                                        CellKind::Context => (None, " "),
                                    };
                                    if let Some(background) = background {
                                        painter.rect_filled(cell_rect, 0.0, background);
                                    }
                                    let code_area = egui::Rect::from_min_max(
                                        cell_rect.min + egui::vec2(gutter_width, 0.0),
                                        cell_rect.max,
                                    );
                                    code_label(
                                        ui,
                                        code_area.min - egui::vec2(horizontal_offset, 0.0),
                                        text_width,
                                        row_height,
                                        code_area,
                                        &cell.text,
                                        None,
                                    );
                                    // The gutter is drawn last so scrolled code never shows under it.
                                    let gutter_rect = egui::Rect::from_min_size(
                                        cell_rect.min,
                                        egui::vec2(gutter_width, row_height),
                                    );
                                    painter.rect_filled(
                                        gutter_rect,
                                        0.0,
                                        background.unwrap_or(ui.visuals().panel_fill),
                                    );
                                    painter.text(
                                        cell_rect.left_center() + egui::vec2(4.0, 0.0),
                                        egui::Align2::LEFT_CENTER,
                                        format!("{:>4} {sign}", cell.number),
                                        font_id.clone(),
                                        weak_color,
                                    );
                                }
                            }
                        }
                    } else {
                        let text_origin = row_rect.min + egui::vec2(4.0, 0.0);
                        let (numbers, sign, background, text, color) = match &self.diff_lines[row_index] {
                            DiffLine::Meta(text) => (String::new(), "", None, text, Some(weak_color)),
                            DiffLine::Hunk(text) => (String::new(), "", None, text, Some(hunk_color)),
                            DiffLine::Context {
                                old_number,
                                new_number,
                                text,
                            } => (format!("{old_number:>4} {new_number:>4}"), " ", None, text, None),
                            DiffLine::Added { new_number, text } => (
                                format!("     {new_number:>4}"),
                                "+",
                                Some(added_background),
                                text,
                                None,
                            ),
                            DiffLine::Removed { old_number, text } => (
                                format!("{old_number:>4}     "),
                                "-",
                                Some(removed_background),
                                text,
                                None,
                            ),
                        };
                        if let Some(background) = background {
                            painter.rect_filled(row_rect, 0.0, background);
                        }
                        if numbers.is_empty() {
                            code_label(ui, text_origin, row_width, row_height, row_rect, text, color);
                        } else {
                            painter.text(
                                row_rect.left_center() + egui::vec2(4.0, 0.0),
                                egui::Align2::LEFT_CENTER,
                                format!("{numbers} {sign}"),
                                font_id.clone(),
                                weak_color,
                            );
                            code_label(
                                ui,
                                row_rect.min + egui::vec2(gutter_width, 0.0),
                                row_width - gutter_width,
                                row_height,
                                row_rect,
                                text,
                                color,
                            );
                        }
                    }
                }
            });
        output.state.clamped_offset().x
    }

    /// Releases resident memory after a couple of idle seconds (Windows only; pages are
    /// brought back on demand), so the app costs little while it sits in the background.
    fn trim_memory_when_idle(&mut self, context: &egui::Context) {
        let active = self.pending_task_count > 0
            || context.input(|input| {
                !input.events.is_empty() || input.pointer.is_moving() || input.pointer.any_down()
            });
        if active {
            self.last_activity = std::time::Instant::now();
            self.memory_trimmed = false;
        } else if !self.memory_trimmed {
            if self.last_activity.elapsed() >= std::time::Duration::from_secs(2) {
                trim_working_set();
                self.memory_trimmed = true;
            } else {
                context.request_repaint_after(std::time::Duration::from_millis(500));
            }
        }
    }

    fn spawn_checkout(
        &mut self,
        repository: PathBuf,
        directory: PathBuf,
        target: CheckoutTarget,
        current_label: String,
        handling: ChangeHandling,
    ) {
        self.spawn_task(move || TaskResult::OperationFinished {
            result: git_runner::checkout_branch(&directory, &target, &current_label, handling),
            repository,
        });
    }

    fn draw_checkout_dialog(&mut self, context: &egui::Context, repository: &Path) {
        let changed_count = self.changed_files.len();
        let Some(pending) = self.pending_checkout.as_mut() else {
            return;
        };
        let mut confirmed = false;
        let mut cancelled = false;
        #[allow(deprecated)]
        let dialog_id = egui::Id::new("switch_branch_dialog");
        let response = egui::Modal::new(dialog_id).show(context, |ui| {
            ui.heading("Switch branch");
            ui.label(format!(
                "You have {changed_count} changed file(s) on {}. What would you like to do with them?",
                pending.current_label
            ));
            ui.add_space(6.0);
            ui.radio_value(
                &mut pending.bring_changes,
                false,
                format!("Leave my changes on {}", pending.current_label),
            );
            ui.weak("They are stashed; restore them when you come back to this branch.");
            ui.add_space(4.0);
            ui.radio_value(
                &mut pending.bring_changes,
                true,
                format!("Bring my changes to {}", pending.target_label),
            );
            ui.weak("They are applied on the new branch. If that conflicts they stay in the stash.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Switch branch").clicked() {
                    confirmed = true;
                }
                if ui.button("Cancel").clicked() {
                    cancelled = true;
                }
            });
        });
        if response.should_close() {
            cancelled = true;
        }
        if confirmed {
            if let Some(pending) = self.pending_checkout.take() {
                let handling = if pending.bring_changes {
                    ChangeHandling::BringToTargetBranch
                } else {
                    ChangeHandling::LeaveOnCurrentBranch
                };
                self.spawn_checkout(
                    repository.to_path_buf(),
                    pending.directory,
                    pending.target,
                    pending.current_label,
                    handling,
                );
            }
        } else if cancelled {
            self.pending_checkout = None;
        }
    }

    fn draw_removal_dialog(&mut self, context: &egui::Context, repository: &Path) {
        let Some(pending) = self.pending_removal.as_mut() else {
            return;
        };
        let mut confirmed = false;
        let mut cancelled = false;

        #[allow(deprecated)]
        let modal_dialog_id = egui::Id::new("remove_worktree_dialog");
        let modal_response = egui::Modal::new(modal_dialog_id).show(
            context,
            |ui| {
                ui.heading("Delete worktree?");
                ui.label(format!("Branch: {}", pending.display_name));
                ui.label(format!("Folder: {}", pending.worktree_path.display()));
                ui.add_space(6.0);

                let needs_force = pending.has_uncommitted_changes != Some(false);
                if needs_force {
                    let reason = if pending.has_uncommitted_changes == Some(true) {
                        "This worktree has uncommitted changes. Deleting is refused unless you explicitly force it."
                    } else {
                        "Could not verify that this worktree is clean. Deleting is refused unless you explicitly force it."
                    };
                    ui.colored_label(ui.visuals().error_fg_color, reason);
                    ui.checkbox(
                        &mut pending.force_confirmed,
                        "Force: discard uncommitted changes permanently",
                    );
                } else {
                    ui.label("The worktree is clean. It will be removed without --force.");
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let can_delete = !needs_force || pending.force_confirmed;
                    if ui
                        .add_enabled(can_delete, egui::Button::new("Delete"))
                        .clicked()
                    {
                        confirmed = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancelled = true;
                    }
                });
            },
        );
        if modal_response.should_close() {
            cancelled = true;
        }

        if confirmed {
            let worktree_path = pending.worktree_path.clone();
            let force = pending.force_confirmed;
            self.pending_removal = None;
            let repository = repository.to_path_buf();
            self.spawn_task(move || TaskResult::OperationFinished {
                result: git_runner::remove_worktree(&repository, &worktree_path, force),
                repository,
            });
        } else if cancelled {
            self.pending_removal = None;
        }
    }

    fn draw_message_panel(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.strong("Messages");
            if ui.small_button("Clear").clicked() {
                self.messages.clear();
            }
        });
        egui::ScrollArea::vertical()
            .max_height(110.0)
            .auto_shrink([false, true])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for message in &self.messages {
                    let text = egui::RichText::new(&message.text).monospace();
                    if message.is_error {
                        ui.colored_label(ui.visuals().error_fg_color, text);
                    } else {
                        ui.label(text);
                    }
                }
            });
    }
}

fn badge(text: &str, color: egui::Color32) -> egui::RichText {
    egui::RichText::new(format!("[{text}]")).small().color(color)
}

impl eframe::App for OpenGitApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        while let Ok(task_result) = self.task_receiver.try_recv() {
            self.handle_task_result(task_result);
        }
        let context = ui.ctx().clone();
        self.trim_memory_when_idle(&context);
        let dialog_is_open = self.pending_checkout.is_some()
            || self.pending_removal.is_some()
            || self.create_dialog_open;
        if self.selected_changed_file.is_some()
            && !dialog_is_open
            && context.input(|input| input.key_pressed(egui::Key::Escape))
        {
            self.selected_changed_file = None;
            self.diff_text = None;
        }

        egui::Panel::bottom("message_panel")
            .resizable(false)
            .show(ui, |ui| self.draw_message_panel(ui));

        egui::Panel::top("toolbar_panel")
            .frame(
                egui::Frame::NONE
                    .fill(tone(ui.visuals().dark_mode, 0x1b1e23, 0xf5f6f8))
                    .inner_margin(0.0),
            )
            .show(ui, |ui| self.draw_toolbar(ui));

        if self.selected_repository_index.is_some() {
            egui::Panel::left("changes_panel")
                .resizable(true)
                .default_size(260.0)
                .size_range(140.0..=700.0)
                .show(ui, |ui| self.draw_changes_panel(ui));
        }

        egui::CentralPanel::default().show(ui, |ui| match self.selected_repository() {
            Some(_) if self.selected_changed_file.is_some() => self.draw_diff_view(ui),
            Some(repository) => {
                let _ = repository;
                self.draw_worktree_rows(ui);
            }
            None => {
                ui.add_space(24.0);
                ui.vertical_centered(|ui| {
                    ui.heading("No repository selected");
                    ui.weak("Open Current repository above and choose Add repository.");
                });
            }
        });

        if let Some(repository) = self.selected_repository() {
            self.draw_removal_dialog(&context, &repository);
            self.draw_checkout_dialog(&context, &repository);
            self.draw_create_dialog(&context, &repository);
        }
    }
}

/// Shortens a path from the left so the file name stays visible: `src/a/b/File.java`
/// becomes `.../b/File.java` (or `...ile.java` if even the name is too wide).
fn shorten_path_to_fit(ui: &egui::Ui, path: &str, maximum_width: f32) -> String {
    let font_id = egui::TextStyle::Button.resolve(ui.style());
    let measure = |text: &str| {
        ui.painter()
            .layout_no_wrap(text.to_string(), font_id.clone(), egui::Color32::WHITE)
            .size()
            .x
    };
    if measure(path) <= maximum_width {
        return path.to_string();
    }
    let components: Vec<&str> = path.split('/').collect();
    for kept in (1..components.len()).rev() {
        let candidate = format!("…/{}", components[components.len() - kept..].join("/"));
        if measure(&candidate) <= maximum_width {
            return candidate;
        }
    }
    let name: Vec<char> = components.last().copied().unwrap_or(path).chars().collect();
    for start in 0..name.len() {
        let candidate = format!("…{}", name[start..].iter().collect::<String>());
        if measure(&candidate) <= maximum_width {
            return candidate;
        }
    }
    "…".to_string()
}

/// A selectable, non-wrapping monospace label placed at an exact position and clipped to `clip`.
fn code_label(
    ui: &mut egui::Ui,
    position: egui::Pos2,
    width: f32,
    height: f32,
    clip: egui::Rect,
    text: &str,
    color: Option<egui::Color32>,
) {
    let rect = egui::Rect::from_min_size(position, egui::vec2(width, height));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    child.set_clip_rect(clip.intersect(ui.clip_rect()));
    let mut rich = egui::RichText::new(text).monospace();
    if let Some(color) = color {
        rich = rich.color(color);
    }
    child.add(egui::Label::new(rich).extend());
}

#[cfg(windows)]
fn trim_working_set() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut core::ffi::c_void;
        fn K32EmptyWorkingSet(process: *mut core::ffi::c_void) -> i32;
    }
    // SAFETY: both functions take/return plain handles and have no other preconditions.
    unsafe {
        K32EmptyWorkingSet(GetCurrentProcess());
    }
}

#[cfg(not(windows))]
fn trim_working_set() {}

fn tone(dark: bool, dark_hex: u32, light_hex: u32) -> egui::Color32 {
    let hex = if dark { dark_hex } else { light_hex };
    egui::Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn toolbar_caption(dark: bool, caption: &str, value: &str) -> egui::text::LayoutJob {
    use egui::text::{LayoutJob, TextFormat};
    let mut job = LayoutJob::default();
    job.append(
        caption,
        0.0,
        TextFormat {
            font_id: egui::FontId::proportional(10.0),
            color: tone(dark, 0x959da5, 0x6a737d),
            ..Default::default()
        },
    );
    job.append(
        &format!("\n{value}"),
        0.0,
        TextFormat {
            font_id: egui::FontId::proportional(14.0),
            color: tone(dark, 0xfafbfc, 0x24292e),
            ..Default::default()
        },
    );
    job
}

fn path_context_menu(ui: &mut egui::Ui, path: &Path, action: &mut Option<(PathAction, PathBuf)>) {
    reset_menu_style(ui);
    ui.set_min_width(180.0);
    let file_manager_name = if cfg!(target_os = "windows") {
        "Show in Explorer"
    } else if cfg!(target_os = "macos") {
        "Show in Finder"
    } else {
        "Show in file manager"
    };
    for (label, path_action) in [
        ("Open in editor", PathAction::OpenEditor),
        (file_manager_name, PathAction::OpenFolder),
        ("Copy path", PathAction::CopyPath),
    ] {
        if ui.button(label).clicked() {
            *action = Some((path_action, path.to_path_buf()));
            ui.close();
        }
    }
}

const NAVIGATION_BAR_HEIGHT: f32 = 48.0;

/// A 1 px vertical line between navigation bar segments.
fn navigation_divider(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(1.0, NAVIGATION_BAR_HEIGHT),
        egui::Sense::hover(),
    );
    let color = ui.visuals().widgets.noninteractive.bg_stroke.color;
    ui.painter().rect_filled(rect, 0.0, color);
}

/// Menus inherit the tight navigation bar spacing; give their content normal spacing back.
fn reset_menu_style(ui: &mut egui::Ui) {
    *ui.spacing_mut() = egui::Spacing::default();
    ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
    ui.spacing_mut().button_padding = egui::vec2(10.0, 5.0);
}

/// Sharp corners, flat buttons with 1 px hairlines.
fn flat_style(visuals: &mut egui::Visuals, line: egui::Color32, hover_fill: egui::Color32) {
    let square = egui::CornerRadius::ZERO;
    visuals.window_corner_radius = square;
    visuals.menu_corner_radius = square;
    visuals.window_stroke = egui::Stroke::new(1.0, line);
    let widgets = &mut visuals.widgets;
    for widget in [
        &mut widgets.noninteractive,
        &mut widgets.inactive,
        &mut widgets.hovered,
        &mut widgets.active,
        &mut widgets.open,
    ] {
        widget.corner_radius = square;
    }
    widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, line);
    widgets.inactive.weak_bg_fill = egui::Color32::TRANSPARENT;
    widgets.inactive.bg_fill = egui::Color32::TRANSPARENT;
    widgets.inactive.bg_stroke = egui::Stroke::new(1.0, line);
    for widget in [&mut widgets.hovered, &mut widgets.active, &mut widgets.open] {
        widget.weak_bg_fill = hover_fill;
        widget.bg_fill = hover_fill;
        widget.bg_stroke = egui::Stroke::new(1.0, line);
    }
}

fn dark_visuals() -> egui::Visuals {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = tone(true, 0x16181c, 0);
    visuals.window_fill = tone(true, 0x1e2126, 0);
    visuals.extreme_bg_color = tone(true, 0x101215, 0);
    visuals.faint_bg_color = tone(true, 0x1c1f24, 0);
    visuals.hyperlink_color = tone(true, 0x2188ff, 0);
    visuals.selection.bg_fill = tone(true, 0x2f5fb3, 0);
    flat_style(&mut visuals, tone(true, 0x30353c, 0), tone(true, 0x2a2f36, 0));
    visuals
}

fn light_visuals() -> egui::Visuals {
    let mut visuals = egui::Visuals::light();
    visuals.panel_fill = tone(false, 0, 0xffffff);
    visuals.window_fill = tone(false, 0, 0xffffff);
    visuals.extreme_bg_color = tone(false, 0, 0xffffff);
    visuals.faint_bg_color = tone(false, 0, 0xf6f8fa);
    visuals.hyperlink_color = tone(false, 0, 0x0366d6);
    visuals.selection.bg_fill = tone(false, 0, 0xcfe0fb);
    flat_style(&mut visuals, tone(false, 0, 0xd8dce2), tone(false, 0, 0xe9ecf1));
    visuals
}

/// The bundled egui fonts lack many Vietnamese letters. Add system fonts as fallbacks
/// (the first one found per family); if none exist, the default fonts stay as they are.
fn install_system_fallback_fonts(context: &egui::Context) {
    const PROPORTIONAL_CANDIDATES: &[&str] = &[
        "C:\\Windows\\Fonts\\segoeui.ttf",
        "C:\\Windows\\Fonts\\arial.ttf",
        "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        "/Library/Fonts/Arial Unicode.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/usr/share/fonts/noto/NotoSans-Regular.ttf",
    ];
    const MONOSPACE_CANDIDATES: &[&str] = &[
        "C:\\Windows\\Fonts\\consola.ttf",
        "C:\\Windows\\Fonts\\cour.ttf",
        "/System/Library/Fonts/Menlo.ttc",
        "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
        "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
    ];

    let mut fonts = egui::FontDefinitions::default();
    for unused_font in ["NotoEmoji-Regular", "emoji-icon-font"] {
        fonts.font_data.remove(unused_font);
        for family_fonts in fonts.families.values_mut() {
            family_fonts.retain(|name| name != unused_font);
        }
    }
    let families = [
        ("system_proportional", egui::FontFamily::Proportional, PROPORTIONAL_CANDIDATES),
        ("system_monospace", egui::FontFamily::Monospace, MONOSPACE_CANDIDATES),
    ];
    for (name, family, candidates) in families {
        let Some(bytes) = candidates.iter().find_map(|path| std::fs::read(path).ok()) else {
            continue;
        };
        fonts.font_data.insert(
            name.to_string(),
            std::sync::Arc::new(egui::FontData::from_owned(bytes)),
        );
        if let Some(family_fonts) = fonts.families.get_mut(&family) {
            family_fonts.push(name.to_string());
        }
    }
    context.set_fonts(fonts);
}
