use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime};

use sha2::{Digest, Sha256};
use tree_sitter::{Parser, Tree};

use crate::command::diff::context::get_language_context;
use crate::command::diff::diff_algo::{
    compute_rows, compute_side_by_side, count_added_removed, find_hunk_starts,
};
use crate::command::diff::folds::Folds;
use crate::command::diff::hide;
use crate::command::diff::highlight::FileHighlighter;

use crate::command::diff::search::SearchState;
use crate::command::diff::types::{
    build_file_tree, CursorPosition, DiffLayout, DiffLine, DiffPanelFocus, DiffViewSettings,
    FileDiff, FocusedPanel, LineAnchor, Selection, SelectionMode, SidebarItem,
};
use crate::vcs::StackedCommitInfo;

fn sidebar_item_path(item: &SidebarItem) -> &str {
    match item {
        SidebarItem::Directory { path, .. } => path,
        SidebarItem::File { path, .. } => path,
    }
}

fn is_child_path(path: &str, parent: &str) -> bool {
    if parent.is_empty() {
        return false;
    }
    path.starts_with(&format!("{}/", parent))
}

fn build_sidebar_visible_indices(
    items: &[SidebarItem],
    collapsed_dirs: &HashSet<String>,
) -> Vec<usize> {
    let mut visible = Vec::new();
    let mut collapsed_stack: Vec<String> = Vec::new();

    for (idx, item) in items.iter().enumerate() {
        let path = sidebar_item_path(item);
        while let Some(last) = collapsed_stack.last() {
            if is_child_path(path, last) {
                break;
            }
            collapsed_stack.pop();
        }

        if let Some(last) = collapsed_stack.last() {
            if is_child_path(path, last) {
                continue;
            }
        }

        visible.push(idx);

        if let SidebarItem::Directory { path, .. } = item {
            if collapsed_dirs.contains(path) {
                collapsed_stack.push(path.clone());
            }
        }
    }

    visible
}

/// The target of an annotation: either a whole file or a specific line range on one panel.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub enum AnnotationTarget {
    /// Annotation applies to the whole file
    File,
    /// Annotation applies to a range of lines on a specific panel
    LineRange {
        panel: DiffPanelFocus,
        start_line: usize,
        end_line: usize,
    },
}

/// An annotation attached to a file or line range.
///
/// Annotations allow users to add notes to code changes during review.
/// Each annotation is uniquely identified by its `id`.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Annotation {
    pub id: u64,
    pub filename: String,
    pub target: AnnotationTarget,
    pub content: String,
    pub created_at: SystemTime,
    // Keep the comment even if the lines change. Never quote unrelated code.
    source_hash: Option<[u8; 32]>,
    #[serde(skip)]
    pub outdated: bool,
}

impl AnnotationTarget {
    fn source_hash(&self, file: &FileDiff) -> Option<[u8; 32]> {
        let Self::LineRange {
            panel,
            start_line,
            end_line,
        } = *self
        else {
            return None;
        };
        let source = if panel == DiffPanelFocus::Old {
            &file.old_content
        } else {
            &file.new_content
        };
        let mut hasher = Sha256::new();
        let mut lines = source.lines().skip(start_line.checked_sub(1)?);
        for _ in start_line..=end_line {
            hasher.update(lines.next()?.as_bytes());
            hasher.update(b"\n");
        }
        Some(hasher.finalize().into())
    }
}

impl Annotation {
    /// Format the creation time as HH:MM in local time
    #[cfg(feature = "jj")]
    pub fn format_time(&self) -> String {
        use chrono::{DateTime, Local};
        let datetime: DateTime<Local> = self.created_at.into();
        datetime.format("%H:%M").to_string()
    }

    /// Format the creation time as HH:MM (UTC fallback when chrono unavailable)
    #[cfg(not(feature = "jj"))]
    pub fn format_time(&self) -> String {
        use std::time::UNIX_EPOCH;
        let duration = self.created_at.duration_since(UNIX_EPOCH).unwrap_or_default();
        let secs = duration.as_secs();
        let hours = (secs / 3600) % 24;
        let minutes = (secs / 60) % 60;
        format!("{:02}:{:02}", hours, minutes)
    }

