//! Local review progress. Persist source locations and hashes, never file bodies.
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::state::{Annotation, AppState};
use super::types::{FileDiff, LineAnchor};
use super::{DiffOptions, PrInfo};
use crate::vcs::VcsBackend;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Review {
    #[serde(skip)]
    path: Option<PathBuf>,
    // Non-stacked comparisons have a single page, keyed by the empty string.
    active: String,
    pages: HashMap<String, Progress>,
}

#[derive(Serialize, Deserialize)]
struct Progress {
    file: Option<String>,
    position: Option<LineAnchor>,
    h_scroll: u16,
    focused_hunk: Option<usize>,
    show_hidden: bool,
    sidebar_override: Option<bool>,
    annotations: Vec<Annotation>,
    marks: HashMap<String, Marks>,
}

#[derive(Serialize, Deserialize)]
struct Marks {
    digest: [u8; 32],
    viewed: bool,
    hunks: HashSet<usize>,
}

fn digest(file: &FileDiff) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update((file.old_content.len() as u64).to_le_bytes());
    hash.update(&file.old_content);
    hash.update(&file.new_content);
    hash.finalize().into()
}

fn review_key(
    root: &Path,
    vcs: &str,
    branch: &str,
    options: &DiffOptions,
    pr: Option<&PrInfo>,
) -> String {
    let mut files = options.file.clone().unwrap_or_default();
    files.sort();
    files.dedup();
    let scope = if let Some(pr) = pr {
        serde_json::json!(["pr", pr.repo_owner, pr.repo_name, pr.number])
    } else {
        serde_json::json!([
            branch,
            options.reference,
            options.staged,
            options.unstaged,
            options.stacked
        ])
    };
    let mut key = Sha256::new();
    key.update(root.as_os_str().as_encoded_bytes());
    key.update(serde_json::json!([vcs, scope, files]).to_string());
    format!("{:x}.json", key.finalize())
}

pub(super) fn state_home() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| dirs::home_dir().map(|p| p.join(".local/state")))
}

impl Review {
    pub fn path(
        options: &DiffOptions,
        pr: Option<&PrInfo>,
        backend: &dyn VcsBackend,
    ) -> Option<PathBuf> {
        if options.no_resume {
            return None;
        }
        let base = state_home()?;
        let cwd = std::env::current_dir().ok()?;
        let root = cwd
            .ancestors()
            .find(|dir| dir.join(".git").exists() || dir.join(".jj").exists())
            .unwrap_or(&cwd);
        let branch = backend
            .get_current_branch()
            .ok()
            .flatten()
            .or_else(|| backend.resolve_ref(backend.working_copy_parent_ref()).ok())
            .unwrap_or_default();
        Some(base.join("erence/reviews/v1").join(review_key(
            root,
            backend.name(),
            &branch,
            options,
            pr,
        )))
    }

    pub fn open(path: Option<PathBuf>, state: &mut AppState) -> Self {
        let Some(path) = path else {
            return Self::default();
        };
        match fs::read(&path) {
            Ok(bytes) => {
                if let Ok(mut review) = serde_json::from_slice::<Self>(&bytes) {
                    review.path = Some(path);
                    return review;
                }
                state.set_notice("Invalid saved review. Saving disabled.");
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Self {
                    path: Some(path),
                    ..Self::default()
                };
            }
            Err(e) => state.set_notice(format!("Could not load review: {e}")),
        }
        // Don't overwrite a review we couldn't read.
        Self::default()
    }

    pub fn active_commit(&self, state: &AppState) -> Option<usize> {
        state
            .stacked_commits
            .iter()
            .position(|commit| commit.commit_id == self.active)
    }

    pub fn capture(&mut self, state: &mut AppState) {
        let mut marks = HashMap::new();
        state.ensure_cache();
        let current = state.file_diffs.get(state.current_file);
        for (i, file) in state
            .file_diffs
            .iter()
            .chain(&state.hidden_files)
            .enumerate()
        {
            let viewed =
                state.viewed_files.contains(&i) || state.hidden_viewed.contains(&file.filename);
            let hunks = state.viewed_hunks.get(&file.filename);
            if viewed || hunks.is_some() || i == state.current_file {
                marks.insert(
                    file.filename.clone(),
                    Marks {
                        digest: digest(file),
                        viewed,
                        hunks: hunks.cloned().unwrap_or_default(),
                    },
                );
            }
        }
        self.active = state
            .current_commit()
            .map(|c| c.commit_id.clone())
            .unwrap_or_default();
        self.pages.insert(
            self.active.clone(),
            Progress {
                file: current.map(|file| file.filename.clone()),
                position: LineAnchor::at(state.side_by_side_ref(), state.scroll as usize),
                h_scroll: state.h_scroll,
                focused_hunk: state.focused_hunk,
                show_hidden: state.show_hidden,
                sidebar_override: state.sidebar_override,
                annotations: state.annotations.clone(),
                marks,
            },
        );
    }

