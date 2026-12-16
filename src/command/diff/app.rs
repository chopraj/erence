use std::collections::VecDeque;
use std::io::{self, IsTerminal, Write};
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
        KeyboardEnhancementFlags, MouseEventKind, PopKeyboardEnhancementFlags,
        PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::prelude::*;

/// Keep terminal escape sequences out of redirected stdout by using /dev/tty.
fn open_tui_writer() -> io::Result<Box<dyn Write + Send>> {
    if io::stdout().is_terminal() {
        return Ok(Box::new(io::stdout()));
    }
    #[cfg(unix)]
    {
        if let Ok(f) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
        {
            return Ok(Box::new(f));
        }
    }
    Ok(Box::new(io::stdout()))
}

use super::annotation::{AnnotationEditor, AnnotationEditorResult};
use super::checkpoint::Checkpoint;
use super::compare::ComparePicker;
use super::coordinates::{extract_selected_text, PanelLayout};
use super::git::{
    get_current_branch, load_file_diffs, load_pr_file_diffs, load_single_commit_diffs,
};
use super::highlight;
use super::keymap::{self, Action, Key};
use super::mobile::{self, Choice, Explorer};
use super::render::{
    render_diff, render_empty_state, truncate_path, FilePickerItem, Modal, ModalContent,
    ModalFileStatus, ModalResult,
};
use super::review::Review;
use super::{rex, rex_resume};
use super::state::{adjust_scroll_for_hunk, adjust_scroll_to_line, AppState};
use super::theme;
use super::types::{
    sidebar_width, ChangeType, CursorPosition, DiffLayout, DiffPanelFocus, FileStatus,
    FocusedPanel, SelectionMode, SidebarItem,
};
use super::watcher::{setup_watcher, WatchEvent};
use super::{
    fetch_viewed_files, mark_file_as_viewed_async, unmark_file_as_viewed_async, DiffOptions, PrInfo,
};
use spinoff::{spinners, Color, Spinner};

use crate::commit_reference::CommitReference;
use crate::vcs::{StackedCommitInfo, VcsBackend};

/// Navigate to a different commit in stacked mode.
/// Returns true if navigation was successful.
fn navigate_stacked_commit(
    state: &mut AppState,
    review: &mut Review,
    new_index: usize,
    options: &DiffOptions,
    backend: &dyn VcsBackend,
) -> bool {
    if new_index >= state.stacked_commits.len() {
        return false;
    }
    review.capture(state);
    state.current_commit_index = new_index;
    if let Some(commit) = state.stacked_commits.get(new_index) {
        let file_diffs = load_single_commit_diffs(&commit.commit_id, &options.file, backend);
        state.reload(file_diffs, None);
        if !state.file_diffs.is_empty() {
            state.select_file(state.current_file);
        }
        review.restore(state, None);
        true
    } else {
        false
    }
}

/// Adjust sidebar scroll to ensure the selected item is visible.
fn ensure_sidebar_visible(state: &mut AppState, visible_height: usize) {
    if state.sidebar_selected >= state.sidebar_scroll + visible_height {
        state.sidebar_scroll = state.sidebar_selected.saturating_sub(visible_height) + 1;
    } else if state.sidebar_selected < state.sidebar_scroll {
        state.sidebar_scroll = state.sidebar_selected;
    }
}

fn scroll_to_hunk(state: &AppState, row: usize, height: usize, max: usize) -> u16 {
    if state.settings.mobile {
        row.saturating_sub(2).min(u16::MAX as usize) as u16
    } else {
        adjust_scroll_for_hunk(row, state.scroll, height, max)
    }
}

fn panel_layout(state: &AppState, width: u16) -> PanelLayout {
    let layout = state
        .file_diffs
        .get(state.current_file)
        .map_or(state.diff_layout, |file| state.diff_layout.for_file(file));
    let mut panel = PanelLayout::calculate(
        width,
        if state.show_sidebar {
            sidebar_width(width)
        } else {
            0
        },
        state.show_sidebar,
        layout,
    );
    let digits = state.settings.number_width(state.side_by_side_ref().len());
    panel.gutter_width = digits as u16 + 1 + u16::from(layout == DiffLayout::Unified);
    panel
}

/// Compute the largest horizontal scroll offset that still keeps content
/// in view for the current file. Walks `side_by_side` for the longest line
/// on each side and compares against the panel widths from `PanelLayout`.
fn max_h_scroll(state: &mut AppState, term_width: u16) -> u16 {
    if state.settings.wrap {
        return 0;
    }
    if state.file_diffs.is_empty() {
        return 0;
    }
    let diff = &state.file_diffs[state.current_file];
    if diff.is_binary {
        return 0;
    }

    let sidebar_width = if state.show_sidebar {
        sidebar_width(term_width)
    } else {
        0
    };
    let effective_layout = state.diff_layout.for_file(diff);
    let layout = PanelLayout::calculate(
        term_width,
        sidebar_width,
        state.show_sidebar,
        effective_layout,
    );

    state.ensure_cache();
    let sbs = state.side_by_side_ref();
    let mut max_old = 0usize;
    let mut max_new = 0usize;
    for line in sbs {
        if let Some((_, text)) = &line.old_line {
            max_old = max_old.max(text.chars().count());
        }
        if let Some((_, text)) = &line.new_line {
            max_new = max_new.max(text.chars().count());
        }
    }

    // Per-row overhead before the text: focus indicator (1 col) + line-number
    // gutter (5 cols). The new panel drops its indicator when it's rendered
    // alongside the old panel.
    let old_overhead = layout.content_x_offset(DiffPanelFocus::Old) as usize;
    let new_overhead = layout.content_x_offset(DiffPanelFocus::New) as usize;

    let old_overflow = if layout.old_panel_width > 0 {
        (max_old + old_overhead).saturating_sub(layout.old_panel_width as usize)
    } else {
        0
    };
    let new_overflow = if layout.new_panel_width > 0 {
        (max_new + new_overhead).saturating_sub(layout.new_panel_width as usize)
    } else {
        0
    };

    old_overflow.max(new_overflow).min(u16::MAX as usize) as u16
}

/// Clamp `state.h_scroll` against the rightmost meaningful offset for the
/// current file and terminal width.
fn clamp_h_scroll(state: &mut AppState, term_width: u16) {
    let max = max_h_scroll(state, term_width);
    if state.h_scroll > max {
        state.h_scroll = max;
    }
}

/// Largest sidebar horizontal scroll offset that keeps a file/directory entry
/// in view. Computed from the longest visible label minus the sidebar's inner
/// content width.
fn max_sidebar_h_scroll(state: &AppState, term_width: u16) -> u16 {
    if !state.show_sidebar {
        return 0;
    }
    let sidebar_width = sidebar_width(term_width) as usize;
    // Sidebar uses Borders::TOP | LEFT | BOTTOM (the right edge is shared
    // with the diff panel's left border), so only the left border eats width.
    let inner_width = sidebar_width.saturating_sub(1);

    let mut max_label = 0usize;
    for item in &state.sidebar_items {
        let len = match item {
            SidebarItem::Directory { name, depth, .. } => {
                depth * 2 + 2 + 1 + 1 + name.chars().count()
            }
            SidebarItem::File { name, depth, .. } => depth * 2 + 2 + 1 + 1 + name.chars().count(),
        };
        max_label = max_label.max(len);
    }
    max_label.saturating_sub(inner_width).min(u16::MAX as usize) as u16
}

/// Clamp `state.sidebar_h_scroll` against the rightmost meaningful offset.
fn clamp_sidebar_h_scroll(state: &mut AppState, term_width: u16) {
    let max = max_sidebar_h_scroll(state, term_width);
    if state.sidebar_h_scroll > max {
        state.sidebar_h_scroll = max;
    }
}

/// Find the side_by_side array index for a given file line number on a specific panel.
fn find_sbs_index_for_line(
    side_by_side: &[super::types::DiffLine],
    panel: DiffPanelFocus,
    line_num: usize,
) -> Option<usize> {
    side_by_side
        .iter()
        .position(|dl| dl.line_number(panel) == Some(line_num))
}

/// Format an annotation for display in the annotations list.
fn format_annotation_preview(annotation: &super::state::Annotation) -> String {
    let preview = annotation.content.lines().next().unwrap_or("");
    let preview = if preview.chars().count() > 40 {
        format!("{}...", preview.chars().take(40).collect::<String>())
    } else {
        preview.to_string()
    };
    let truncated_filename = truncate_path(&annotation.filename, 30);
    let line_display = annotation.line_range_display();
    let label = if annotation.outdated {
        "outdated"
    } else {
        annotation.target_label()
    };
    if line_display.is_empty() {
        format!(
            "{} [{}] | {} | {}",
            truncated_filename,
            label,
            preview,
            annotation.format_time()
        )
    } else {
        format!(
            "{}:{} [{}] | {} | {}",
            truncated_filename,
            line_display,
            label,
            preview,
            annotation.format_time()
        )
    }
}

pub fn run_app_with_pr(
    options: DiffOptions,
    pr_info: PrInfo,
    backend: &dyn VcsBackend,
) -> io::Result<()> {
    match load_pr_file_diffs(&pr_info) {
        Ok(file_diffs) => run_app_internal(options, Some(pr_info), file_diffs, None, backend),
        Err(e) => Err(io::Error::other(e)),
    }
}

pub fn run_app(
    options: DiffOptions,
    pr_info: Option<PrInfo>,
    backend: &dyn VcsBackend,
) -> io::Result<()> {
    let file_diffs = load_file_diffs(&options, backend);
    run_app_internal(options, pr_info, file_diffs, None, backend)
}

pub fn run_app_stacked(
    options: DiffOptions,
    commits: Vec<StackedCommitInfo>,
    backend: &dyn VcsBackend,
) -> io::Result<()> {
    // Load the first commit's diff
    let first_commit = &commits[0];
    let file_diffs = load_single_commit_diffs(&first_commit.commit_id, &options.file, backend);
    run_app_internal(options, None, file_diffs, Some(commits), backend)
}

/// Sync viewed files from GitHub to local state
fn sync_viewed_files_from_github(pr_info: &PrInfo, state: &mut AppState) {
    if let Ok(viewed_paths) = fetch_viewed_files(pr_info) {
        state.viewed_files.clear();
        state.hidden_viewed = state.hidden_files.iter()
            .filter(|file| viewed_paths.contains(&file.filename))
            .map(|file| file.filename.clone())
            .collect();
        for (idx, diff) in state.file_diffs.iter().enumerate() {
            if viewed_paths.contains(&diff.filename) {
                state.viewed_files.insert(idx);
            }
        }
    }
}

