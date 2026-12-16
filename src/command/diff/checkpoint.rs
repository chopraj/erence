//! In-memory comparisons. The ordinary review owns its own marks, scroll
//! position and saved state even while the much smaller delta is on screen.
use std::collections::{BTreeSet, HashMap, HashSet};

use super::git::{get_new_content, DiffRefs};
use super::review::Review;
use super::state::AppState;
use super::types::{is_binary_content, FileDiff, FileStatus};
use super::DiffOptions;
use crate::vcs::VcsBackend;

struct Snapshot {
    parent: Option<String>,
    files: HashMap<String, String>,
    manual: bool,
}

impl Snapshot {
    // Only modified files need to be held in memory. Previously clean files
    // can be read from the immutable parent, even after another commit.
    fn capture(state: &AppState, backend: &dyn VcsBackend, manual: bool) -> Self {
        Self {
            parent: backend.resolve_ref(backend.working_copy_parent_ref()).ok(),
            files: state
                .file_diffs
                .iter()
                .chain(&state.hidden_files)
                .map(|f| (f.filename.clone(), f.new_content.clone()))
                .collect(),
            manual,
        }
    }

    fn changes(
        &self,
        full: &AppState,
        options: &DiffOptions,
        backend: &dyn VcsBackend,
    ) -> Vec<FileDiff> {
        let refs = DiffRefs::from_options(options, backend);
        let current: HashMap<_, _> = full
            .file_diffs
            .iter()
            .chain(&full.hidden_files)
            .map(|file| (file.filename.as_str(), file))
            .collect();
        // Include files that reverted to clean or disappeared entirely.
        let mut names: BTreeSet<_> = self.files.keys().cloned().collect();
        names.extend(current.keys().map(|s| s.to_string()));
        if let Some(base) = &self.parent {
            let head = backend.working_copy_parent_ref();
            if !options.unstaged && backend.resolve_ref(head).ok().as_ref() != Some(base) {
                names.extend(
                    backend
                        .get_range_changed_files(base, head)
                        .unwrap_or_default(),
                );
            }
        }

        names
            .into_iter()
            .filter(|name| options.file.as_ref().is_none_or(|f| f.contains(name)))
            .filter_map(|filename| {
                let file = current.get(filename.as_str());
                let old_content = self.files.get(&filename).cloned().unwrap_or_else(|| {
                    if options.unstaged {
                        file.map(|f| f.old_content.clone()).unwrap_or_default()
                    } else {
                        self.parent
                            .as_ref()
                            .and_then(|base| {
                                backend
                                    .get_file_content_at_ref(base, filename.as_ref())
                                    .ok()
                            })
                            .unwrap_or_default()
                    }
                });
                let new_content = file
                    .map(|f| f.new_content.clone())
                    .unwrap_or_else(|| get_new_content(&filename, &refs, backend));
                if old_content == new_content {
                    return None;
                }
                let status = if old_content.is_empty() {
                    FileStatus::Added
                } else if new_content.is_empty() {
                    FileStatus::Deleted
                } else {
                    FileStatus::Modified
                };
                let is_binary = is_binary_content(&old_content) || is_binary_content(&new_content);
                Some(FileDiff {
                    filename,
                    old_content,
                    new_content,
                    status,
                    is_binary,
                })
            })
            .collect()
    }
}

#[derive(Default)]
pub(super) struct Checkpoint {
    baseline: Option<Snapshot>,
    full: Option<Box<AppState>>,
    delta_progress: Review,
    show_on_reload: bool,
    pub away: bool,
    pub pending_count: usize,
}

impl Checkpoint {
    pub fn active(&self) -> bool {
        self.full.is_some()
    }
    pub fn manual(&self) -> bool {
        self.baseline.as_ref().is_some_and(|s| s.manual)
    }
    pub fn available(&self) -> bool {
        self.baseline.is_some()
    }

    pub fn capture(&mut self, state: &mut AppState, backend: &dyn VcsBackend, manual: bool) {
        self.leave(state);
        self.baseline = Some(Snapshot::capture(state, backend, manual));
        self.delta_progress = Review::default();
        self.show_on_reload = false;
        self.pending_count = 0;
    }

    pub fn show(&mut self, state: &mut AppState) {
        self.show_on_reload = true;
        state.needs_reload = true;
    }

    // Keep annotations shared, but never write a delta's old-side hashes,
    // viewed indices, or cursor into the ordinary review's progress.
    pub fn ordinary<'a>(&'a mut self, state: &'a mut AppState) -> &'a mut AppState {
        let Some(full) = &mut self.full else {
            return state;
        };
        full.annotations.clone_from(&state.annotations);
        full.annotation_next_id = state.annotation_next_id;
        full.check_annotations();
        full.watching = state.watching;
        full.sidebar_override = state.sidebar_override;
        full
    }

    pub fn leave(&mut self, state: &mut AppState) {
        if self.active() {
            self.delta_progress.capture(state);
            self.ordinary(state);
            *state = *self.full.take().unwrap();
        }
        self.show_on_reload = false;
    }

    pub fn reset(&mut self, state: &mut AppState) {
        self.leave(state);
        *self = Self::default();
    }

    pub fn check_delta_comments(&self, state: &mut AppState) {
        if let Some(full) = self.full.as_deref() {
            state.check_annotations_against(Some(full));
        }
    }