    pub fn restore(&self, state: &mut AppState, focus: Option<&str>) {
        state.viewed_files.clear();
        state.viewed_hunks.clear();
        state.hidden_viewed.clear();
        state.annotations.clear();
        let id = state
            .current_commit()
            .map(|c| c.commit_id.as_str())
            .unwrap_or_default();
        let Some(saved) = self.pages.get(id) else {
            return;
        };
        if saved.show_hidden != state.show_hidden {
            state.toggle_hidden();
        }
        state.sidebar_override = saved.sidebar_override;
        state.annotations = saved.annotations.clone();
        // IDs only have to be unique in this session.
        for (i, note) in state.annotations.iter_mut().enumerate() {
            note.id = i as u64;
        }
        state.annotation_next_id = state.annotations.len() as u64;
        state.check_annotations();

        let mut same_file = false;
        for (i, file) in state
            .file_diffs
            .iter()
            .chain(&state.hidden_files)
            .enumerate()
        {
            let Some(marks) = saved.marks.get(&file.filename) else {
                continue;
            };
            if marks.digest != digest(file) {
                continue;
            }
            if marks.viewed {
                if i < state.file_diffs.len() {
                    state.viewed_files.insert(i);
                } else {
                    state.hidden_viewed.insert(file.filename.clone());
                }
            }
            if !marks.hunks.is_empty() {
                state
                    .viewed_hunks
                    .insert(file.filename.clone(), marks.hunks.clone());
            }
            same_file |= saved.file.as_ref() == Some(&file.filename);
        }

        let target = focus.or(saved.file.as_deref());
        if let Some(index) = state
            .file_diffs
            .iter()
            .position(|file| Some(file.filename.as_str()) == target)
        {
            state.reveal_file(index);
            state.select_file(index);
            if focus.is_none() && same_file {
                if let Some(row) = saved
                    .position
                    .and_then(|a| a.index(state.side_by_side_ref()))
                {
                    state.scroll = row.min(u16::MAX as usize) as u16;
                }
                state.h_scroll = saved.h_scroll;
                state.focused_hunk = saved.focused_hunk.filter(|&n| n < state.hunks_ref().len());
            }
        }
        let outdated = state
            .annotations
            .iter()
            .filter(|note| note.outdated)
            .count();
        if outdated > 0 {
            state.set_notice(format!("Review resumed · {outdated} outdated"));
        } else if same_file || !state.annotations.is_empty() || !state.viewed_files.is_empty() {
            state.set_notice("Review resumed");
        }
    }

    pub fn save(&mut self, state: &mut AppState) -> io::Result<()> {
        if self.path.is_none() {
            return Ok(());
        }
        self.capture(state);
        let path = self.path.as_ref().unwrap();
        let dir = path.parent().unwrap();
        fs::create_dir_all(dir)?;
        // Private permissions on Unix and atomic replacement, even across crashes.
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut tmp, self)?;
        tmp.persist(path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::diff::state::AnnotationTarget;
    use crate::command::diff::types::{DiffPanelFocus, FileStatus};
    use crate::vcs::StackedCommitInfo;
    use std::time::SystemTime;

    fn file(path: &str) -> FileDiff {
        FileDiff {
            filename: path.to_owned(),
            old_content: "old text\nsame\nold again\n".into(),
            new_content: "new text\nsame\nnew again\n".into(),
            status: FileStatus::Modified,
            is_binary: false,
        }
    }

    fn note(state: &mut AppState) -> u64 {
        state.add_annotation(
            state.file_diffs[state.current_file].filename.clone(),
            AnnotationTarget::LineRange {
                panel: DiffPanelFocus::New,
                start_line: 1,
                end_line: 1,
            },
            "Check this".into(),
            SystemTime::now(),
        )
    }

    #[test]
    fn resume_by_filename_and_source_position_across_widths() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("review.json");
        let mut state = AppState::new(vec![file("a"), file("b")], Some("b"));
        state.adapt_layout(80);
        state.scroll = 2; // unchanged line 2, below a deletion and an insertion
        state.h_scroll = 4;
        state.focused_hunk = Some(1);
        state.viewed_files.insert(0);
        state.viewed_hunks.entry("b".into()).or_default().insert(1);
        note(&mut state);
        let mut review = Review::open(Some(path.clone()), &mut state);
        review.save(&mut state).unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("new text"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        }

        let mut reopened = AppState::new(vec![file("b"), file("a")], None);
        let review = Review::open(Some(path), &mut reopened);
        review.restore(&mut reopened, None);
        assert_eq!(reopened.current_file, 0);
        assert_eq!(reopened.scroll, 1);
        assert_eq!(reopened.h_scroll, 4);
        assert_eq!(reopened.focused_hunk, Some(1));
        assert!(reopened.viewed_files.contains(&1));
        assert!(reopened.viewed_hunks["b"].contains(&1));
        assert_eq!(reopened.annotations[0].content, "Check this");
        assert!(!reopened.annotations[0].outdated);
        let next = note(&mut reopened);
        assert_ne!(next, reopened.annotations[0].id);

        review.restore(&mut reopened, Some("a"));
        assert_eq!(reopened.current_file, 1);
        assert_eq!(reopened.scroll, 0);
        assert_eq!(reopened.annotations.len(), 1);
    }