/// The diff reference that heads an annotation export.
fn diff_reference(options: &DiffOptions, pr_info: Option<&PrInfo>) -> Option<String> {
    if let Some(pr) = pr_info {
        Some(format!(
            "PR #{} ({}...{})",
            pr.number, pr.base_ref, pr.head_ref
        ))
    } else if options.staged {
        Some("staged".to_string())
    } else if options.unstaged {
        Some("unstaged".to_string())
    } else {
        options.reference.as_ref().map(|r| match r {
            CommitReference::Single(s) => s.clone(),
            CommitReference::Range { from, to } => format!("{}..{}", from, to),
            CommitReference::TripleDots { from, to } => format!("{}...{}", from, to),
            CommitReference::RangeToWorkingTree { from } => format!("{}..-", from),
            CommitReference::MergeBaseToWorkingTree { from } => format!("{}...-", from),
        })
    }
}

/// Says what the viewer compares, for the footer and the empty state.
fn comparison_label(
    options: &DiffOptions,
    diff_reference: Option<&str>,
    backend: &dyn VcsBackend,
) -> String {
    let local_changes = if options.staged {
        "staged"
    } else if options.unstaged {
        "unstaged"
    } else if let Some(CommitReference::MergeBaseToWorkingTree { from }) = &options.reference {
        return format!("{}...{} + uncommitted", from, get_current_branch(backend));
    } else if let Some(reference) = diff_reference {
        return reference.to_string();
    } else {
        "uncommitted"
    };
    format!("{} · {}", get_current_branch(backend), local_changes)
}

/// Copies all review comments to the clipboard as Markdown.
fn copy_annotations(state: &mut AppState, comparison: &str) {
    let count = state.annotations.len();
    if count == 0 {
        let annotate = keymap::get()
            .primary_label(Action::Annotate)
            .unwrap_or_else(|| "unbound".to_string());
        state.set_notice(format!("No comments to copy. Press {} to add one.", annotate));
        return;
    }
    let text = state.format_annotations_for_export(comparison);
    let copied = rex::copy(&text);
    state.set_notice(match copied {
        Ok(()) => {
            let noun = if count == 1 { "comment" } else { "comments" };
            format!("Copied {} {} to the clipboard", count, noun)
        }
        Err(e) => format!("Could not copy: {}", e),
    });
}

fn export_to_client(state: &mut AppState, comparison: &str) {
    if !rex::enabled() {
        state.set_notice("Client export requires Rex. Use the annotations menu to save locally.");
    } else if state.annotations.is_empty() {
        state.set_notice("No review comments to export");
    } else {
        let text = state.format_annotations_for_export(comparison);
        state.set_notice(match rex::export(&text) {
            Ok(()) => "Exported erence-review.md".to_string(),
            Err(error) => format!("Client export failed: {error}"),
        });
    }
}

