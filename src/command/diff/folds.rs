//! Map compact rows back to the original diff. Source positions, comments,
//! hunk indices, text selection and saved reviews always use original rows.
use super::state::{Annotation, AnnotationTarget};
use super::types::{ChangeType, DiffLine};

#[derive(Default)]
pub(super) struct Folds {
    // Each visible row points to its source row. A gap between consecutive
    // entries represents an expandable range. The final entry is a sentinel.
    rows: Vec<usize>,
}

impl Folds {
    pub fn enabled(&self) -> bool {
        !self.rows.is_empty()
    }

    pub fn new(lines: &[DiffLine], comments: &[Annotation], filename: &str) -> Self {
        let mut rows = Vec::new();
        let mut start = 0;
        while start < lines.len() {
            if !matches!(lines[start].change_type, ChangeType::Equal) {
                rows.push(start);
                start += 1;
                continue;
            }
            let mut end = start + 1;
            while end < lines.len() && matches!(lines[end].change_type, ChangeType::Equal) {
                end += 1;
            }
            // Leave two lines next to each change. Keep commented regions
            // open so the comment and its original lines are always visible.
            let left = if start == 0 { start } else { start + 2 };
            let right = if end == lines.len() {
                end
            } else {
                end.saturating_sub(2)
            };
            let annotated = comments.iter().any(|note| {
                if note.outdated || note.filename != filename {
                    return false;
                }
                let AnnotationTarget::LineRange {
                    panel,
                    start_line,
                    end_line,
                } = note.target
                else {
                    return false;
                };
                lines[start]
                    .line_number(panel)
                    .is_some_and(|n| n <= end_line)
                    && lines[end - 1]
                        .line_number(panel)
                        .is_some_and(|n| n >= start_line)
            });
            if right >= left + 3 && !annotated && (start > 0 || end < lines.len()) {
                rows.extend(start..=left);
                rows.extend(right..end);
            } else {
                rows.extend(start..end);
            }
            start = end;
        }
        rows.push(lines.len());
        Self { rows }
    }

    pub fn index(&self, source: usize) -> usize {
        if !self.enabled() {
            return source;
        }
        self.rows
            .partition_point(|&i| i <= source)
            .saturating_sub(1)
    }

    pub fn source(&self, index: usize) -> usize {
        if !self.enabled() {
            return index;
        }
        self.rows
            .get(index)
            .copied()
            .unwrap_or_else(|| self.rows[self.rows.len() - 1])
    }

    pub fn count(&self, index: usize) -> usize {
        self.source(index + 1).saturating_sub(self.source(index))
    }

    pub fn expand(&mut self, index: usize) -> bool {
        if self.count(index) < 2 {
            return false;
        }
        let hidden = self.source(index) + 1..self.source(index + 1);
        self.rows.splice(index + 1..index + 1, hidden);
        true
    }

    pub fn moved(&self, scroll: u16, delta: isize, max: usize) -> u16 {
        let index = self.index(scroll as usize).saturating_add_signed(delta);
        self.source(index.min(self.index(max)))
            .min(u16::MAX as usize) as u16
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::diff::diff_algo::compute_rows;
    #[test]
    fn compact_rows_keep_notes_on_unchanged_lines_visible() {
        use crate::command::diff::state::AppState;
        use crate::command::diff::types::{DiffPanelFocus, FileDiff, FileStatus};
        let old = (1..=20).map(|i| format!("{i}\n")).collect::<String>();
        let new = format!("{old}new\n");
        let mut state = AppState::new(
            vec![FileDiff {
                filename: "file".into(),
                old_content: old,
                new_content: new,
                status: FileStatus::Modified,
                is_binary: false,
            }],
            None,
        );
        state.configure_layout(54, &Default::default());
        state.ensure_cache();
        state.add_annotation(
            "file".into(),
            AnnotationTarget::LineRange {
                panel: DiffPanelFocus::New,
                start_line: 5,
                end_line: 5,
            },
            "comment".into(),
            std::time::SystemTime::now(),
        );
        state.prepare_folds(true);
        assert_eq!(state.folds.source(state.folds.index(4)), 4);
        assert_eq!(state.folds.count(state.folds.index(4)), 1);
    }

    #[test]
    fn compact_rows_are_reversible_and_skip_long_context_in_both_directions() {
        let old = (1..=50).map(|i| format!("row {i}\n")).collect::<String>();
        let new = old.replace("row 10", "alpha").replace("row 40", "beta");
        let lines = compute_rows(&old, &new, 4, true);
        let mut folds = Folds::new(&lines, &[], "file");
        assert_eq!(folds.count(0), 7);
        assert_eq!(folds.moved(0, 1, 51), 7);
        assert_eq!(folds.moved(7, -1, 51), 0);
        let middle = folds.index(25);
        assert_eq!(folds.count(middle), 25);
        let last = folds.index(lines.len() - 1);
        assert_eq!(folds.count(last), 8);
        assert!(folds.expand(middle));
        assert_eq!(folds.count(folds.index(25)), 1);
        assert_eq!(folds.source(folds.index(25)), 25);
        assert_eq!(folds.count(0), 7);
        for (i, line) in lines.iter().enumerate() {
            if !matches!(line.change_type, ChangeType::Equal) {
                assert_eq!(folds.source(folds.index(i)), i);
            }
        }
    }
}