    #[test]
    fn changed_files_lose_marks_but_keep_notes_without_quoting_new_code() {
        let mut review = Review::default();
        let mut state = AppState::new(vec![file("a")], None);
        state.viewed_files.insert(0);
        state.viewed_hunks.entry("a".into()).or_default().insert(0);
        note(&mut state);
        review.capture(&mut state);
        let mut changed = file("a");
        changed.new_content = "some unrelated code\n".into();
        let mut reopened = AppState::new(vec![changed], None);
        review.restore(&mut reopened, None);
        assert!(reopened.viewed_files.is_empty());
        assert!(reopened.viewed_hunks.is_empty());
        let text = reopened.format_annotations_for_export("branch");
        assert!(text.contains("Check this") && text.contains("outdated"));
        assert!(!text.contains("unrelated"));
        reopened.reload(vec![file("a")], None);
        assert!(!reopened.annotations[0].outdated);
        reopened.reload(vec![], None);
        assert!(reopened.annotations[0].outdated);
    }

    #[test]
    fn hidden_file_progress_survives_reload_and_resume() {
        let mut state = AppState::new(vec![file("Cargo.lock")], None);
        state.toggle_hidden();
        state.viewed_files.insert(0);
        note(&mut state);
        state.toggle_hidden();
        let mut review = Review::default();
        review.capture(&mut state);
        let mut reopened = AppState::new(vec![file("Cargo.lock")], None);
        review.restore(&mut reopened, None);
        assert!(reopened.file_diffs.is_empty());
        reopened.toggle_hidden();
        assert_eq!(reopened.annotations.len(), 1);
        assert!(reopened.viewed_files.contains(&0));
    }

    #[test]
    fn commits_in_a_stack_have_independent_progress() {
        let mut state = AppState::new(vec![file("a")], None);
        state.init_stacked_mode(
            ["abc", "def"]
                .iter()
                .map(|id| StackedCommitInfo {
                    commit_id: id.to_string(),
                    short_id: id.to_string(),
                    change_id: None,
                    summary: String::new(),
                })
                .collect(),
        );
        let mut review = Review::default();
        note(&mut state);
        review.capture(&mut state);
        state.current_commit_index = 1;
        review.restore(&mut state, None);
        assert!(state.annotations.is_empty());
        state.viewed_files.insert(0);
        review.capture(&mut state);
        state.current_commit_index = 0;
        assert_eq!(review.active_commit(&state), Some(1));
        review.restore(&mut state, None);
        assert_eq!(state.annotations.len(), 1);
        assert!(state.viewed_files.is_empty());
    }

    #[test]
    fn corrupt_progress_does_not_block_review_or_get_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("review.json");
        fs::write(&path, "broken").unwrap();
        let mut state = AppState::new(vec![file("a")], None);
        let mut review = Review::open(Some(path.clone()), &mut state);
        assert!(state.notice().is_some());
        review.save(&mut state).unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), "broken");
    }

    #[test]
    fn comparison_keys_are_scoped_by_worktree_branch_and_view() {
        let mut options = DiffOptions::default();
        let key = |root: &str, branch: &str, opts: &DiffOptions| {
            review_key(Path::new(root), "git", branch, opts, None)
        };
        let base = key("/one", "main", &options);
        assert_ne!(base, key("/two", "main", &options));
        assert_ne!(base, key("/one", "feature", &options));
        options.staged = true;
        assert_ne!(base, key("/one", "main", &options));
        options.staged = false;
        options.focus = Some("a".into());
        assert_eq!(base, key("/one", "main", &options));
        options.file = Some(vec!["b".into(), "a".into()]);
        let filtered = key("/one", "main", &options);
        assert_ne!(base, filtered);
        options.file.as_mut().unwrap().reverse();
        assert_eq!(filtered, key("/one", "main", &options));
    }
}