fn run_app_internal(
    mut options: DiffOptions,
    pr_info: Option<PrInfo>,
    file_diffs: Vec<super::types::FileDiff>,
    stacked_commits: Option<Vec<StackedCommitInfo>>,
    backend: &dyn VcsBackend,
) -> io::Result<()> {
    theme::init(options.theme.as_deref());
    highlight::init();

    // Initialize state before TUI so we can sync viewed files
    let mut state = AppState::new(file_diffs, options.focus.as_deref());
    state.set_vcs_name(backend.name());

    // Set diff reference for annotation export context
    state.set_diff_reference(diff_reference(&options, pr_info.as_ref()));

    // Initialize stacked mode if commits were provided
    if let Some(commits) = stacked_commits {
        state.init_stacked_mode(commits);
    }

    let mut review_path = Review::path(&options, pr_info.as_ref(), backend);
    let mut review = Review::open(review_path.clone(), &mut state);
    if let Some(index) = review.active_commit(&state) {
        if index != state.current_commit_index {
            state.current_commit_index = index;
            let id = &state.stacked_commits[index].commit_id;
            state.reload(load_single_commit_diffs(id, &options.file, backend), None);
        }
    }
    if let Ok((width, _)) = crossterm::terminal::size() {
        state.configure_layout(width, &options);
    }
    review.restore(&mut state, options.focus.as_deref());

    // Load viewed files from GitHub on startup in PR mode (before TUI starts)
    if let Some(ref pr) = pr_info {
        let mut spinner = Spinner::new(
            spinners::Dots,
            format!("Syncing viewed status for {} files", state.file_diffs.len()),
            Color::Cyan,
        );
        sync_viewed_files_from_github(pr, &mut state);
        let viewed_count = state.viewed_files.len();
        spinner.success(&format!("{} files marked as viewed", viewed_count));
    }

    // Now enter TUI mode. Use /dev/tty when stdout is captured so the
    // alternate-screen escapes go to the real terminal, not the pipe.
    enable_raw_mode()?;
    let mut tui_writer = open_tui_writer()?;
    execute!(tui_writer, EnterAlternateScreen, EnableMouseCapture)?;
    // Opt into the kitty keyboard protocol so terminals that support it
    // (iTerm2 ≥3.5, kitty, wezterm, alacritty) deliver disambiguated key
    // events — Shift+Enter as KeyCode::Enter+SHIFT, etc. Older terminals
    // ignore this sequence silently, so we tolerate failure.
    let _ = execute!(
        tui_writer,
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    );

    let mut terminal = Terminal::new(CrosstermBackend::new(tui_writer))?;

    state.watching = options.watch && pr_info.is_none();
    let (mut _watch_handle, mut watch_rx) = if state.watching && pr_info.is_none() {
        if let Some((handle, rx)) = setup_watcher() {
            (Some(handle), Some(rx))
        } else {
            state.watching = false;
            (None, None)
        }
    } else {
        (None, None)
    };

    let mut active_modal: Option<Modal> = options
        .pick
        .then(|| Modal::compare_picker(ComparePicker::new(backend)));
    let mut annotation_editor: Option<AnnotationEditor> = None;
    let mut explorer: Option<Explorer> = None;
    let mut changes_only = true;
    let mut pending_watch_event: Option<WatchEvent> = None;
    let mut pending_events: VecDeque<Event> = VecDeque::new();
    let desktop_keys = keymap::get();
    let mobile_keys = desktop_keys.for_mobile();
    let mut pending_keys: Vec<Key> = Vec::new();

    let mut checkpoint = Checkpoint::default();
    let mut activity = rex::Activity::default();
    let mut register_resume = true;
    let mut last_size = None;
    let mut last_input: Option<Instant> = None;
    'main: loop {
        if last_input.is_some_and(|at| at.elapsed() >= Duration::from_secs(1)) {
            if let Err(error) = review.save(checkpoint.ordinary(&mut state)) {
                state.set_notice(format!("Could not save review: {error}"));
            }
            last_input = None;
        }
        if let Some(ref rx) = watch_rx {
            match rx.try_recv() {
                Ok(event) => {
                    state.needs_reload = true;
                    pending_watch_event = Some(event);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {}
            }
        }

        // Keep the editor attached to the source that was visible when it opened.
        if state.needs_reload
            && annotation_editor.is_none()
            && active_modal.is_none()
            && explorer.is_none()
        {
            let file_diffs = if let Some(ref pr) = pr_info {
                // In PR mode, reload from GitHub
                match load_pr_file_diffs(pr) {
                    Ok(diffs) => diffs,
                    Err(e) => {
                        rex::failed();
                        state.set_notice(format!("Could not refresh PR: {e}"));
                        state.needs_reload = false;
                        continue;
                    }
                }
            } else if let Some(commit) = state.current_commit() {
                load_single_commit_diffs(&commit.commit_id, &options.file, backend)
            } else {
                load_file_diffs(&options, backend)
            };

            // Pass changed files to reload so it can unmark them from viewed
            let changed_files = pending_watch_event.take().map(|e| e.changed_files);
            let path = Review::path(&options, pr_info.as_ref(), backend);
            if path != review_path {
                if let Err(error) = review.save(checkpoint.ordinary(&mut state)) {
                    state.needs_reload = false;
                    state.set_notice(format!("Could not save review: {error}"));
                    continue;
                }
                activity = rex::Activity::default();
                checkpoint.reset(&mut state);
                review_path = path;
                state.reload(file_diffs, None);
                review = Review::open(review_path.clone(), &mut state);
                review.restore(&mut state, None);
                last_size = None;
            } else {
                let viewed = state.viewed_files.len();
                let was_delta = checkpoint.active();
                let updated = checkpoint.reload(
                    &mut state,
                    file_diffs,
                    changed_files.as_ref(),
                    &options,
                    backend,
                );
                if was_delta == checkpoint.active() && pr_info.is_none() {
                    activity.changed(viewed, &state, updated && changed_files.is_some());
                }
            }

            // Re-sync viewed files from GitHub in PR mode
            if let Some(ref pr) = pr_info {
                sync_viewed_files_from_github(pr, &mut state);
                activity = rex::Activity::default();
            }
        }

        if register_resume {
            if let Err(e) =
                rex_resume::register(&options, pr_info.as_ref(), state.watching, backend.name())
            {
                rex_resume::clear();
                state.set_notice(format!("Rex resume unavailable: {e}"));
            }
            register_resume = false;
        }
        activity.update(&state, &checkpoint);
        let size = terminal.size()?;
        state.configure_layout(size.width, &options);
        let keymap = if state.settings.mobile {
            &mobile_keys
        } else {
            desktop_keys
        };
        let dimensions = (size, state.show_sidebar, state.diff_layout);
        if last_size != Some(dimensions) {
            state.wrap_offset = 0;
            ensure_sidebar_visible(&mut state, size.height.saturating_sub(5).max(1) as usize);
            clamp_h_scroll(&mut state, size.width);
            clamp_sidebar_h_scroll(&mut state, size.width);
            last_size = Some(dimensions);
        }
        let supports_checkpoint = pr_info.is_none()
            && !state.stacked_mode
            && matches!(
                options.reference,
                None | Some(
                    CommitReference::RangeToWorkingTree { .. }
                        | CommitReference::MergeBaseToWorkingTree { .. }
                )
            );
        let comparison = comparison_label(&options, state.diff_reference.as_deref(), backend);
        let checkpoint_label = checkpoint.active().then(|| {
            keymap.primary_label(Action::ToggleCheckpoint).map_or_else(
                || "Since checkpoint".to_owned(),
                |key| format!("Since checkpoint · {key} all"),
            )
        });
        let commit_ref = checkpoint_label.as_deref().unwrap_or(&comparison);
        if let Some(files) = &mut explorer {
            terminal.draw(|frame| files.render(frame, &state))?;
        } else if state.file_diffs.is_empty() {
            let mut hints = Vec::new();
            if let Some(notice) = state.notice() {
                hints.push(notice.to_string());
            }
            if let (n @ 1.., Some(key)) = (
                state.hidden_files.len(),
                keymap.primary_label(Action::ToggleHidden),
            ) {
                let (noun, pronoun) = if n == 1 { ("file is", "it") } else { ("files are", "them") };
                hints.push(format!("{} {} hidden. Press {} to show {}.", n, noun, key, pronoun));
            }
            if pr_info.is_none() && !state.stacked_mode {
                if let Some(key) = keymap.primary_label(Action::Compare) {
                    hints.push(format!("Press {} to choose what to compare.", key));
                }
            }
            terminal.draw(|frame| {
                render_empty_state(frame, state.watching, commit_ref, &hints);
                if let Some(ref modal) = active_modal {
                    modal.render(frame);
                }
            })?;
        } else {
            // Use cached side_by_side (avoids recomputing diff every frame during drag etc.)
            state.update_search_matches();
            state.prepare_folds(changes_only);
            let context_key = keymap.primary_label(Action::ToggleContext);
            // Ensure highlighters are cached (only recomputed when file changes)
            state.get_highlighters();
            let diff = &state.file_diffs[state.current_file];
            let side_by_side = state.side_by_side_ref();
            let hunks = state.hunks_ref();
            let (old_hl, new_hl) = state.highlighters_ref().unwrap();
            let hunk_count = hunks.len();
            let empty_viewed_hunks: std::collections::HashSet<usize> =
                std::collections::HashSet::new();
            let viewed_hunks_for_file = state
                .viewed_hunks
                .get(&diff.filename)
                .unwrap_or(&empty_viewed_hunks);
            let row_offset = std::cell::Cell::new(0usize);
            let gaps_cell = std::cell::RefCell::new(Vec::new());
            let rects_cell = std::cell::RefCell::new(Vec::new());
            let editor_rect_cell: std::cell::Cell<Option<ratatui::layout::Rect>> = std::cell::Cell::new(None);
            terminal.draw(|frame| {
                let (offset, gaps, rects, er) = render_diff(
                    frame,
                    diff,
                    &state.file_diffs,
                    &state.cached_trees,
                    &state.sidebar_items,
                    &state.sidebar_visible,
                    &state.collapsed_dirs,
                    state.current_file,
                    state.scroll,
                    if state.settings.wrap {
                        0
                    } else {
                        state.h_scroll
                    },
                    state.watching,
                    state.show_sidebar,
                    state.focused_panel,
                    state.sidebar_selected,
                    state.sidebar_scroll,
                    state.sidebar_h_scroll,
                    &state.viewed_files,
                    &state.settings,
                    hunk_count,
                    state.diff_layout,
                    &state.search_state,
                    commit_ref,
                    pr_info.as_ref(),
                    state.focused_hunk,
                    hunks,
                    state.stacked_mode,
                    state.current_commit(),
                    state.current_commit_index,
                    state.stacked_commits.len(),
                    side_by_side,
                    &state.folds,
                    state.wrap_offset,
                    context_key.as_deref(),
                    state.vcs_name,
                    &state.annotations,
                    &state.selection,
                    old_hl,
                    new_hl,
                    viewed_hunks_for_file,
                    state.total_added,
                    state.total_removed,
                    annotation_editor.as_ref(),
                    state.hidden_files.len(),
                    state.notice(),
                );
                row_offset.set(offset);
                *rects_cell.borrow_mut() = rects;
                editor_rect_cell.set(er);

                // Selection action tooltip (shown after drag completes)
                if state.show_selection_tooltip
                    && state.selection.is_active()
                    && !state.is_dragging
                    && annotation_editor.is_none()
                    && active_modal.is_none()
                {
                    let t = theme::get();
                    let term = frame.area();
                    let header_h: u16 = if state.stacked_mode { 1 } else { 0 };
                    let layout = panel_layout(&state, term.width);

                    let sel = &state.selection;
                    let (_, sel_end) = sel.normalized_range();
                    let scroll_usize = state.scroll as usize;

                    if sel_end.line >= scroll_usize {
                        let content_y =
                            state.folds.index(sel_end.line) - state.folds.index(scroll_usize);

                        // Account for annotation overlay gaps
                        let mut cum_gaps: u16 = 0;
                        for &(after_line, gap_h) in &gaps {
                            if after_line < content_y {
                                cum_gaps += gap_h as u16;
                            }
                        }

                        // Position below the selection end
                        let screen_y =
                            header_h + 1 + offset as u16 + content_y as u16 + cum_gaps + 1;

                        let (panel_x, panel_w) = match sel.panel {
                            DiffPanelFocus::Old => (layout.old_panel_x, layout.old_panel_width),
                            DiffPanelFocus::New => (layout.new_panel_x, layout.new_panel_width),
                            _ => (0, 0),
                        };

                        if panel_w > 0 && screen_y < term.height.saturating_sub(1) {
                            let tip_w: u16 = 27;
                            let tip_h: u16 = 1;

                            let cx = layout.content_x_offset(sel.panel);
                            let tip_x =
                                (panel_x + cx).min(panel_x + panel_w.saturating_sub(tip_w + 1));

                            let tip_area = Rect::new(tip_x, screen_y, tip_w.min(panel_w), tip_h);

                            let bg = t.ui.footer_branch_bg;
                            let key_style = Style::default().fg(t.ui.text_primary).bg(bg).bold();
                            let desc_style = Style::default().fg(t.ui.text_muted).bg(bg);
                            let tip_line = Line::from(vec![
                                Span::styled(" i", key_style),
                                Span::styled(" annotate ", desc_style),
                                Span::styled("y", key_style),
                                Span::styled(" copy ", desc_style),
                                Span::styled("esc", key_style),
                                Span::styled("   ", desc_style),
                            ]);

                            frame.render_widget(ratatui::widgets::Clear, tip_area);
                            frame.render_widget(
                                ratatui::widgets::Paragraph::new(tip_line)
                                    .style(Style::default().bg(bg)),
                                tip_area,
                            );
                        }
                    }
                }

                *gaps_cell.borrow_mut() = gaps;
                // Editor is rendered inline by render_diff above; only the modal
                // (annotations list, file picker, etc.) sits on top of everything.
                if let Some(ref modal) = active_modal {
                    modal.render(frame);
                }
            })?;
            state.content_row_offset = row_offset.get();
            state.annotation_overlay_gaps = gaps_cell.into_inner();
            state.annotation_rects = rects_cell.into_inner();
            state.editor_rect = editor_rect_cell.get();
        }

        // Poll for new events if no pending events
        if pending_events.is_empty() && event::poll(Duration::from_millis(100))? {
            pending_events.push_back(event::read()?);
        }

        // Process all pending events
        while let Some(current_event) = pending_events.pop_front() {
            if matches!(current_event, Event::Key(_))
                || matches!(current_event, Event::Mouse(m) if m.kind != MouseEventKind::Moved)
            {
                activity.acknowledge();
                last_input = Some(Instant::now());
            }
            if let Some(files) = &mut explorer {
                if matches!(current_event, Event::Key(_) | Event::Mouse(_)) {
                    let area = Rect::new(0, 0, size.width, size.height);
                    match files.handle(current_event, area, &state) {
                        Some(Choice::File(file)) => {
                            state.reveal_file(file);
                            if file != state.current_file {
                                state.select_file(file);
                            }
                            last_size = None;
                            explorer = None;
                        }
                        Some(Choice::Close) => explorer = None,
                        None => {}
                    }
                    continue;
                }
            }
            let footer_height = if state.settings.mobile {
                mobile::footer_height(size.height)
            } else {
                1
            };
            let visible_height = size.height.saturating_sub(footer_height + 1) as usize;
            let tapped = match current_event {
                Event::Mouse(mouse)
                    if state.settings.mobile
                        && !state.file_diffs.is_empty()
                        && active_modal.is_none()
                        && annotation_editor.is_none()
                        && !state.search_state.is_active()
                        && mouse.kind
                            == MouseEventKind::Down(crossterm::event::MouseButton::Left) =>
                {
                    let file = &state.file_diffs[state.current_file];
                    if mouse.row == u16::from(state.stacked_mode)
                        && state.diff_layout.for_file(file) == DiffLayout::Unified
                        && !file.is_binary
                        && !state.search_state.has_query()
                    {
                        Some(Action::ToggleContext)
                    } else {
                        mobile::navigation_action(
                            Rect::new(0, 0, size.width, size.height),
                            Position::new(mouse.column, mouse.row),
                        )
                    }
                }
                _ => None,
            };
            let bottom_padding = 5;
            let max_scroll = if !state.file_diffs.is_empty() {
                let total_lines = state.total_lines();
                if state.settings.mobile {
                    // A short file can fill many screens once lines wrap.
                    total_lines.saturating_sub(1)
                } else {
                    total_lines.saturating_sub(visible_height.saturating_sub(bottom_padding))
                }
            } else {
                0
            };

            match current_event {
                // Rex sends explicit focus reports when it minimizes or raises
                // this overlay. Do not enable focus reporting on ordinary panes.
                Event::FocusLost if options.rex_overlay && supports_checkpoint => {
                    if !checkpoint.manual()
                        && annotation_editor.is_none()
                        && active_modal.is_none()
                        && explorer.is_none()
                    {
                        checkpoint.capture(&mut state, backend, false);
                    }
                    checkpoint.away = true;
                }
                Event::FocusGained if options.rex_overlay && checkpoint.away => {
                    activity.acknowledge();
                    checkpoint.away = false;
                    if checkpoint.available()
                        && annotation_editor.is_none()
                        && active_modal.is_none()
                        && explorer.is_none()
                    {
                        checkpoint.show(&mut state);
                    } else {
                        state.needs_reload = true;
                    }
                }
                Event::Key(key)
                    if key.kind == KeyEventKind::Press && state.search_state.is_active() =>
                {
                    match key.code {
                        KeyCode::Esc => {
                            state.search_state.cancel();
                            state.mark_search_dirty();
                        }
                        KeyCode::Enter => {
                            state.search_state.confirm();
                            if state.search_state.has_query() {
                                if let Some(line) = state
                                    .search_state
                                    .jump_to_first_match(state.scroll as usize)
                                {
                                    state.scroll_to(line.saturating_sub(5) as u16);
                                }
                            }
                        }
                        // Word-erase: opt+backspace (macOS) / ctrl+w (readline).
                        // Listed BEFORE plain Backspace so the modified variant
                        // matches first.
                        KeyCode::Backspace if key.modifiers.contains(KeyModifiers::ALT) => {
                            state.search_state.erase_word();
                            state.mark_search_dirty();
                        }
                        KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            state.search_state.erase_word();
                            state.mark_search_dirty();
                        }
                        KeyCode::Backspace => {
                            state.search_state.pop_char();
                            state.mark_search_dirty();
                        }
                        // Exclude modified char keys so combos like opt+letter
                        // don't insert the letter into the query.
                        KeyCode::Char(c)
                            if !key.modifiers.contains(KeyModifiers::ALT)
                                && !key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            state.search_state.push_char(c);
                            state.mark_search_dirty();
                        }
                        _ => {}
                    }
                }
                Event::Key(key)
                    if key.kind == KeyEventKind::Press
                        && annotation_editor.is_some()
                        && active_modal.is_none() =>
                {
                    if let Some(editor) = annotation_editor.as_mut() {
                        match editor.handle_input(key) {
                            AnnotationEditorResult::Continue => {}
                            AnnotationEditorResult::Save => {
                                let content = editor.content();
                                if let Some(id) = editor.id {
                                    // Editing existing annotation
                                    state.update_annotation(id, content);
                                } else {
                                    // New annotation
                                    state.add_annotation(
                                        editor.filename.clone(),
                                        editor.target.clone(),
                                        content,
                                        editor.created_at(),
                                    );
                                }
                                annotation_editor = None;
                            }
                            AnnotationEditorResult::Delete => {
                                if let Some(id) = editor.id {
                                    state.remove_annotation(id);
                                }
                                annotation_editor = None;
                            }
                            AnnotationEditorResult::Cancel => {
                                annotation_editor = None;
                            }
                        }
                    }
                }
                Event::Key(key) if key.kind == KeyEventKind::Press && active_modal.is_some() => {
                    if let Some(ref mut modal) = active_modal {
                        let term_height = terminal.size()?.height;
                        if let Some(result) = modal.handle_input(key, term_height) {
                            match result {
                                ModalResult::FileSelected(file_index) => {
                                    state.reveal_file(file_index);
                                    state.select_file(file_index);
                                    if let Some(idx) =
                                        state.sidebar_visible_index_for_file(state.current_file)
                                    {
                                        state.sidebar_selected = idx;
                                        let visible_height =
                                            terminal.size()?.height.saturating_sub(5) as usize;
                                        ensure_sidebar_visible(&mut state, visible_height);
                                    }
                                    active_modal = None;
                                }
                                ModalResult::AnnotationJump { annotation_id } => {
                                    if let Some(ann) = state.get_annotation_by_id(annotation_id) {
                                        let filename = ann.filename.clone();
                                        let target = ann.target.clone();
                                        // Find and switch to the file
                                        if let Some(file_index) = state
                                            .file_diffs
                                            .iter()
                                            .position(|f| f.filename == filename)
                                        {
                                            state.select_file(file_index);
                                            // Scroll to annotation's line range
                                            if let super::state::AnnotationTarget::LineRange {
                                                panel,
                                                start_line,
                                                ..
                                            } = &target
                                            {
                                                state.ensure_cache();
                                                let sbs = state.side_by_side_ref();
                                                // Find the side_by_side index for start_line
                                                if let Some(sbs_idx) = find_sbs_index_for_line(
                                                    sbs,
                                                    *panel,
                                                    *start_line,
                                                ) {
                                                    let row = if state.settings.mobile {
                                                        sbs_idx.saturating_sub(2) as u16
                                                    } else {
                                                        adjust_scroll_to_line(
                                                            sbs_idx,
                                                            state.scroll,
                                                            visible_height,
                                                            max_scroll,
                                                        )
                                                    };
                                                    state.scroll_to(row);
                                                }
                                            }
                                        }
                                    }
                                    active_modal = None;
                                }
                                ModalResult::AnnotationEdit { annotation_id } => {
                                    if let Some(ann) = state.get_annotation_by_id(annotation_id) {
                                        if ann.outdated {
                                            active_modal = Some(Modal::info("Outdated comment", "The original lines changed. Add a new comment on the current code."));
                                            continue;
                                        }
                                        let editor = AnnotationEditor::new(
                                            ann.filename.clone(),
                                            ann.target.clone(),
                                        )
                                        .with_existing(ann.id, &ann.content, ann.created_at);
                                        // Jump to the file
                                        let filename = ann.filename.clone();
                                        if let Some(file_index) = state
                                            .file_diffs
                                            .iter()
                                            .position(|f| f.filename == filename)
                                        {
                                            state.select_file(file_index);
                                        }
                                        annotation_editor = Some(editor);
                                    }
                                    active_modal = None;
                                }
                                ModalResult::AnnotationDelete { annotation_id } => {
                                    state.remove_annotation(annotation_id);
                                    // Refresh the modal if there are still annotations
                                    if !state.annotations.is_empty() {
                                        let mut sorted_annotations = state.annotations.clone();
                                        sorted_annotations.sort_by_key(|a| a.created_at);
                                        let items: Vec<String> = sorted_annotations
                                            .iter()
                                            .map(format_annotation_preview)
                                            .collect();
                                        active_modal = Some(Modal::annotations(
                                            "Annotations",
                                            items,
                                            sorted_annotations,
                                        ));
                                    } else {
                                        active_modal = None;
                                    }
                                }
                                ModalResult::AnnotationSendToClient => {
                                    export_to_client(&mut state, &comparison);
                                    active_modal = None;
                                }
                                ModalResult::AnnotationCopyAll => {
                                    copy_annotations(&mut state, &comparison);
                                    active_modal = None;
                                }
                                ModalResult::AnnotationDeleteAll => {
                                    let question = match state.annotations.len() {
                                        1 => "Delete the comment?".to_string(),
                                        n => format!("Delete all {} comments?", n),
                                    };
                                    active_modal =
                                        Some(Modal::confirm("Delete all comments", question));
                                }
                                ModalResult::AnnotationExport(filename) => {
                                    // Write annotations to file
                                    let formatted = state.format_annotations_for_export(&comparison);
                                    match std::fs::write(&filename, &formatted) {
                                        Ok(_) => {
                                            active_modal = None;
                                        }
                                        Err(e) => {
                                            // Set error message on the modal
                                            if let Some(ref mut modal) = active_modal {
                                                if let ModalContent::Annotations {
                                                    error_message,
                                                    export_input,
                                                    ..
                                                } = &mut modal.content
                                                {
                                                    *error_message =
                                                        Some(format!("Failed to write: {}", e));
                                                    *export_input = None; // Close input, keep modal open
                                                }
                                            }
                                        }
                                    }
                                }
                                // The only confirm modal asks to delete all comments.
                                ModalResult::Confirmed => {
                                    state.annotations.clear();
                                    state.set_notice("Deleted all comments");
                                    active_modal = None;
                                }
                                ModalResult::JumpToLine {
                                    file_index,
                                    line_no,
                                    panel,
                                } => {
                                    // Global search indexes paired rows. Resolve by source
                                    // position, since the pane may have changed width.
                                    state.reveal_file(file_index);
                                    state.select_file(file_index);
                                    if let Some(idx) =
                                        state.sidebar_visible_index_for_file(state.current_file)
                                    {
                                        state.sidebar_selected = idx;
                                        let visible_height =
                                            terminal.size()?.height.saturating_sub(5) as usize;
                                        ensure_sidebar_visible(&mut state, visible_height);
                                    }
                                    // Compute max_scroll for the just-switched file
                                    // before pinning scroll, so we don't overscroll
                                    // past the last visible row.
                                    state.ensure_cache();
                                    let sbs_len = state.side_by_side_ref().len();
                                    let vh = terminal.size()?.height.saturating_sub(5) as usize;
                                    let max_scroll = sbs_len.saturating_sub(vh) as u16;
                                    let side = match panel {
                                        super::search::MatchPanel::Old => DiffPanelFocus::Old,
                                        super::search::MatchPanel::New => DiffPanelFocus::New,
                                    };
                                    if let Some(row) = find_sbs_index_for_line(
                                        state.side_by_side_ref(),
                                        side,
                                        line_no,
                                    ) {
                                        if state.settings.mobile {
                                            changes_only = false;
                                            state.scroll_to(row.min(u16::MAX as usize) as u16);
                                        } else {
                                            state.scroll_to(row.min(max_scroll as usize) as u16);
                                        }
                                    }
                                    active_modal = None;
                                }
                                ModalResult::Compare(comparison) => {
                                    if let Err(error) = review.save(checkpoint.ordinary(&mut state)) {
                                        active_modal = Some(Modal::info(
                                            "Could not save review",
                                            error.to_string(),
                                        ));
                                        continue;
                                    }
                                    checkpoint.reset(&mut state);
                                    comparison.apply(&mut options);
                                    register_resume = true;
                                    let mut next =
                                        AppState::new(load_file_diffs(&options, backend), None);
                                    next.watching = state.watching;
                                    next.settings = state.settings.clone();
                                    next.set_vcs_name(backend.name());
                                    next.set_diff_reference(diff_reference(&options, None));
                                    next.configure_layout(size.width, &options);
                                    state = next;
                                    review_path = Review::path(&options, None, backend);
                                    review = Review::open(review_path.clone(), &mut state);
                                    review.restore(&mut state, None);
                                    last_size = None;
                                    active_modal = None;
                                }
                                ModalResult::Dismissed | ModalResult::Selected(_, _) => {
                                    active_modal = None;
                                }
                            }
                        }
                    }
                }
                Event::Mouse(mouse) if active_modal.is_some() => {
                    if let Some(ref mut modal) = active_modal {
                        let term_size = terminal.size()?;
                        modal.handle_mouse(mouse, term_size.width, term_size.height);
                    }
                }
                Event::Mouse(mouse) if active_modal.is_none() && tapped.is_none() => {
                    let term_size = terminal.size()?;
                    let header_height = if state.stacked_mode { 1u16 } else { 0u16 };
                    let sidebar_width = if state.show_sidebar {
                        sidebar_width(term_size.width)
                    } else {
                        0u16
                    };

                    let effective_layout = state
                        .file_diffs
                        .get(state.current_file)
                        .map_or(state.diff_layout, |file| state.diff_layout.for_file(file));

                    match mouse.kind {
                        MouseEventKind::Down(crossterm::event::MouseButton::Left) => {
                            // Inline annotation editor: click-outside saves (or cancels if empty).
                            // Click-inside is ignored (textarea cursor placement could be wired later).
                            if annotation_editor.is_some() {
                                let inside = state
                                    .editor_rect
                                    .map(|r| {
                                        mouse.column >= r.x
                                            && mouse.column < r.x + r.width
                                            && mouse.row >= r.y
                                            && mouse.row < r.y + r.height
                                    })
                                    .unwrap_or(false);
                                if !inside {
                                    if let Some(editor) = annotation_editor.as_ref() {
                                        if editor.is_empty() {
                                            if let Some(id) = editor.id {
                                                state.remove_annotation(id);
                                            }
                                        } else {
                                            let content = editor.content();
                                            if let Some(id) = editor.id {
                                                state.update_annotation(id, content);
                                            } else {
                                                state.add_annotation(
                                                    editor.filename.clone(),
                                                    editor.target.clone(),
                                                    content,
                                                    editor.created_at(),
                                                );
                                            }
                                        }
                                    }
                                    annotation_editor = None;
                                }
                                continue;
                            }
                            // Click on an existing annotation overlay → open inline editor for it.
                            let hit_annotation =
                                state.annotation_rects.iter().find_map(|(id, r)| {
                                    if mouse.column >= r.x
                                        && mouse.column < r.x + r.width
                                        && mouse.row >= r.y
                                        && mouse.row < r.y + r.height
                                    {
                                        Some(*id)
                                    } else {
                                        None
                                    }
                                });
                            if let Some(id) = hit_annotation {
                                if let Some(ann) = state.get_annotation_by_id(id) {
                                    let new_editor = AnnotationEditor::new(
                                        ann.filename.clone(),
                                        ann.target.clone(),
                                    )
                                    .with_existing(ann.id, &ann.content, ann.created_at);
                                    annotation_editor = Some(new_editor);
                                }
                                continue;
                            }
                            // Check for stacked mode header arrow clicks
                            if state.stacked_mode && mouse.row < header_height {
                                // Left arrow click (first 4 columns to cover " < ")
                                if mouse.column < 4 && state.current_commit_index > 0 {
                                    let new_index = state.current_commit_index - 1;
                                    navigate_stacked_commit(
                                        &mut state,
                                        &mut review,
                                        new_index,
                                        &options,
                                        backend,
                                    );
                                }
                                // Right arrow click (last 4 columns to cover " > ")
                                else if mouse.column >= term_size.width.saturating_sub(4)
                                    && state.current_commit_index
                                        < state.stacked_commits.len().saturating_sub(1)
                                {
                                    let new_index = state.current_commit_index + 1;
                                    navigate_stacked_commit(
                                        &mut state,
                                        &mut review,
                                        new_index,
                                        &options,
                                        backend,
                                    );
                                }
                            } else if state.show_sidebar
                                && mouse.column < sidebar_width
                                && mouse.row >= header_height
                                && mouse.row < term_size.height.saturating_sub(footer_height)
                            {
                                state.clear_selection(); // Clear selection when clicking sidebar
                                let clicked_row = (mouse.row.saturating_sub(header_height + 1))
                                    as usize
                                    + state.sidebar_scroll;
                                if clicked_row < state.sidebar_visible_len() {
                                    let item = state.sidebar_item_at_visible(clicked_row).cloned();
                                    if let Some(item) = item {
                                        state.sidebar_selected = clicked_row;
                                        match item {
                                            SidebarItem::File { file_index, .. } => {
                                                state.focused_panel = FocusedPanel::DiffView;
                                                state.select_file(file_index);
                                            }
                                            SidebarItem::Directory { path, .. } => {
                                                state.focused_panel = FocusedPanel::Sidebar;
                                                state.toggle_directory(&path);
                                                let visible_height =
                                                    term_size.height.saturating_sub(5) as usize;
                                                if state.sidebar_selected < state.sidebar_scroll {
                                                    state.sidebar_scroll = state.sidebar_selected;
                                                } else if state.sidebar_selected
                                                    >= state.sidebar_scroll + visible_height
                                                {
                                                    state.sidebar_scroll = state
                                                        .sidebar_selected
                                                        .saturating_sub(visible_height)
                                                        + 1;
                                                }
                                            }
                                        }
                                    }
                                }
                            } else if mouse.column >= sidebar_width
                                && mouse.row >= header_height
                                && mouse.row < term_size.height.saturating_sub(footer_height)
                                && !state.file_diffs.is_empty()
                            {
                                state.focused_panel = FocusedPanel::DiffView;
                                // Any new click in the diff area clears the previous selection
                                state.clear_selection();

                                // Calculate layout for selection
                                let layout = panel_layout(&state, term_size.width);

                                if let Some(panel) = layout.panel_at_x(mouse.column) {
                                    let is_gutter = layout.is_in_gutter(mouse.column, panel);
                                    let content_start_y = header_height + 1;

                                    // Coordinate calculation accounting for context lines and annotations
                                    if mouse.row >= content_start_y {
                                        let rel_y = (mouse.row - content_start_y) as usize;

                                        // Skip clicks on context lines or file annotation rows
                                        if rel_y < state.content_row_offset {
                                            continue;
                                        }
                                        let content_y = rel_y - state.content_row_offset;
                                        // Adjust for inline annotation overlay gaps
                                        let adjusted_y =
                                            match state.adjust_for_overlay_gaps(content_y) {
                                                Some(y) => y,
                                                None => continue, // Clicked inside an annotation overlay
                                            };
                                        let row =
                                            state.folds.index(state.scroll as usize) + adjusted_y;
                                        let first = state.folds.index(state.scroll as usize);
                                        if state.folds.expand(row) {
                                            if row == first {
                                                state.scroll_to(state.folds.source(first) as u16);
                                            }
                                            continue;
                                        }
                                        let line = state.folds.source(row);
                                        let sbs_len = state.side_by_side_ref().len();
                                        if line >= sbs_len {
                                            continue;
                                        }

                                        let panel = if effective_layout == DiffLayout::Unified
                                            && state.side_by_side_ref()[line].new_line.is_none()
                                        {
                                            DiffPanelFocus::Old
                                        } else {
                                            panel
                                        };
                                        let panel_x = match panel {
                                            DiffPanelFocus::Old => layout.old_panel_x,
                                            DiffPanelFocus::New => layout.new_panel_x,
                                            DiffPanelFocus::None => 0,
                                        };

                                        let content_offset = layout.content_x_offset(panel);
                                        let rel_x = mouse.column.saturating_sub(panel_x);
                                        let column = if rel_x >= content_offset {
                                            (rel_x - content_offset + state.h_scroll) as usize
                                        } else {
                                            0
                                        };

                                        let mode = if is_gutter {
                                            SelectionMode::Line
                                        } else {
                                            SelectionMode::Character
                                        };
                                        let pos = CursorPosition { line, column };
                                        state.start_selection(panel, pos, mode);
                                    }
                                }
                            } else if mouse.column >= sidebar_width {
                                state.focused_panel = FocusedPanel::DiffView;
                            }
                        }
                        MouseEventKind::Drag(crossterm::event::MouseButton::Left) => {
                            if state.is_dragging && !state.file_diffs.is_empty() {
                                let panel = state.selection.panel;
                                if panel != DiffPanelFocus::None {
                                    let content_start_y = header_height + 1;

                                    if mouse.row >= content_start_y {
                                        let layout = panel_layout(&state, term_size.width);

                                        let rel_y = (mouse.row - content_start_y) as usize;
                                        // Account for context lines and file annotations
                                        let content_y =
                                            rel_y.saturating_sub(state.content_row_offset);
                                        // Adjust for inline annotation overlay gaps (clamped for drag)
                                        let adjusted_y =
                                            state.adjust_for_overlay_gaps_clamped(content_y);
                                        let row =
                                            state.folds.index(state.scroll as usize) + adjusted_y;
                                        let line = state.folds.source(row);
                                        // Clamp to valid side_by_side range
                                        let sbs_len = state.side_by_side_ref().len();
                                        let line = line.min(sbs_len.saturating_sub(1));

                                        let panel_x = match panel {
                                            DiffPanelFocus::Old => layout.old_panel_x,
                                            DiffPanelFocus::New => layout.new_panel_x,
                                            DiffPanelFocus::None => 0,
                                        };

                                        let content_offset = layout.content_x_offset(panel);
                                        let rel_x = mouse.column.saturating_sub(panel_x);
                                        let column = if rel_x >= content_offset {
                                            (rel_x - content_offset + state.h_scroll) as usize
                                        } else {
                                            0
                                        };

                                        let pos = CursorPosition { line, column };
                                        state.extend_selection(pos);
                                    }
                                }
                            }
                        }
                        MouseEventKind::Up(crossterm::event::MouseButton::Left) => {
                            state.end_drag();
                        }
                        MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                            // Coalesce consecutive scroll events to handle fast scrolling.
                            // Non-scroll events are preserved in pending_events queue.
                            let mut scroll_delta: i32 = match mouse.kind {
                                MouseEventKind::ScrollDown => 3,
                                MouseEventKind::ScrollUp => -3,
                                _ => 0,
                            };

                            // Coalesce scroll events, but preserve non-scroll events
                            while event::poll(Duration::from_millis(0))? {
                                let next_event = event::read()?;
                                match &next_event {
                                    Event::Mouse(m) => match m.kind {
                                        MouseEventKind::ScrollDown => scroll_delta += 3,
                                        MouseEventKind::ScrollUp => scroll_delta -= 3,
                                        _ => {
                                            // Non-scroll mouse event - queue for processing
                                            pending_events.push_back(next_event);
                                            break;
                                        }
                                    },
                                    _ => {
                                        // Non-mouse event - queue for processing
                                        pending_events.push_back(next_event);
                                        break;
                                    }
                                }
                            }

                            // Apply the accumulated scroll delta
                            let in_sidebar = state.show_sidebar
                                && mouse.column < sidebar_width
                                && mouse.row < term_size.height.saturating_sub(footer_height);
                            let in_diff = mouse.column >= sidebar_width
                                && mouse.row < term_size.height.saturating_sub(footer_height);

                            if in_sidebar {
                                let max_sidebar_scroll =
                                    state.sidebar_visible_len().saturating_sub(1);
                                if scroll_delta > 0 {
                                    state.sidebar_scroll = (state.sidebar_scroll
                                        + scroll_delta as usize)
                                        .min(max_sidebar_scroll);
                                } else {
                                    state.sidebar_scroll = state
                                        .sidebar_scroll
                                        .saturating_sub((-scroll_delta) as usize);
                                }
                            } else if in_diff {
                                state.scroll_by(scroll_delta as isize, max_scroll, size.width);
                            }
                        }
                        MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight => {
                            // Coalesce consecutive horizontal scroll events
                            let mut h_scroll_delta: i32 = match mouse.kind {
                                MouseEventKind::ScrollRight => 4,
                                MouseEventKind::ScrollLeft => -4,
                                _ => 0,
                            };

                            // Coalesce horizontal scroll events
                            while event::poll(Duration::from_millis(0))? {
                                let next_event = event::read()?;
                                match &next_event {
                                    Event::Mouse(m) => match m.kind {
                                        MouseEventKind::ScrollRight => h_scroll_delta += 4,
                                        MouseEventKind::ScrollLeft => h_scroll_delta -= 4,
                                        _ => {
                                            pending_events.push_back(next_event);
                                            break;
                                        }
                                    },
                                    _ => {
                                        pending_events.push_back(next_event);
                                        break;
                                    }
                                }
                            }

                            // Apply the accumulated horizontal scroll delta
                            let in_sidebar = state.show_sidebar
                                && mouse.column < sidebar_width
                                && mouse.row < term_size.height.saturating_sub(footer_height);
                            let in_diff = mouse.column >= sidebar_width
                                && mouse.row < term_size.height.saturating_sub(footer_height);

                            if in_sidebar {
                                if h_scroll_delta > 0 {
                                    state.sidebar_h_scroll = state
                                        .sidebar_h_scroll
                                        .saturating_add(h_scroll_delta as u16);
                                    clamp_sidebar_h_scroll(&mut state, term_size.width);
                                } else {
                                    state.sidebar_h_scroll = state
                                        .sidebar_h_scroll
                                        .saturating_sub((-h_scroll_delta) as u16);
                                }
                            } else if in_diff {
                                if state.settings.wrap {
                                    state.h_scroll = 0;
                                } else if h_scroll_delta > 0 {
                                    state.h_scroll =
                                        state.h_scroll.saturating_add(h_scroll_delta as u16);
                                    clamp_h_scroll(&mut state, term_size.width);
                                } else {
                                    state.h_scroll =
                                        state.h_scroll.saturating_sub((-h_scroll_delta) as u16);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                input
                    if tapped.is_some()
                        || (matches!(input, Event::Key(key) if key.kind == KeyEventKind::Press)
                            && active_modal.is_none()) =>
                {
                    state.show_selection_tooltip = false;
                    let action = if let Event::Key(key) = input {
                        keymap
                            .feed(&mut pending_keys, Key::from_event(&key))
                            .into_iter()
                            .find(|action| match action {
                                Action::Cancel => {
                                    state.selection.is_active() || state.search_state.has_query()
                                }
                                Action::NextMatch | Action::PrevMatch => {
                                    state.search_state.has_query()
                                        && state.focused_panel == FocusedPanel::DiffView
                                }
                                _ => true,
                            })
                    } else {
                        pending_keys.clear();
                        tapped
                    };
                    // In a checkpoint, mark the file's changes as a unit.
                    let action = match action {
                        Some(Action::ToggleHunkViewed) if checkpoint.active() => {
                            Some(Action::ToggleViewed)
                        }
                        other => other,
                    };
                    match action {
                        Some(Action::Cancel) => {
                            // Clear the selection first, then the search.
                            if state.selection.is_active() {
                                state.clear_selection();
                            } else {
                                state.search_state.clear();
                                state.mark_search_dirty();
                            }
                        }
                        Some(Action::Quit) => break 'main,
                        Some(
                            action @ (Action::FilePicker
                            | Action::FocusSidebar
                            | Action::ToggleSidebar),
                        ) if state.settings.mobile => {
                            if state.file_diffs.is_empty() {
                                state.set_notice("No visible changes");
                                continue;
                            }
                            state.clear_selection();
                            explorer = Some(Explorer::new(&state, action == Action::FilePicker));
                        }
                        Some(Action::FocusSidebar) => {
                            state.focused_panel = FocusedPanel::Sidebar;
                            state.sidebar_override = Some(true);
                            state.show_sidebar = true;
                            if !matches!(
                                state.sidebar_item_at_visible(state.sidebar_selected),
                                Some(SidebarItem::File { .. })
                            ) {
                                if let Some(idx) = state.sidebar_visible.iter().position(|idx| {
                                    matches!(state.sidebar_items[*idx], SidebarItem::File { .. })
                                }) {
                                    state.sidebar_selected = idx;
                                }
                            }
                        }
                        Some(Action::FocusDiff) => {
                            state.focused_panel = FocusedPanel::DiffView;
                        }
                        Some(Action::ToggleSidebar) => {
                            state.show_sidebar = !state.show_sidebar;
                            state.sidebar_override = Some(state.show_sidebar);
                            if !state.show_sidebar {
                                state.focused_panel = FocusedPanel::DiffView;
                            }
                        }
                        Some(action @ (Action::NextFile | Action::PrevFile))
                            if state.settings.mobile =>
                        {
                            let files: Vec<_> = mobile::file_order(&state.sidebar_items).collect();
                            if let Some(index) =
                                files.iter().position(|&id| id == state.current_file)
                            {
                                let step = if action == Action::NextFile { 1 } else { -1 };
                                if let Some(&target) = files.get(index.saturating_add_signed(step))
                                {
                                    if target != state.current_file {
                                        state.reveal_file(target);
                                        state.select_file(target);
                                    }
                                }
                            }
                        }
                        Some(Action::NextFile) => {
                            if !state.file_diffs.is_empty() {
                                let mut next = state.sidebar_selected + 1;
                                while next < state.sidebar_visible_len() {
                                    if let Some(SidebarItem::File { file_index, .. }) =
                                        state.sidebar_item_at_visible(next).cloned()
                                    {
                                        state.sidebar_selected = next;
                                        state.select_file(file_index);
                                        let visible_height =
                                            terminal.size()?.height.saturating_sub(5) as usize;
                                        ensure_sidebar_visible(&mut state, visible_height);
                                        break;
                                    }
                                    next += 1;
                                }
                            }
                        }
                        Some(Action::PrevFile) => {
                            if !state.file_diffs.is_empty() && state.sidebar_selected > 0 {
                                let mut prev = state.sidebar_selected - 1;
                                loop {
                                    if let Some(SidebarItem::File { file_index, .. }) =
                                        state.sidebar_item_at_visible(prev).cloned()
                                    {
                                        state.sidebar_selected = prev;
                                        state.select_file(file_index);
                                        let visible_height =
                                            terminal.size()?.height.saturating_sub(5) as usize;
                                        ensure_sidebar_visible(&mut state, visible_height);
                                        break;
                                    }
                                    if prev == 0 {
                                        break;
                                    }
                                    prev -= 1;
                                }
                            }
                        }
                        // Stacked mode: navigate to next commit
                        Some(Action::NextCommit) => {
                            if state.stacked_mode
                                && state.current_commit_index < state.stacked_commits.len() - 1
                            {
                                let new_index = state.current_commit_index + 1;
                                navigate_stacked_commit(
                                    &mut state,
                                    &mut review,
                                    new_index,
                                    &options,
                                    backend,
                                );
                            }
                        }
                        // Stacked mode: navigate to previous commit
                        Some(Action::PrevCommit) => {
                            if state.stacked_mode && state.current_commit_index > 0 {
                                let new_index = state.current_commit_index - 1;
                                navigate_stacked_commit(
                                    &mut state,
                                    &mut review,
                                    new_index,
                                    &options,
                                    backend,
                                );
                            }
                        }
                        Some(Action::HalfPageDown) => {
                            let half_screen = (visible_height / 2) as u16;
                            state.scroll_by(half_screen as isize, max_scroll, size.width);
                        }
                        Some(Action::HalfPageUp) => {
                            let half_screen = (visible_height / 2) as u16;
                            state.scroll_by(-(half_screen as isize), max_scroll, size.width);
                        }
                        Some(Action::FilePicker) => {
                            if !state.file_diffs.is_empty() {
                                let items: Vec<FilePickerItem> = state
                                    .file_diffs
                                    .iter()
                                    .enumerate()
                                    .map(|(i, diff)| {
                                        let status = match diff.status {
                                            FileStatus::Added => ModalFileStatus::Added,
                                            FileStatus::Modified => ModalFileStatus::Modified,
                                            FileStatus::Deleted => ModalFileStatus::Deleted,
                                        };
                                        FilePickerItem {
                                            name: diff.filename.clone(),
                                            file_index: i,
                                            status,
                                            viewed: state.viewed_files.contains(&i),
                                        }
                                    })
                                    .collect();
                                active_modal = Some(Modal::file_picker("Find File", items));
                            }
                        }
                        Some(Action::ToggleNewFullscreen) => {
                            if !state.file_diffs.is_empty() {
                                let diff = &state.file_diffs[state.current_file];
                                if !diff.new_content.is_empty() {
                                    let layout = if state.diff_layout == DiffLayout::NewOnly {
                                        state.automatic_layout(terminal.size()?.width)
                                    } else {
                                        DiffLayout::NewOnly
                                    };
                                    state.set_layout(layout);
                                }
                            }
                        }
                        Some(Action::ToggleOldFullscreen) => {
                            if !state.file_diffs.is_empty() {
                                let diff = &state.file_diffs[state.current_file];
                                if !diff.old_content.is_empty() {
                                    let layout = if state.diff_layout == DiffLayout::OldOnly {
                                        state.automatic_layout(terminal.size()?.width)
                                    } else {
                                        DiffLayout::OldOnly
                                    };
                                    state.set_layout(layout);
                                }
                            }
                        }
                        Some(Action::ResetFullscreen) => {
                            let layout = state.automatic_layout(terminal.size()?.width);
                            state.set_layout(layout);
                        }
                        Some(Action::MoveDown) => {
                            if state.focused_panel == FocusedPanel::Sidebar {
                                if state.sidebar_selected + 1 < state.sidebar_visible_len() {
                                    state.sidebar_selected += 1;
                                }
                                let visible_height =
                                    terminal.size()?.height.saturating_sub(5) as usize;
                                ensure_sidebar_visible(&mut state, visible_height);
                            } else {
                                state.scroll_by(1, max_scroll, size.width);
                            }
                        }
                        Some(Action::MoveUp) => {
                            if state.focused_panel == FocusedPanel::Sidebar {
                                if state.sidebar_selected > 0 {
                                    state.sidebar_selected =
                                        state.sidebar_selected.saturating_sub(1);
                                }
                                let visible_height =
                                    terminal.size()?.height.saturating_sub(5) as usize;
                                ensure_sidebar_visible(&mut state, visible_height);
                            } else {
                                state.scroll_by(-1, max_scroll, size.width);
                            }
                        }
                        Some(Action::ToggleContext) => {
                            if state.settings.mobile {
                                changes_only = !changes_only;
                                state.wrap_offset = 0;
                                state.search_state.clear();
                                state.clear_selection();
                                state.set_layout(DiffLayout::Unified);
                            }
                        }
                        Some(Action::ToggleWatch) => {
                            if pr_info.is_some() {
                                // PR mode doesn't support watching
                            } else {
                                register_resume = true;
                                state.watching = !state.watching;
                                if state.watching {
                                    if let Some((handle, rx)) = setup_watcher() {
                                        _watch_handle = Some(handle);
                                        watch_rx = Some(rx);
                                    } else {
                                        state.watching = false;
                                    }
                                } else {
                                    _watch_handle = None;
                                    watch_rx = None;
                                }
                            }
                        }
                        Some(Action::ScrollLeft) => {
                            if state.focused_panel == FocusedPanel::DiffView && !state.settings.wrap
                            {
                                state.h_scroll = state.h_scroll.saturating_sub(4);
                            } else if state.focused_panel == FocusedPanel::Sidebar {
                                state.sidebar_h_scroll = state.sidebar_h_scroll.saturating_sub(4);
                            }
                        }
                        Some(Action::ScrollRight) => {
                            let term_width = terminal.size()?.width;
                            if state.focused_panel == FocusedPanel::DiffView && !state.settings.wrap
                            {
                                state.h_scroll = state.h_scroll.saturating_add(4);
                                clamp_h_scroll(&mut state, term_width);
                            } else if state.focused_panel == FocusedPanel::Sidebar {
                                state.sidebar_h_scroll = state.sidebar_h_scroll.saturating_add(4);
                                clamp_sidebar_h_scroll(&mut state, term_width);
                            }
                        }
                        Some(Action::Open) => {
                            if state.focused_panel == FocusedPanel::Sidebar
                                && state.sidebar_selected < state.sidebar_visible_len()
                            {
                                if let Some(item) = state
                                    .sidebar_item_at_visible(state.sidebar_selected)
                                    .cloned()
                                {
                                    match item {
                                        SidebarItem::File { file_index, .. } => {
                                            state.select_file(file_index);
                                            state.focused_panel = FocusedPanel::DiffView;
                                        }
                                        SidebarItem::Directory { path, .. } => {
                                            state.toggle_directory(&path);
                                            let visible_height =
                                                terminal.size()?.height.saturating_sub(5) as usize;
                                            if state.sidebar_selected < state.sidebar_scroll {
                                                state.sidebar_scroll = state.sidebar_selected;
                                            } else if state.sidebar_selected
                                                >= state.sidebar_scroll + visible_height
                                            {
                                                state.sidebar_scroll = state
                                                    .sidebar_selected
                                                    .saturating_sub(visible_height)
                                                    + 1;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        Some(Action::ToggleViewed) => {
                            if state.file_diffs.is_empty() {
                                continue;
                            }
                            if state.focused_panel == FocusedPanel::Sidebar
                                && state.sidebar_selected < state.sidebar_visible_len()
                            {
                                let selected = state
                                    .sidebar_item_at_visible(state.sidebar_selected)
                                    .cloned();
                                if let Some(selected) = selected {
                                    match selected {
                                        SidebarItem::File { file_index, .. } => {
                                            let file_idx = file_index;
                                            let filename =
                                                state.file_diffs[file_idx].filename.clone();
                                            let was_viewed = state.viewed_files.contains(&file_idx);

                                            // Optimistic update - update local state immediately
                                            if was_viewed {
                                                state.viewed_files.remove(&file_idx);
                                            } else {
                                                state.viewed_files.insert(file_idx);
                                            }

                                            // Fire off async API call if in PR mode
                                            if let Some(ref pr) = pr_info {
                                                if was_viewed {
                                                    unmark_file_as_viewed_async(pr, &filename);
                                                } else {
                                                    mark_file_as_viewed_async(pr, &filename);
                                                }
                                            }
                                        }
                                        SidebarItem::Directory { path, .. } => {
                                            let dir_prefix = format!("{}/", path);
                                            let child_indices: Vec<usize> = state
                                                .sidebar_items
                                                .iter()
                                                .filter_map(|item| {
                                                    if let SidebarItem::File {
                                                        path: file_path,
                                                        file_index,
                                                        ..
                                                    } = item
                                                    {
                                                        if file_path.starts_with(&dir_prefix) {
                                                            return Some(*file_index);
                                                        }
                                                    }
                                                    None
                                                })
                                                .collect();

                                            let all_viewed = child_indices
                                                .iter()
                                                .all(|i| state.viewed_files.contains(i));

                                            // Optimistic update - update local state immediately
                                            if all_viewed {
                                                for idx in &child_indices {
                                                    state.viewed_files.remove(idx);
                                                }
                                            } else {
                                                for idx in &child_indices {
                                                    state.viewed_files.insert(*idx);
                                                }
                                            }

                                            // Fire off async API calls if in PR mode
                                            if let Some(ref pr) = pr_info {
                                                for &idx in &child_indices {
                                                    let filename = &state.file_diffs[idx].filename;
                                                    if all_viewed {
                                                        unmark_file_as_viewed_async(pr, filename);
                                                    } else {
                                                        mark_file_as_viewed_async(pr, filename);
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            } else if state.focused_panel == FocusedPanel::DiffView {
                                let current_file = state.current_file;
                                let filename = state.file_diffs[current_file].filename.clone();
                                let was_viewed = state.viewed_files.contains(&current_file);

                                // Optimistic update - update local state immediately
                                if was_viewed {
                                    state.viewed_files.remove(&current_file);
                                } else {
                                    state.viewed_files.insert(current_file);
                                    // Move to next unviewed file
                                    let mut next_file: Option<(usize, usize)> = None;
                                    for (visible_idx, item_idx) in state
                                        .sidebar_visible
                                        .iter()
                                        .enumerate()
                                        .skip(state.sidebar_selected + 1)
                                    {
                                        if let SidebarItem::File { file_index, .. } =
                                            &state.sidebar_items[*item_idx]
                                        {
                                            if !state.viewed_files.contains(file_index) {
                                                next_file = Some((visible_idx, *file_index));
                                                break;
                                            }
                                        }
                                    }
                                    if next_file.is_none() {
                                        for (visible_idx, item_idx) in state
                                            .sidebar_visible
                                            .iter()
                                            .enumerate()
                                            .take(state.sidebar_selected)
                                        {
                                            if let SidebarItem::File { file_index, .. } =
                                                &state.sidebar_items[*item_idx]
                                            {
                                                if !state.viewed_files.contains(file_index) {
                                                    next_file = Some((visible_idx, *file_index));
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                    if let Some((idx, file_idx)) = next_file {
                                        state.sidebar_selected = idx;
                                        state.select_file(file_idx);
                                        let visible_height =
                                            terminal.size()?.height.saturating_sub(5) as usize;
                                        ensure_sidebar_visible(&mut state, visible_height);
                                    }
                                }

                                // Fire off async API call if in PR mode
                                if let Some(ref pr) = pr_info {
                                    if was_viewed {
                                        unmark_file_as_viewed_async(pr, &filename);
                                    } else {
                                        mark_file_as_viewed_async(pr, &filename);
                                    }
                                }
                            }
                        }
                        Some(Action::PageDown) => {
                            state.scroll_by(20, max_scroll, size.width);
                        }
                        Some(Action::PageUp) => {
                            state.scroll_by(-20, max_scroll, size.width);
                        }
                        Some(Action::NextHunk) => {
                            if !state.file_diffs.is_empty() {
                                state.clear_selection(); // Clear selection on hunk navigation
                                let hunks = state.get_hunks().to_vec();
                                let current_hunk = state.focused_hunk.unwrap_or(0);
                                let next_hunk = if state.focused_hunk.is_none() {
                                    hunks
                                        .iter()
                                        .position(|&h| h > state.scroll as usize + 5)
                                        .unwrap_or(0)
                                } else {
                                    (current_hunk + 1).min(hunks.len().saturating_sub(1))
                                };
                                if !hunks.is_empty() {
                                    state.focused_hunk = Some(next_hunk);
                                    state.scroll_to(scroll_to_hunk(
                                        &state,
                                        hunks[next_hunk],
                                        visible_height,
                                        max_scroll,
                                    ));
                                }
                            }
                        }
                        Some(Action::PrevHunk) => {
                            if !state.file_diffs.is_empty() {
                                state.clear_selection(); // Clear selection on hunk navigation
                                let hunks = state.get_hunks().to_vec();
                                let current_hunk = state.focused_hunk.unwrap_or(hunks.len());
                                let prev_hunk = if state.focused_hunk.is_none() {
                                    hunks
                                        .iter()
                                        .rposition(|&h| (h as u16) < state.scroll.saturating_sub(5))
                                        .unwrap_or(hunks.len().saturating_sub(1))
                                } else {
                                    current_hunk.saturating_sub(1)
                                };
                                if !hunks.is_empty() {
                                    state.focused_hunk = Some(prev_hunk);
                                    state.scroll_to(scroll_to_hunk(
                                        &state,
                                        hunks[prev_hunk],
                                        visible_height,
                                        max_scroll,
                                    ));
                                }
                            }
                        }
                        Some(Action::ToggleHunkViewed) => {
                            if state.focused_panel == FocusedPanel::DiffView
                                && !state.file_diffs.is_empty()
                            {
                                let hunks = state.get_hunks().to_vec();
                                if let Some(hunk_idx) = state.focused_hunk {
                                    if hunk_idx < hunks.len() {
                                        let filename =
                                            state.file_diffs[state.current_file].filename.clone();
                                        let entry = state.viewed_hunks.entry(filename).or_default();
                                        let was_viewed = entry.contains(&hunk_idx);
                                        if was_viewed {
                                            entry.remove(&hunk_idx);
                                        } else {
                                            entry.insert(hunk_idx);
                                        }

                                        // On mark-viewed (not unmark), advance to next hunk.
                                        if !was_viewed && hunk_idx + 1 < hunks.len() {
                                            let next = hunk_idx + 1;
                                            state.focused_hunk = Some(next);
                                            state.scroll_to(scroll_to_hunk(
                                                &state,
                                                hunks[next],
                                                visible_height,
                                                max_scroll,
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                        Some(Action::Annotate) => {
                            if !state.file_diffs.is_empty() {
                                let file_index = state.current_file;
                                let diff = &state.file_diffs[file_index];
                                let filename = diff.filename.clone();

                                if state.selection.is_active()
                                    && !matches!(state.selection.mode, SelectionMode::None)
                                {
                                    // Tier 1: Active selection (line or character) → line-range annotation
                                    // Both line-mode and character-mode selections create full-line annotations
                                    let panel = state.selection.panel;
                                    let sel_start =
                                        state.selection.anchor.line.min(state.selection.head.line);
                                    let sel_end =
                                        state.selection.anchor.line.max(state.selection.head.line);

                                    state.ensure_cache();
                                    let sbs = state.side_by_side_ref();

                                    // Resolve side_by_side indices to file line numbers
                                    let mut start_line: Option<usize> = None;
                                    let mut end_line: Option<usize> = None;
                                    for idx in sel_start..=sel_end {
                                        if let Some(dl) = sbs.get(idx) {
                                            if let Some(n) = dl.line_number(panel) {
                                                if start_line.is_none() {
                                                    start_line = Some(n);
                                                }
                                                end_line = Some(n);
                                            }
                                        }
                                    }

                                    if let (Some(start), Some(end)) = (start_line, end_line) {
                                        let target = super::state::AnnotationTarget::LineRange {
                                            panel,
                                            start_line: start,
                                            end_line: end,
                                        };
                                        let editor = AnnotationEditor::new(filename, target);
                                        annotation_editor = Some(editor);
                                    }
                                    state.clear_selection();
                                } else if let Some(hunk_index) = state.focused_hunk {
                                    // Tier 2: Focused hunk → line-range annotation for the hunk
                                    state.ensure_cache();
                                    let rows = state.side_by_side_ref();
                                    let Some(&start) = state.hunks_ref().get(hunk_index) else {
                                        continue;
                                    };
                                    let changes = rows[start..].iter().take_while(|row| {
                                        !matches!(row.change_type, ChangeType::Equal)
                                    });
                                    let hunk_panel = if state.diff_layout != DiffLayout::OldOnly
                                        && changes.clone().any(|row| row.new_line.is_some())
                                    {
                                        DiffPanelFocus::New
                                    } else {
                                        DiffPanelFocus::Old
                                    };
                                    let mut numbers =
                                        changes.filter_map(|row| row.line_number(hunk_panel));
                                    let Some(start_line) = numbers.next() else {
                                        continue;
                                    };
                                    let end_line = numbers.last().unwrap_or(start_line);

                                    let target = super::state::AnnotationTarget::LineRange {
                                        panel: hunk_panel,
                                        start_line,
                                        end_line,
                                    };
                                    let editor = AnnotationEditor::new(filename, target);
                                    annotation_editor = Some(editor);
                                } else {
                                    // Tier 3: No selection, no hunk → file-level annotation
                                    let target = super::state::AnnotationTarget::File;
                                    let editor = AnnotationEditor::new(filename, target);
                                    annotation_editor = Some(editor);
                                }
                            }
                        }
                        Some(Action::ViewAnnotations) => {
                            // Open annotations menu
                            if !state.annotations.is_empty() {
                                let mut sorted_annotations = state.annotations.clone();
                                sorted_annotations.sort_by_key(|a| a.created_at);
                                let items: Vec<String> = sorted_annotations
                                    .iter()
                                    .map(format_annotation_preview)
                                    .collect();
                                active_modal = Some(Modal::annotations(
                                    "Annotations",
                                    items,
                                    sorted_annotations,
                                ));
                            }
                        }
                        Some(Action::Checkpoint) => {
                            if supports_checkpoint {
                                checkpoint.leave(&mut state);
                                state.reload(load_file_diffs(&options, backend), None);
                                checkpoint.capture(&mut state, backend, true);
                                let toggle = keymap.label(Action::ToggleCheckpoint);
                                state.set_notice(format!("Checkpoint set · {toggle} changes"));
                            } else {
                                state.set_notice("Checkpoints require a local working tree or index");
                            }
                        }
                        Some(Action::ToggleCheckpoint) => {
                            if checkpoint.active() {
                                checkpoint.leave(&mut state);
                                state.needs_reload = true;
                            } else if checkpoint.available() {
                                checkpoint.show(&mut state);
                            } else {
                                let key = keymap.label(Action::Checkpoint);
                                state.set_notice(format!("Press {key} to set a checkpoint first"));
                            }
                        }
                        Some(Action::ClearCheckpoint) => {
                            checkpoint.reset(&mut state);
                            state.set_notice("Checkpoint cleared");
                        }
                        Some(Action::Refresh) => {
                            state.needs_reload = true;
                        }
                        Some(Action::ToggleHidden) => {
                            state.toggle_hidden();
                            checkpoint.check_delta_comments(&mut state);
                        }
                        Some(Action::Compare) => {
                            active_modal = Some(if pr_info.is_some() || state.stacked_mode {
                                Modal::info(
                                    "Compare",
                                    "The compare picker does not work in PR or stacked mode.",
                                )
                            } else {
                                Modal::compare_picker(ComparePicker::new(backend))
                            });
                        }
                        Some(Action::SendReviewToClient) => {
                            export_to_client(&mut state, &comparison);
                        }
                        Some(Action::CopyAnnotations) => {
                            copy_annotations(&mut state, &comparison);
                        }
                        Some(Action::Copy) => {
                            if !state.file_diffs.is_empty() {
                                // If selection is active, copy selected text
                                if state.selection.is_active() {
                                    state.ensure_cache();
                                    let side_by_side = state.side_by_side_ref();
                                    if let Some(text) =
                                        extract_selected_text(&state.selection, side_by_side)
                                    {
                                        if let Err(e) = rex::copy(&text) {
                                            state.set_notice(format!("Could not copy: {e}"));
                                        }
                                    }
                                    state.clear_selection();
                                } else {
                                    // Otherwise copy filename
                                    let filename = &state.file_diffs[state.current_file].filename;
                                    if let Err(e) = rex::copy(filename) {
                                        state.set_notice(format!("Could not copy: {e}"));
                                    }
                                }
                            }
                        }
                        Some(Action::OpenInEditor) => {
                            if !state.file_diffs.is_empty() {
                                let _ = execute!(
                                    terminal.backend_mut(),
                                    PopKeyboardEnhancementFlags
                                );
                                execute!(
                                    terminal.backend_mut(),
                                    DisableMouseCapture,
                                    LeaveAlternateScreen
                                )?;
                                disable_raw_mode()?;

                                let editor =
                                    std::env::var("EDITOR").unwrap_or_else(|_| "vim".to_string());
                                let filename =
                                    state.file_diffs[state.current_file].filename.clone();

                                let line_arg = if let Some(hunk_idx) = state.focused_hunk {
                                    state.ensure_cache();
                                    let side_by_side = state.side_by_side_ref();
                                    let hunks = state.hunks_ref();
                                    if let Some(&hunk_start) = hunks.get(hunk_idx) {
                                        side_by_side.get(hunk_start).and_then(|dl| {
                                            dl.new_line
                                                .as_ref()
                                                .map(|(n, _)| *n)
                                                .or(dl.old_line.as_ref().map(|(n, _)| *n))
                                        })
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                };

                                let status = if let Some(line) = line_arg {
                                    std::process::Command::new(&editor)
                                        .arg(format!("+{}", line))
                                        .arg(filename)
                                        .status()
                                } else {
                                    std::process::Command::new(&editor).arg(filename).status()
                                };
                                let _ = status;
                                register_resume = true;

                                enable_raw_mode()?;
                                execute!(
                                    terminal.backend_mut(),
                                    EnterAlternateScreen,
                                    EnableMouseCapture
                                )?;
                                let _ = execute!(
                                    terminal.backend_mut(),
                                    PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
                                );
                                terminal.clear()?;
                            }
                        }
                        Some(Action::OpenInBrowser) => {
                            if let Some(ref pr) = pr_info {
                                if !state.file_diffs.is_empty() {
                                    let filename = &state.file_diffs[state.current_file].filename;
                                    let file_url = format!(
                                        "https://github.com/{}/{}/pull/{}/files#diff-{}",
                                        pr.repo_owner,
                                        pr.repo_name,
                                        pr.number,
                                        generate_file_anchor(filename)
                                    );
                                    if let Err(e) = open_url(&file_url) {
                                        state.set_notice(format!("Could not open PR: {e}"));
                                    }
                                }
                            }
                        }
                        Some(Action::ScrollToTop) => {
                            state.scroll_to(0);
                        }
                        Some(Action::ScrollToBottom) => {
                            state.scroll_to(max_scroll as u16);
                        }
                        Some(Action::Search) => {
                            // In-file incremental search (existing behavior).
                            state.search_state.start_forward();
                            state.mark_search_dirty();
                        }
                        Some(Action::GlobalSearch) => {
                            // Global telescope-style search across all files.
                            let gs = crate::command::diff::render::GlobalSearchState::build(
                                &state.file_diffs,
                                &state.settings,
                            );
                            active_modal = Some(Modal::global_search("Search", gs));
                        }
                        Some(Action::NextMatch) => {
                            if let Some(line) = state.search_state.find_next() {
                                state.scroll_to(adjust_scroll_to_line(
                                    line,
                                    state.scroll,
                                    visible_height,
                                    max_scroll,
                                ));
                            }
                        }
                        Some(Action::PrevMatch) => {
                            if let Some(line) = state.search_state.find_prev() {
                                state.scroll_to(adjust_scroll_to_line(
                                    line,
                                    state.scroll,
                                    visible_height,
                                    max_scroll,
                                ));
                            }
                        }
                        Some(Action::Help) => {
                            active_modal = Some(Modal::keybindings(
                                "Keybindings",
                                keymap.help_sections(checkpoint.active()),
                            ));
                        }
                        None => {}
                    }
                }
                _ => {}
            }
        }
    }

    activity.clear();
    if !options.no_resume {
        rex_resume::clear();
    }
    let _ = execute!(terminal.backend_mut(), PopKeyboardEnhancementFlags);
    execute!(
        terminal.backend_mut(),
        DisableMouseCapture,
        LeaveAlternateScreen
    )?;
    disable_raw_mode()?;

    if let Err(error) = review.save(checkpoint.ordinary(&mut state)) {
        eprintln!("Could not save review: {error}");
    }
    Ok(())
}

fn open_url(url: &str) -> io::Result<()> {
    if rex::enabled() {
        return rex::open(url.as_ref());
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn()?;
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open").arg(url).spawn()?;
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", url])
            .spawn()?;
    }
    Ok(())
}

fn generate_file_anchor(filename: &str) -> String {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(filename.as_bytes());
    format!("{:x}", hasher.finalize())
}