    /// Get a display label for the target type
    pub fn target_label(&self) -> &'static str {
        match &self.target {
            AnnotationTarget::File => "file",
            AnnotationTarget::LineRange { panel, .. } => match panel {
                DiffPanelFocus::Old => "old",
                DiffPanelFocus::New => "new",
                DiffPanelFocus::None => "new",
            },
        }
    }

    /// Get the line range display string
    pub fn line_range_display(&self) -> String {
        match &self.target {
            AnnotationTarget::File => String::new(),
            AnnotationTarget::LineRange { start_line, end_line, .. } => {
                if start_line == end_line {
                    format!("L{}", start_line)
                } else {
                    format!("L{}-{}", start_line, end_line)
                }
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct TreeCache {
    pub old_file_trees: HashMap<String, Tree>,
    pub new_file_trees: HashMap<String, Tree>,
}

pub struct AppState {
    pub file_diffs: Vec<FileDiff>,
    /// Files that match the hide patterns. Empty while `show_hidden` is on.
    pub hidden_files: Vec<FileDiff>,
    pub show_hidden: bool,
    /// A footer message, such as "Copied 3 comments", and when it was set.
    notice: Option<(String, Instant)>,
    pub sidebar_items: Vec<SidebarItem>,
    pub sidebar_visible: Vec<usize>,
    pub collapsed_dirs: HashSet<String>,
    pub current_file: usize,
    pub sidebar_selected: usize,
    pub sidebar_scroll: usize,
    pub sidebar_h_scroll: u16,
    pub scroll: u16,
    pub h_scroll: u16,
    pub focused_panel: FocusedPanel,
    pub viewed_files: HashSet<usize>,
    /// Hunks marked as viewed, keyed by filename (stable across reloads).
    /// Values are hunk indices within that file's `find_hunk_starts` result.
    pub viewed_hunks: HashMap<String, HashSet<usize>>,
    pub show_sidebar: bool,
    /// A manual toggle takes precedence over auto-hiding on small terminals.
    pub sidebar_override: Option<bool>,
    pub settings: DiffViewSettings,
    pub diff_layout: DiffLayout,
    pub search_state: SearchState,
    pub needs_reload: bool,
    pub watching: bool,
    pub focused_hunk: Option<usize>,
    // Annotation fields
    pub annotations: Vec<Annotation>,
    pub(super) annotation_next_id: u64,
    // Stacked mode fields
    pub stacked_mode: bool,
    pub stacked_commits: Vec<StackedCommitInfo>,
    pub current_commit_index: usize,
    pub(super) hidden_viewed: HashSet<String>,
    /// VCS backend name ("git" or "jj")
    pub vcs_name: &'static str,
    /// The commit reference used to open the diff (e.g., "HEAD~2..HEAD", "main..feature")
    pub diff_reference: Option<String>,
    // Selection state
    /// Which panel has selection focus
    pub diff_panel_focus: DiffPanelFocus,
    /// Current text selection
    pub selection: Selection,
    /// Whether a mouse drag is in progress
    pub is_dragging: bool,
    /// Whether to show the selection action tooltip
    pub show_selection_tooltip: bool,
    // Cached diff computation
    /// Cached side_by_side diff for current file (invalidated on file change)
    pub(super) folds: Folds,
    pub wrap_offset: usize,
    cached_side_by_side: Option<(usize, Vec<DiffLine>)>,
    /// Cached hunk starts for current file
    cached_hunks: Option<(usize, Vec<usize>)>,
    /// Cached total line count for current file (avoids recomputing diff for max_scroll)
    cached_total_lines: Option<(usize, usize)>,
    /// Cached syntax highlighters for current file (avoids re-parsing with tree-sitter every frame)
    cached_highlighters: Option<(usize, FileHighlighter, FileHighlighter)>,
    /// Cached parsed syntax tree
    pub cached_trees: TreeCache,
    /// Whether search matches need to be recomputed
    search_dirty: bool,
    /// Number of non-content rows at the top of the rendered diff (context lines + file annotations).
    /// Set by render_diff each frame, used by mouse handlers for coordinate mapping.
    pub content_row_offset: usize,
    /// Annotation overlay gaps within the content area. Each entry is
    /// `(content_line_after, gap_height)` where `content_line_after` is the 0-based
    /// visible content line index after which an overlay gap of `gap_height` rows appears.
    /// Used by mouse handlers to correctly map screen rows to side_by_side indices.
    pub annotation_overlay_gaps: Vec<(usize, usize)>,
    /// Screen rectangles of currently-rendered annotation overlays.
    /// Set by render_diff each frame; used by mouse handlers to open the inline
    /// editor when the user clicks an existing annotation.
    pub annotation_rects: Vec<(u64, ratatui::layout::Rect)>,
    /// Screen rectangle of the active inline annotation editor, when present.
    /// Set by render_diff each frame; used by mouse handlers to detect clicks
    /// outside the editor (save if non-empty, cancel if empty).
    pub editor_rect: Option<ratatui::layout::Rect>,
    /// Total added lines across all files in the current diff. Recomputed on reload.
    pub total_added: usize,
    /// Total removed lines across all files in the current diff. Recomputed on reload.
    pub total_removed: usize,
}

fn compute_total_line_stats(file_diffs: &[FileDiff]) -> (usize, usize) {
    let mut added = 0usize;
    let mut removed = 0usize;
    for diff in file_diffs {
        if diff.is_binary {
            continue;
        }
        let (a, r) = count_added_removed(&diff.old_content, &diff.new_content);
        added += a;
        removed += r;
    }
    (added, removed)
}

impl AppState {
    pub fn new(file_diffs: Vec<FileDiff>, focus_file: Option<&str>) -> Self {
        let (file_diffs, hidden_files) = hide::partition(file_diffs);
        let sidebar_items = build_file_tree(&file_diffs);
        let collapsed_dirs = HashSet::new();
        let sidebar_visible = build_sidebar_visible_indices(&sidebar_items, &collapsed_dirs);
        let (sidebar_selected, current_file) = if let Some(focus_path) = focus_file {
            if let Some(file_idx) = file_diffs.iter().position(|f| f.filename == focus_path) {
                let sidebar_idx = sidebar_visible
                    .iter()
                    .position(|&idx| {
                        matches!(sidebar_items[idx], SidebarItem::File { file_index, .. } if file_index == file_idx)
                    })
                    .unwrap_or(0);
                (sidebar_idx, file_idx)
            } else {
                eprintln!(
                    "\x1b[93mwarning:\x1b[0m --focus file '{}' not found in diff, using first file",
                    focus_path
                );
                Self::find_first_file(&sidebar_items, &sidebar_visible)
            }
        } else {
            Self::find_first_file(&sidebar_items, &sidebar_visible)
        };
        let settings = DiffViewSettings::default();
        let (total_added, total_removed) = compute_total_line_stats(&file_diffs);
        let (scroll, focused_hunk) = if !file_diffs.is_empty() && current_file < file_diffs.len() {
            let diff = &file_diffs[current_file];
            let side_by_side =
                compute_side_by_side(&diff.old_content, &diff.new_content, settings.tab_width);
            let hunks = find_hunk_starts(&side_by_side);
            let scroll = hunks
                .first()
                .map(|&h| (h as u16).saturating_sub(5))
                .unwrap_or(0);
            let focused = if hunks.is_empty() { None } else { Some(0) };
            (scroll, focused)
        } else {
            (0, None)
        };

        Self {
            file_diffs,
            hidden_files,
            show_hidden: false,
            notice: None,
            sidebar_items,
            sidebar_visible,
            collapsed_dirs,
            current_file,
            sidebar_selected,
            sidebar_scroll: 0,
            sidebar_h_scroll: 0,
            scroll,
            h_scroll: 0,
            focused_panel: FocusedPanel::default(),
            viewed_files: HashSet::new(),
            viewed_hunks: HashMap::new(),
            show_sidebar: true,
            sidebar_override: None,
            settings,
            diff_layout: DiffLayout::default(),
            search_state: SearchState::default(),
            needs_reload: false,
            watching: false,
            focused_hunk,
            annotations: Vec::new(),
            annotation_next_id: 0,
            stacked_mode: false,
            stacked_commits: Vec::new(),
            current_commit_index: 0,
            hidden_viewed: HashSet::new(),
            vcs_name: "git", // Default, will be set by caller
            diff_reference: None,
            diff_panel_focus: DiffPanelFocus::default(),
            selection: Selection::default(),
            is_dragging: false,
            show_selection_tooltip: false,
            folds: Folds::default(),
            wrap_offset: 0,
            cached_side_by_side: None,
            cached_hunks: None,
            cached_total_lines: None,
            cached_highlighters: None,
            cached_trees: TreeCache::default(),
            search_dirty: true,
            content_row_offset: 0,
            annotation_overlay_gaps: Vec::new(),
            annotation_rects: Vec::new(),
            editor_rect: None,
            total_added,
            total_removed,
        }
    }

    fn find_first_file(sidebar_items: &[SidebarItem], sidebar_visible: &[usize]) -> (usize, usize) {
        for (visible_idx, &item_idx) in sidebar_visible.iter().enumerate() {
            if let SidebarItem::File { file_index, .. } = &sidebar_items[item_idx] {
                return (visible_idx, *file_index);
            }
        }
        (0, 0)
    }

    pub fn get_hunks(&mut self) -> &[usize] {
        self.ensure_cache();
        self.hunks_ref()
    }

    pub fn configure_layout(&mut self, width: u16, options: &super::DiffOptions) {
        self.settings.mobile = options.mobile || (!options.no_mobile && width < 64);
        self.settings.wrap = options.wrap || self.settings.mobile;
        self.adapt_layout(width);
    }

    pub fn automatic_layout(&self, width: u16) -> DiffLayout {
        if self.settings.mobile {
            DiffLayout::Unified
        } else {
            DiffLayout::adaptive(width, self.show_sidebar)
        }
    }

    pub(super) fn adapt_layout(&mut self, width: u16) {
        self.show_sidebar = !self.settings.mobile && self.sidebar_override.unwrap_or(width >= 64);
        if !self.show_sidebar {
            self.focused_panel = FocusedPanel::DiffView;
        }
        if matches!(self.diff_layout, DiffLayout::Split | DiffLayout::Unified) {
            self.set_layout(self.automatic_layout(width));
        }
    }

    pub fn set_layout(&mut self, layout: DiffLayout) {
        if self.diff_layout == layout {
            return;
        }
        let reflow = (layout == DiffLayout::Unified) != (self.diff_layout == DiffLayout::Unified);
        self.search_dirty = true;
        if reflow && !self.file_diffs.is_empty() {
            self.ensure_cache();
            let rows = self.side_by_side_ref();
            let anchor = LineAnchor::at(rows, self.scroll as usize);
            let selected = |index: usize| {
                let panel = self.selection.panel;
                rows.get(index)?
                    .line_number(panel)
                    .map(|number| LineAnchor { panel, number })
            };
            let endpoints =
                selected(self.selection.anchor.line).zip(selected(self.selection.head.line));
            self.diff_layout = layout;
            self.cached_side_by_side = None;
            self.ensure_cache();
            let rows = self.side_by_side_ref();
            let scroll = anchor.and_then(|a| a.index(rows));
            let selection = endpoints.and_then(|(a, b)| a.index(rows).zip(b.index(rows)));
            self.scroll = scroll.unwrap_or(0).min(u16::MAX as usize) as u16;
            if let Some((a, b)) = selection {
                self.selection.anchor.line = a;
                self.selection.head.line = b;
            } else {
                self.clear_selection();
            }
        } else {
            self.diff_layout = layout;
        }
    }

    /// Ensure the side_by_side and hunk caches are populated for the current file.
    /// Call this before using `side_by_side_ref()` or `hunks_ref()`.
    pub fn ensure_cache(&mut self) {
        if self.file_diffs.is_empty() {
            return;
        }
        let current = self.current_file;
        let needs_recompute = match &self.cached_side_by_side {
            Some((cached_file, _)) => *cached_file != current,
            None => true,
        };
        if needs_recompute {
            let diff = &self.file_diffs[current];
            let sbs = compute_rows(
                &diff.old_content,
                &diff.new_content,
                self.settings.tab_width,
                self.diff_layout == DiffLayout::Unified,
            );
            let hnks = find_hunk_starts(&sbs);
            let total = sbs.len();
            self.folds = Folds::default();
            self.cached_side_by_side = Some((current, sbs));
            self.cached_hunks = Some((current, hnks));
            self.cached_total_lines = Some((current, total));
            let filename = self.file_diffs[current].filename.clone();
            let old_source = &self.file_diffs[current].old_content;
            let new_source = &self.file_diffs[current].new_content;
            let Some(lang_ctx) = get_language_context(&filename) else {
                return;
            };
            let mut parser = Parser::new();
            if parser.set_language(&lang_ctx.language).is_ok() {
                let old_tree = self.cached_trees.old_file_trees.get(&filename);
                if let Some(tree) = parser.parse(old_source, old_tree) {
                    self.cached_trees
                        .old_file_trees
                        .insert(filename.clone(), tree);
                }
                let new_tree = self.cached_trees.new_file_trees.get(&filename);
                if let Some(tree) = parser.parse(new_source, new_tree) {
                    self.cached_trees.new_file_trees.insert(filename, tree);
                }
            }
        }
    }

    pub fn prepare_folds(&mut self, compact: bool) {
        let enabled = compact
            && self.settings.mobile
            && self.diff_layout == DiffLayout::Unified
            && !self.search_state.is_active()
            && !self.search_state.has_query();
        if enabled && !self.folds.enabled() {
            self.folds = Folds::new(
                self.side_by_side_ref(),
                &self.annotations,
                &self.file_diffs[self.current_file].filename,
            );
        } else if !enabled {
            self.folds = Folds::default();
        }
    }

    // Mobile scrolls by visual rows. A single long import or literal can
    // fill more than a screen, even when it is the last line in the file.
    fn row_height(&self, width: u16) -> usize {
        let lines = self.side_by_side_ref();
        let row = self.scroll as usize;
        if self.folds.count(self.folds.index(row)) > 1 {
            return 1;
        }
        let Some(line) = lines.get(row) else {
            return 1;
        };
        let layout = self
            .diff_layout
            .for_file(&self.file_diffs[self.current_file]);
        let source = match layout {
            DiffLayout::OldOnly => line.old_line.as_ref(),
            DiffLayout::NewOnly => line.new_line.as_ref(),
            _ => line.new_line.as_ref().or(line.old_line.as_ref()),
        };
        let Some((_, text)) = source else {
            return 1;
        };
        // Two borders, focus indicator, line number, optional +/- and two spaces.
        let overhead = 5
            + self.settings.number_width(lines.len())
            + usize::from(layout == DiffLayout::Unified);
        super::render::wrapped_height(text, (width as usize).saturating_sub(overhead))
    }

    pub fn scroll_to(&mut self, row: u16) {
        self.scroll = row;
        self.wrap_offset = 0;
    }

    pub fn scroll_by(&mut self, delta: isize, max: usize, width: u16) {
        if !self.settings.mobile {
            self.scroll = self.folds.moved(self.scroll, delta, max);
            return;
        }
        let mut remaining = delta.unsigned_abs();
        while remaining > 0 {
            if delta > 0 {
                let height = self.row_height(width);
                let step = (height - 1).saturating_sub(self.wrap_offset).min(remaining);
                self.wrap_offset += step;
                remaining -= step;
                if remaining == 0 {
                    break;
                }
                let next = self.folds.moved(self.scroll, 1, max);
                if next <= self.scroll {
                    break;
                }
                self.scroll = next;
                self.wrap_offset = 0;
            } else {
                let step = self.wrap_offset.min(remaining);
                self.wrap_offset -= step;
                remaining -= step;
                if remaining == 0 || self.folds.index(self.scroll as usize) == 0 {
                    break;
                }
                self.scroll = self.folds.moved(self.scroll, -1, max);
                self.wrap_offset = self.row_height(width) - 1;
            }
            remaining -= 1;
        }
    }

    /// Get an immutable reference to the cached side_by_side data.
    /// Must call `ensure_cache()` first.
    pub fn side_by_side_ref(&self) -> &[DiffLine] {
        match &self.cached_side_by_side {
            Some((_, ref data)) => data,
            None => &[],
        }
    }

    /// Get an immutable reference to the cached hunk starts.
    /// Must call `ensure_cache()` first.
    pub fn hunks_ref(&self) -> &[usize] {
        match &self.cached_hunks {
            Some((_, ref data)) => data,
            None => &[],
        }
    }

    /// Ensure cache is populated and update search matches.
    /// Combines the mutable cache population with search update to avoid borrow conflicts.
    pub fn update_search_matches(&mut self) {
        self.ensure_cache();
        if self.search_dirty {
            let sbs = match &self.cached_side_by_side {
                Some((_, data)) => data.as_slice(),
                None => &[],
            };
            self.search_state.update_matches(sbs, self.diff_layout);
            self.search_dirty = false;
        }
    }

    /// Mark search matches as needing recomputation
    pub fn mark_search_dirty(&mut self) {
        self.search_dirty = true;
    }

    /// Get the cached total line count for the current file.
    /// Ensures cache is populated first.
    pub fn total_lines(&mut self) -> usize {
        self.ensure_cache();
        self.cached_total_lines
            .as_ref()
            .map(|(_, n)| *n)
            .unwrap_or(0)
    }

    /// Get cached FileHighlighters for the current file, creating them if needed.
    /// Returns (old_highlighter, new_highlighter).
    pub fn get_highlighters(&mut self) -> (&FileHighlighter, &FileHighlighter) {
        let current = self.current_file;
        let needs_recompute = match &self.cached_highlighters {
            Some((cached_file, _, _)) => *cached_file != current,
            None => true,
        };
        if needs_recompute {
            let diff = &self.file_diffs[current];
            let old_hl = FileHighlighter::new(&diff.old_content, &diff.filename);
            let new_hl = FileHighlighter::new(&diff.new_content, &diff.filename);
            self.cached_highlighters = Some((current, old_hl, new_hl));
        }
        let (_, old_hl, new_hl) = self.cached_highlighters.as_ref().unwrap();
        (old_hl, new_hl)
    }

    /// Get cached highlighters without triggering recompute.
    /// Must call get_highlighters() at least once first for current file.
    pub fn highlighters_ref(&self) -> Option<(&FileHighlighter, &FileHighlighter)> {
        self.cached_highlighters
            .as_ref()
            .map(|(_, old_hl, new_hl)| (old_hl, new_hl))
    }

    /// Invalidate the cache (call when file changes)
    pub fn invalidate_cache(&mut self) {
        self.folds = Folds::default();
        self.wrap_offset = 0;
        self.cached_side_by_side = None;
        self.cached_hunks = None;
        self.cached_total_lines = None;
        self.cached_highlighters = None;
        self.search_dirty = true;
        self.content_row_offset = 0;
        self.annotation_overlay_gaps.clear();
        self.annotation_rects.clear();
        self.editor_rect = None;
    }

    /// Adjust a screen-relative content row for annotation overlay gaps.
    /// Returns `Some(adjusted_content_y)` for content rows, or `None` if the
    /// click landed inside an annotation overlay.
    pub fn adjust_for_overlay_gaps(&self, content_y: usize) -> Option<usize> {
        let mut cumulative = 0;
        for &(after_line, gap_height) in &self.annotation_overlay_gaps {
            let gap_screen_start = after_line + 1 + cumulative;
            let gap_screen_end = gap_screen_start + gap_height;
            if content_y < gap_screen_start {
                break; // Before this gap
            }
            if content_y < gap_screen_end {
                return None; // Inside an overlay gap
            }
            cumulative += gap_height;
        }
        Some(content_y - cumulative)
    }

    /// Like `adjust_for_overlay_gaps`, but if the position is inside a gap,
    /// returns the content line just before the gap instead of None.
    /// Used for drag operations where we always need a valid line.
    pub fn adjust_for_overlay_gaps_clamped(&self, content_y: usize) -> usize {
        let mut cumulative = 0;
        for &(after_line, gap_height) in &self.annotation_overlay_gaps {
            let gap_screen_start = after_line + 1 + cumulative;
            let gap_screen_end = gap_screen_start + gap_height;
            if content_y < gap_screen_start {
                break;
            }
            if content_y < gap_screen_end {
                return after_line; // Map to the content line just before the gap
            }
            cumulative += gap_height;
        }
        content_y - cumulative
    }

    /// Clear all selection state
    pub fn clear_selection(&mut self) {
        self.diff_panel_focus = DiffPanelFocus::None;
        self.selection = Selection::default();
        self.is_dragging = false;
        self.show_selection_tooltip = false;
    }

    /// Start a new selection
    pub fn start_selection(&mut self, panel: DiffPanelFocus, pos: CursorPosition, mode: SelectionMode) {
        self.diff_panel_focus = panel;
        self.selection = Selection {
            panel,
            anchor: pos,
            head: pos,
            mode,
        };
        self.is_dragging = true;
    }

    /// Extend the current selection to a new position
    pub fn extend_selection(&mut self, pos: CursorPosition) {
        if self.is_dragging {
            self.selection.head = pos;
        }
    }

    /// End the drag operation but keep the selection
    pub fn end_drag(&mut self) {
        self.is_dragging = false;
        // Show tooltip only if there's an actual selection (not just a click)
        if self.selection.is_active() && self.selection.anchor != self.selection.head {
            self.show_selection_tooltip = true;
        }
    }

    /// Set the VCS backend name
    pub fn set_vcs_name(&mut self, name: &'static str) {
        self.vcs_name = name;
    }

    pub fn sidebar_visible_len(&self) -> usize {
        self.sidebar_visible.len()
    }

    pub fn sidebar_item_at_visible(&self, visible_index: usize) -> Option<&SidebarItem> {
        self.sidebar_visible
            .get(visible_index)
            .and_then(|idx| self.sidebar_items.get(*idx))
    }

    pub fn sidebar_visible_index_for_file(&self, file_index: usize) -> Option<usize> {
        self.sidebar_visible.iter().position(|idx| {
            matches!(self.sidebar_items[*idx], SidebarItem::File { file_index: fi, .. } if fi == file_index)
        })
    }

    pub fn sidebar_visible_index_for_dir(&self, dir_path: &str) -> Option<usize> {
        self.sidebar_visible.iter().position(|idx| {
            matches!(&self.sidebar_items[*idx], SidebarItem::Directory { path, .. } if path == dir_path)
        })
    }

    pub fn rebuild_sidebar_visible(&mut self) {
        let existing_dirs: HashSet<String> = self
            .sidebar_items
            .iter()
            .filter_map(|item| match item {
                SidebarItem::Directory { path, .. } => Some(path.clone()),
                _ => None,
            })
            .collect();
        self.collapsed_dirs
            .retain(|path| existing_dirs.contains(path));
        self.sidebar_visible =
            build_sidebar_visible_indices(&self.sidebar_items, &self.collapsed_dirs);

        if self.sidebar_visible.is_empty() {
            self.sidebar_selected = 0;
            self.sidebar_scroll = 0;
            return;
        }

        if let Some(idx) = self.sidebar_visible_index_for_file(self.current_file) {
            self.sidebar_selected = idx;
        } else if self.sidebar_selected >= self.sidebar_visible.len() {
            self.sidebar_selected = self.sidebar_visible.len() - 1;
        }

        if self.sidebar_scroll >= self.sidebar_visible.len() {
            self.sidebar_scroll = self.sidebar_visible.len() - 1;
        }
    }

    pub fn toggle_directory(&mut self, dir_path: &str) {
        let selected_item = self.sidebar_item_at_visible(self.sidebar_selected).cloned();
        let collapsing = !self.collapsed_dirs.contains(dir_path);

        if collapsing {
            self.collapsed_dirs.insert(dir_path.to_string());
        } else {
            self.collapsed_dirs.remove(dir_path);
        }

        self.rebuild_sidebar_visible();

        if collapsing {
            if let Some(item) = &selected_item {
                let path = sidebar_item_path(item);
                if is_child_path(path, dir_path) {
                    if let Some(idx) = self.sidebar_visible_index_for_dir(dir_path) {
                        self.sidebar_selected = idx;
                        return;
                    }
                }
            }
        }

        if let Some(item) = selected_item {
            match item {
                SidebarItem::Directory { path, .. } => {
                    if let Some(idx) = self.sidebar_visible_index_for_dir(&path) {
                        self.sidebar_selected = idx;
                    }
                }
                SidebarItem::File { file_index, .. } => {
                    if let Some(idx) = self.sidebar_visible_index_for_file(file_index) {
                        self.sidebar_selected = idx;
                    }
                }
            }
        }
    }

    pub fn reveal_file(&mut self, file_index: usize) {
        if file_index >= self.file_diffs.len() {
            return;
        }
        let path = self.file_diffs[file_index].filename.clone();
        let parts: Vec<&str> = path.split('/').collect();
        if parts.len() > 1 {
            for i in 0..parts.len() - 1 {
                let dir_path = parts[..=i].join("/");
                self.collapsed_dirs.remove(&dir_path);
            }
        }
        self.rebuild_sidebar_visible();
        if let Some(idx) = self.sidebar_visible_index_for_file(file_index) {
            self.sidebar_selected = idx;
        }
    }

    /// Set the diff reference string (e.g., "HEAD~2..HEAD")
    pub fn set_diff_reference(&mut self, reference: Option<String>) {
        self.diff_reference = reference;
    }

    /// Initialize stacked mode with commits
    pub fn init_stacked_mode(&mut self, commits: Vec<StackedCommitInfo>) {
        self.stacked_mode = true;
        self.stacked_commits = commits;
        self.current_commit_index = 0;
    }

    /// Get the current commit info if in stacked mode
    pub fn current_commit(&self) -> Option<&StackedCommitInfo> {
        if self.stacked_mode {
            self.stacked_commits.get(self.current_commit_index)
        } else {
            None
        }
    }

    pub(super) fn check_annotations(&mut self) {
        self.check_annotations_against(None);
    }

    // A checkpoint omits unchanged files. Their comments still belong to
    // the full review, so validate those against the original comparison.
    pub(super) fn check_annotations_against(&mut self, full: Option<&AppState>) {
        for note in &mut self.annotations {
            let file = self
                .file_diffs
                .iter()
                .chain(&self.hidden_files)
                .chain(
                    full.into_iter()
                        .flat_map(|s| s.file_diffs.iter().chain(&s.hidden_files)),
                )
                .find(|file| file.filename == note.filename);
            note.outdated = match file {
                None => true,
                Some(file) => note.target.source_hash(file) != note.source_hash,
            };
        }
    }

    /// Reload file diffs, optionally unmarking changed files from viewed set.
    /// Returns whether the comparison changed, ignoring unrelated watch events.
    pub fn reload(
        &mut self,
        file_diffs: Vec<FileDiff>,
        changed_files: Option<&HashSet<String>>,
    ) -> bool {
        // Store current state to preserve
        let old_filename = self
            .file_diffs
            .get(self.current_file)
            .map(|f| f.filename.clone());
        let old_scroll = self.scroll;
        let previous = self
            .file_diffs
            .iter()
            .chain(&self.hidden_files)
            .map(|file| (file.filename.as_str(), file))
            .collect::<HashMap<_, _>>();
        let old_h_scroll = self.h_scroll;

        // Convert viewed_files indices to filenames (to handle index changes after reload)
        let mut viewed_filenames: HashSet<String> = self
            .viewed_files
            .iter()
            .filter_map(|&idx| self.file_diffs.get(idx).map(|f| f.filename.clone()))
            .collect();

        viewed_filenames.extend(self.hidden_viewed.drain());
        // Refreshes can also come from the index or a manual reload, without
        // a per-path watcher event. Don't carry marks onto a different diff.
        let mut changed = previous.len() != file_diffs.len();
        for file in &file_diffs {
            if previous.get(file.filename.as_str()).is_none_or(|old| {
                old.old_content != file.old_content
                    || old.new_content != file.new_content
                    || old.status != file.status
            }) {
                changed = true;
                viewed_filenames.remove(&file.filename);
                self.viewed_hunks.remove(&file.filename);
            }
        }

        // Remove changed files from viewed set
        if let Some(changed) = changed_files {
            for filename in changed {
                viewed_filenames.remove(filename);
                self.viewed_hunks.remove(filename);
            }
        }

        let file_diffs = if self.show_hidden {
            self.hidden_files.clear();
            file_diffs
        } else {
            let (shown, hidden) = hide::partition(file_diffs);
            self.hidden_files = hidden;
            shown
        };
        self.file_diffs = file_diffs;
        let (total_added, total_removed) = compute_total_line_stats(&self.file_diffs);
        self.total_added = total_added;
        self.total_removed = total_removed;
        self.sidebar_items = build_file_tree(&self.file_diffs);

        self.check_annotations();
        let filenames: HashSet<&str> = self
            .file_diffs
            .iter()
            .chain(&self.hidden_files)
            .map(|f| f.filename.as_str())
            .collect();
        self.viewed_hunks
            .retain(|fname, _| filenames.contains(fname.as_str()));
        self.hidden_viewed = self
            .hidden_files
            .iter()
            .filter(|file| viewed_filenames.contains(&file.filename))
            .map(|file| file.filename.clone())
            .collect();

        // Convert viewed filenames back to indices in the new file_diffs
        self.viewed_files = self
            .file_diffs
            .iter()
            .enumerate()
            .filter(|(_, f)| viewed_filenames.contains(&f.filename))
            .map(|(i, _)| i)
            .collect();

        // Preserve current file selection
        if let Some(name) = old_filename {
            self.current_file = self
                .file_diffs
                .iter()
                .position(|f| f.filename == name)
                .unwrap_or(0);
        }
        if self.current_file >= self.file_diffs.len() && !self.file_diffs.is_empty() {
            self.current_file = self.file_diffs.len() - 1;
        }

        self.rebuild_sidebar_visible();

        self.needs_reload = false;
        self.invalidate_cache(); // Clear cache after reload

        // Preserve scroll position instead of resetting
        if !self.file_diffs.is_empty() {
            // Keep the old scroll position, but clamp to valid range
            let total = self.total_lines();
            let max_scroll = total.saturating_sub(10);
            self.scroll = old_scroll.min(max_scroll as u16);
            self.h_scroll = old_h_scroll;
        }
        changed
    }

    /// Shows or hides the files that match the hide patterns.
    pub fn toggle_hidden(&mut self) {
        self.show_hidden = !self.show_hidden;
        let all = self
            .file_diffs
            .iter()
            .chain(&self.hidden_files)
            .cloned()
            .collect();
        self.reload(all, None);
    }

    pub fn select_file(&mut self, file_index: usize) {
        self.current_file = file_index;
        if self.diff_layout != DiffLayout::Unified {
            self.diff_layout = DiffLayout::Split;
        }
        self.clear_selection(); // Clear selection when changing files
        self.invalidate_cache(); // Clear cache for new file

        // Use cached computation
        let hunks = self.get_hunks().to_vec();
        self.scroll = hunks
            .first()
            .map(|&h| (h as u16).saturating_sub(5))
            .unwrap_or(0);
        self.h_scroll = 0;
        self.focused_hunk = if hunks.is_empty() { None } else { Some(0) };
    }

    /// Get annotation by id
    pub fn get_annotation_by_id(&self, id: u64) -> Option<&Annotation> {
        self.annotations.iter().find(|a| a.id == id)
    }

    /// Get all annotations for a file
    #[allow(dead_code)]
    pub fn get_annotations_for_file(&self, filename: &str) -> Vec<&Annotation> {
        self.annotations
            .iter()
            .filter(|a| a.filename == filename)
            .collect()
    }

    /// Add a new annotation, returns its id
    pub fn add_annotation(&mut self, filename: String, target: AnnotationTarget, content: String, created_at: SystemTime) -> u64 {
        let id = self.annotation_next_id;
        self.annotation_next_id += 1;
        let source_hash = self
            .file_diffs
            .iter()
            .find(|f| f.filename == filename)
            .and_then(|f| target.source_hash(f));
        self.annotations.push(Annotation {
            id,
            source_hash,
            outdated: false,
            filename,
            target,
            content,
            created_at,
        });
        id
    }

    /// Update an existing annotation's content
    pub fn update_annotation(&mut self, id: u64, content: String) {
        if let Some(ann) = self.annotations.iter_mut().find(|a| a.id == id) {
            ann.content = content;
        }
    }

    /// Remove an annotation by id
    pub fn remove_annotation(&mut self, id: u64) {
        self.annotations.retain(|a| a.id != id);
    }

    /// Formats comments and their code snippets as Markdown, sorted by file and line.
    pub fn format_annotations_for_export(&self, comparison: &str) -> String {
        let start_line = |ann: &Annotation| match ann.target {
            AnnotationTarget::File => 0,
            AnnotationTarget::LineRange { start_line, .. } => start_line,
        };
        let mut annotations: Vec<&Annotation> = self.annotations.iter().collect();
        annotations.sort_by(|a, b| {
            a.filename
                .cmp(&b.filename)
                .then(start_line(a).cmp(&start_line(b)))
        });

        let mut result = format!("# Review comments on {}\n", comparison);
        for ann in annotations {
            result.push('\n');
            if ann.outdated {
                result.push_str(&format!(
                    "## {} {} (outdated, {} version)\n\n",
                    ann.filename,
                    ann.line_range_display(),
                    ann.target_label()
                ));
                result.push_str(ann.content.trim_end());
                result.push('\n');
                continue;
            }
            match &ann.target {
                AnnotationTarget::File => {
                    result.push_str(&format!("## {} (whole file)\n\n", ann.filename));
                }
                AnnotationTarget::LineRange {
                    panel,
                    start_line,
                    end_line,
                } => {
                    let old = *panel == DiffPanelFocus::Old;
                    let lines = if start_line == end_line {
                        start_line.to_string()
                    } else {
                        format!("{}-{}", start_line, end_line)
                    };
                    let side = if old { " (old version)" } else { "" };
                    result.push_str(&format!("## {}:{}{}\n\n", ann.filename, lines, side));
                    if let Some(snippet) = self.code_snippet(&ann.filename, old, *start_line, *end_line)
                    {
                        result.push_str(&snippet);
                        result.push_str("\n\n");
                    }
                }
            }
            result.push_str(ann.content.trim_end());
            result.push('\n');
        }
        result
    }

    /// The lines `start..=end` of one side of a file, as a fenced code block.
    fn code_snippet(&self, filename: &str, old: bool, start: usize, end: usize) -> Option<String> {
        const MAX_LINES: usize = 30;
        let diff = self
            .file_diffs
            .iter()
            .chain(&self.hidden_files)
            .find(|d| d.filename == filename)?;
        let content = if old {
            &diff.old_content
        } else {
            &diff.new_content
        };
        let start = start.max(1);
        let lines: Vec<&str> = content
            .lines()
            .skip(start - 1)
            .take(end.saturating_sub(start) + 1)
            .collect();
        if lines.is_empty() {
            return None;
        }
        let body = lines[..lines.len().min(MAX_LINES)].join("\n");
        // A fence longer than any run of backticks in the code keeps the block whole.
        let longest_run = body
            .split(|c| c != '`')
            .map(str::len)
            .max()
            .unwrap_or(0);
        let fence = "`".repeat((longest_run + 1).max(3));
        let language = std::path::Path::new(filename)
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("");
        let mut snippet = format!("{fence}{language}\n{body}\n{fence}");
        if lines.len() > MAX_LINES {
            snippet.push_str(&format!("\n({} more lines)", lines.len() - MAX_LINES));
        }
        Some(snippet)
    }

    /// Shows a short message in the footer for a few seconds.
    pub fn set_notice(&mut self, text: impl Into<String>) {
        self.notice = Some((text.into(), Instant::now()));
    }

    pub fn notice(&self) -> Option<&str> {
        const NOTICE_DURATION: Duration = Duration::from_secs(3);
        self.notice
            .as_ref()
            .filter(|(_, shown_at)| shown_at.elapsed() < NOTICE_DURATION)
            .map(|(text, _)| text.as_str())
    }
}
pub fn adjust_scroll_to_line(
    line: usize,
    scroll: u16,
    visible_height: usize,
    max_scroll: usize,
) -> u16 {
    let margin = 10usize;
    let scroll_usize = scroll as usize;
    let content_height = visible_height.saturating_sub(2);

    let new_scroll = if line < scroll_usize + margin {
        line.saturating_sub(margin) as u16
    } else if line >= scroll_usize + content_height.saturating_sub(margin) {
        (line.saturating_sub(content_height.saturating_sub(margin).saturating_sub(1))) as u16
    } else {
        scroll
    };
    new_scroll.min(max_scroll as u16)
}

/// Adjust scroll for hunk focus - only scrolls if the hunk line is outside the viewport.
/// Uses a larger bottom margin to keep hunks visible with context below.
pub fn adjust_scroll_for_hunk(
    hunk_line: usize,
    scroll: u16,
    visible_height: usize,
    max_scroll: usize,
) -> u16 {
    let top_margin = 5usize;
    let bottom_margin = 25usize;
    let scroll_usize = scroll as usize;
    let content_height = visible_height.saturating_sub(2);

    // Check if hunk is above the viewport (with top margin)
    if hunk_line < scroll_usize + top_margin {
        return (hunk_line.saturating_sub(top_margin) as u16).min(max_scroll as u16);
    }

    // Check if hunk is below the viewport (with bottom margin)
    if hunk_line >= scroll_usize + content_height.saturating_sub(bottom_margin) {
        return (hunk_line.saturating_sub(
            content_height
                .saturating_sub(bottom_margin)
                .saturating_sub(1),
        ) as u16)
            .min(max_scroll as u16);
    }

    // Hunk is within viewport, don't scroll
    scroll
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::diff::types::FileStatus;

    fn make_file_diff(filename: &str) -> FileDiff {
        FileDiff {
            filename: filename.to_string(),
            old_content: String::new(),
            new_content: "content\n".to_string(),
            status: FileStatus::Added,
            is_binary: false,
        }
    }

    #[test]
    fn resize_preserves_source_line_selection_hunks_and_search() {
        let mut file = make_file_diff("a.txt");
        file.old_content = "old\ncontext\nremoved\n".into();
        file.new_content = "new\ncontext\nadded\n".into();
        let mut state = AppState::new(vec![file], None);
        state.scroll = 1;
        state.focused_hunk = Some(1);
        state
            .viewed_hunks
            .entry("a.txt".into())
            .or_default()
            .insert(0);
        state.start_selection(
            DiffPanelFocus::New,
            CursorPosition { line: 2, column: 0 },
            SelectionMode::Line,
        );
        state.end_drag();
        state.search_state.query = "context".into();
        state.adapt_layout(85);
        state.update_search_matches();
        assert_eq!(state.diff_layout, DiffLayout::Unified);
        assert_eq!(state.scroll, 2);
        assert_eq!(state.selection.anchor.line, 4);
        assert_eq!(state.search_state.match_count(), 1);
        assert_eq!(state.focused_hunk, Some(1));
        assert_eq!(state.hunks_ref(), [0, 3]);
        state.adapt_layout(160);
        state.update_search_matches();
        assert_eq!(state.diff_layout, DiffLayout::Split);
        assert_eq!(state.scroll, 1);
        assert_eq!(state.selection.anchor.line, 2);
        assert_eq!(state.search_state.match_count(), 2);
        assert!(state.viewed_hunks["a.txt"].contains(&0));
    }

    #[test]
    fn mobile_scroll_can_read_the_end_of_a_single_wrapped_line() {
        let mut file = make_file_diff("long.txt");
        file.new_content = "abcd".repeat(500);
        file.old_content.clear();
        let mut state = AppState::new(vec![file], None);
        state.configure_layout(36, &Default::default());
        state.ensure_cache();
        state.prepare_folds(true);
        state.scroll_by(200, 0, 36);
        assert_eq!(state.scroll, 0);
        assert!(state.wrap_offset > 43);
        state.scroll_by(-200, 0, 36);
        assert_eq!(state.wrap_offset, 0);
    }

    #[test]
    fn mobile_is_temporary_and_keeps_the_desktop_preferences() {
        let mut state = AppState::new(vec![], None);
        let mut options = super::super::DiffOptions::default();
        state.sidebar_override = Some(true);
        state.configure_layout(63, &options);
        assert!(state.settings.mobile && state.settings.wrap && !state.show_sidebar);
        state.configure_layout(64, &options);
        assert!(!state.settings.mobile && !state.settings.wrap && state.show_sidebar);
        options.mobile = true;
        state.configure_layout(175, &options);
        assert_eq!(state.diff_layout, DiffLayout::Unified);
        assert!(!state.show_sidebar);
        options.mobile = false;
        options.no_mobile = true;
        options.wrap = true;
        state.configure_layout(50, &options);
        assert!(state.settings.wrap && state.show_sidebar && !state.settings.mobile);
    }

    #[test]
    fn layout_respects_available_width_and_manual_choices() {
        assert_eq!(DiffLayout::adaptive(99, false), DiffLayout::Unified);
        assert_eq!(DiffLayout::adaptive(100, false), DiffLayout::Split);
        assert_eq!(DiffLayout::adaptive(120, true), DiffLayout::Unified);
        assert_eq!(DiffLayout::adaptive(140, true), DiffLayout::Split);
        let mut state = AppState::new(vec![], None);
        state.adapt_layout(50);
        assert!(!state.show_sidebar);
        state.adapt_layout(90);
        assert!(state.show_sidebar);
        state.set_layout(DiffLayout::OldOnly);
        state.sidebar_override = Some(false);
        state.adapt_layout(160);
        assert_eq!(state.diff_layout, DiffLayout::OldOnly);
        assert!(!state.show_sidebar);
        assert_eq!(
            DiffLayout::Unified.for_file(&make_file_diff("new")),
            DiffLayout::NewOnly
        );
    }

    #[test]
    fn export_lists_comments_by_file_and_line_with_their_code() {
        let diffs = vec![
            FileDiff {
                filename: "src/b.rs".to_string(),
                old_content: "old1\nold2\n".to_string(),
                new_content: "new1\nnew2\nnew3\n".to_string(),
                status: FileStatus::Modified,
                is_binary: false,
            },
            FileDiff {
                filename: "a.md".to_string(),
                old_content: String::new(),
                new_content: "x ``` y\n".to_string(),
                status: FileStatus::Added,
                is_binary: false,
            },
        ];
        let mut state = AppState::new(diffs, None);
        let lines = |panel, start_line, end_line| AnnotationTarget::LineRange {
            panel,
            start_line,
            end_line,
        };
        let mut add = |file: &str, target, text: &str| {
            state.add_annotation(file.to_string(), target, text.to_string(), SystemTime::now());
        };
        add("src/b.rs", lines(DiffPanelFocus::New, 2, 3), "Rename this.");
        add("a.md", lines(DiffPanelFocus::New, 1, 1), "Fence check.");
        add("src/b.rs", lines(DiffPanelFocus::Old, 1, 1), "Why remove?");
        add("a.md", AnnotationTarget::File, "Add a title.\n");

        assert_eq!(
            state.format_annotations_for_export("main...feature"),
            "# Review comments on main...feature

## a.md (whole file)

Add a title.

## a.md:1

````md
x ``` y
````

Fence check.

## src/b.rs:1 (old version)

```rs
old1
```

Why remove?

## src/b.rs:2-3

```rs
new2
new3
```

Rename this.
"
        );
    }

    #[test]
    fn test_focus_selects_matching_file() {
        let diffs = vec![
            make_file_diff("src/main.rs"),
            make_file_diff("src/lib.rs"),
            make_file_diff("README.md"),
        ];

        let state = AppState::new(diffs, Some("src/lib.rs"));

        assert_eq!(state.file_diffs[state.current_file].filename, "src/lib.rs");
    }

    #[test]
    fn test_focus_none_selects_first_file_in_sidebar() {
        let diffs = vec![make_file_diff("bbb.rs"), make_file_diff("aaa.rs")];

        let state = AppState::new(diffs, None);

        // Sidebar sorts alphabetically, so aaa.rs (index 1) appears first
        assert_eq!(state.file_diffs[state.current_file].filename, "aaa.rs");
    }

    #[test]
    fn test_focus_not_found_falls_back_to_first_in_sidebar() {
        let diffs = vec![make_file_diff("bbb.rs"), make_file_diff("aaa.rs")];

        let state = AppState::new(diffs, Some("nonexistent.rs"));

        // Falls back to first file in sorted sidebar order
        assert_eq!(state.file_diffs[state.current_file].filename, "aaa.rs");
    }

    #[test]
    fn test_focus_updates_sidebar_selection() {
        let diffs = vec![
            make_file_diff("aaa.rs"),
            make_file_diff("bbb.rs"),
            make_file_diff("ccc.rs"),
        ];

        let state = AppState::new(diffs, Some("ccc.rs"));

        if let Some(SidebarItem::File { file_index, .. }) = state.sidebar_item_at_visible(state.sidebar_selected) {
            assert_eq!(*file_index, state.current_file);
        } else {
            panic!("sidebar_selected should point to a file");
        }
    }

    #[test]
    fn test_focus_empty_diffs() {
        let diffs = vec![];

        let state = AppState::new(diffs, Some("any.rs"));

        assert_eq!(state.current_file, 0);
        assert!(state.file_diffs.is_empty());
    }
}