    pub fn reload(
        &mut self,
        state: &mut AppState,
        files: Vec<FileDiff>,
        changed: Option<&HashSet<String>>,
        options: &DiffOptions,
        backend: &dyn VcsBackend,
    ) -> bool {
        let updated = self.ordinary(state).reload(files, changed);
        let Some(snapshot) = &self.baseline else {
            return updated;
        };
        if !self.show_on_reload && !self.active() && !self.away {
            return updated;
        }
        let full = self.full.as_deref().unwrap_or(state);
        let changes = snapshot.changes(full, options, backend);
        self.pending_count = changes.len();
        if self.active() {
            state.reload(changes, changed);
        } else if self.show_on_reload && !changes.is_empty() {
            let mut delta = AppState::new(changes, None);
            self.delta_progress.restore(&mut delta, None);
            delta.settings = state.settings.clone();
            delta.set_diff_reference(state.diff_reference.clone());
            delta.set_vcs_name(state.vcs_name);
            delta.watching = state.watching;
            delta.sidebar_override = state.sidebar_override;
            if delta.show_hidden != state.show_hidden {
                delta.toggle_hidden();
            }
            delta.annotations.clone_from(&state.annotations);
            delta.annotation_next_id = state.annotation_next_id;
            self.full = Some(Box::new(std::mem::replace(state, delta)));
        } else if self.show_on_reload {
            state.set_notice("No changes since checkpoint");
        }
        self.check_delta_comments(state);
        self.show_on_reload = false;
        updated
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::diff::git::load_file_diffs;
    use crate::command::diff::state::AnnotationTarget;
    use crate::vcs::test_utils::{git, RepoGuard};
    use crate::vcs::GitBackend;
    use std::fs;

    #[test]
    fn compares_dirty_files_reverts_deletions_and_new_files() {
        let repo = RepoGuard::new();
        let backend = GitBackend::new(&repo.dir).unwrap();
        let opts = DiffOptions::default();
        fs::write("README.md", "first edit").unwrap();
        fs::write("scratch", "temporary").unwrap();
        fs::write("same", "keep").unwrap();
        let mut state = AppState::new(load_file_diffs(&opts, &backend), None);
        let mut checkpoint = Checkpoint::default();
        checkpoint.capture(&mut state, &backend, false);
        fs::write("README.md", "second edit").unwrap();
        fs::remove_file("scratch").unwrap();
        fs::write("new", "added").unwrap();
        checkpoint.show(&mut state);
        checkpoint.reload(
            &mut state,
            load_file_diffs(&opts, &backend),
            None,
            &opts,
            &backend,
        );
        assert_eq!(state.file_diffs.len(), 3);
        assert_eq!(state.file_diffs[0].old_content, "first edit");
        assert_eq!(state.file_diffs[0].new_content, "second edit");
        assert_eq!(state.file_diffs[1].status, FileStatus::Added);
        assert_eq!(state.file_diffs[2].status, FileStatus::Deleted);
        fs::write("README.md", "hello\n").unwrap();
        checkpoint.reload(
            &mut state,
            load_file_diffs(&opts, &backend),
            None,
            &opts,
            &backend,
        );
        assert_eq!(state.file_diffs[0].old_content, "first edit");
        assert_eq!(state.file_diffs[0].new_content, "hello\n");
    }

    #[test]
    fn preserves_full_review_marks_and_delta_comments_across_toggles() {
        let repo = RepoGuard::new();
        let backend = GitBackend::new(&repo.dir).unwrap();
        let opts = DiffOptions::default();
        fs::write("a", "stable").unwrap();
        let mut state = AppState::new(load_file_diffs(&opts, &backend), None);
        state.viewed_files.insert(0);
        state.add_annotation(
            "a".into(),
            AnnotationTarget::File,
            "unchanged file".into(),
            std::time::SystemTime::now(),
        );
        let mut checkpoint = Checkpoint::default();
        checkpoint.capture(&mut state, &backend, true);
        checkpoint.show(&mut state);
        checkpoint.reload(
            &mut state,
            load_file_diffs(&opts, &backend),
            None,
            &opts,
            &backend,
        );
        assert!(!checkpoint.active());
        fs::write("b", "new").unwrap();
        checkpoint.show(&mut state);
        checkpoint.reload(
            &mut state,
            load_file_diffs(&opts, &backend),
            None,
            &opts,
            &backend,
        );
        assert!(checkpoint.active());
        assert!(state.viewed_files.is_empty());
        assert!(!state.annotations[0].outdated);
        state.add_annotation(
            "b".into(),
            AnnotationTarget::File,
            "review".into(),
            std::time::SystemTime::now(),
        );
        checkpoint.leave(&mut state);
        assert!(state
            .viewed_files
            .iter()
            .any(|i| state.file_diffs[*i].filename == "a"));
        assert_eq!(state.annotations[1].content, "review");
        assert_eq!(state.file_diffs.len(), 2);
    }

    #[test]
    fn changes_survive_a_commit_and_respect_filters() {
        let repo = RepoGuard::new();
        let backend = GitBackend::new(&repo.dir).unwrap();
        let options = DiffOptions {
            file: Some(vec!["README.md".into()]),
            ..Default::default()
        };
        let state = AppState::new(vec![], None);
        let snapshot = Snapshot::capture(&state, &backend, false);
        fs::write("README.md", "changed").unwrap();
        fs::write("ignored", "other change").unwrap();
        git(&repo.dir, &["add", "."]);
        git(&repo.dir, &["commit", "-m", "commit"]);
        let files = snapshot.changes(&state, &options, &backend);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].old_content, "hello\n");
        assert_eq!(files[0].new_content, "changed");
    }
}
