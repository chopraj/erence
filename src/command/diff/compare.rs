//! The compare picker: a pop-up that chooses what the viewer compares.

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    prelude::*,
    widgets::{Block, BorderType, Borders, List, ListItem, Paragraph},
};

use super::render::modal::fuzzy_match;
use super::text_edit::erase_word_backward;
use super::theme;
use super::DiffOptions;
use crate::commit_reference::CommitReference;
use crate::vcs::{BranchInfo, VcsBackend};

/// What the viewer compares.
#[derive(Clone, Debug, PartialEq)]
pub enum Comparison {
    /// HEAD vs the working tree.
    Uncommitted,
    /// HEAD vs the index.
    Staged,
    /// The index vs the working tree.
    Unstaged,
    /// What `head` adds since it left `base` (`base...head`).
    Branches { base: String, head: String },
    /// The current branch's commits since it left `base`, plus its
    /// uncommitted changes (`base...-`).
    BranchWithUncommitted { base: String },
}

impl Comparison {
    pub fn apply(&self, options: &mut DiffOptions) {
        options.staged = *self == Comparison::Staged;
        options.unstaged = *self == Comparison::Unstaged;
        options.reference = match self {
            Comparison::Branches { base, head } => Some(CommitReference::TripleDots {
                from: base.clone(),
                to: head.clone(),
            }),
            Comparison::BranchWithUncommitted { base } => {
                Some(CommitReference::MergeBaseToWorkingTree { from: base.clone() })
            }
            _ => None,
        };
    }
}

pub enum PickerResult {
    Close,
    Pick(Comparison),
}

enum Row {
    Mode {
        comparison: Comparison,
        label: &'static str,
        detail: &'static str,
    },
    /// The current branch plus uncommitted changes, against a base picked next.
    WithUncommitted,
    Branch(usize),
}

enum Step {
    Show,
    /// `uncommitted` adds the working tree to the comparison.
    Base {
        head: String,
        uncommitted: bool,
    },
}

pub struct ComparePicker {
    branches: Vec<BranchInfo>,
    default_branch: Option<String>,
    /// The checked-out branch, or "HEAD" when it is detached.
    current: String,
    /// "<current> + uncommitted"
    with_uncommitted_label: String,
    has_index: bool,
    now: i64,
    step: Step,
    rows: Vec<Row>,
    filtered: Vec<usize>,
    query: String,
    selected: usize,
}

impl ComparePicker {
    pub fn new(backend: &dyn VcsBackend) -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        Self::with_branches(
            backend.list_branches().unwrap_or_default(),
            backend.default_branch(),
            backend.name() == "git",
            now,
        )
    }

    fn with_branches(
        mut branches: Vec<BranchInfo>,
        default_branch: Option<String>,
        has_index: bool,
        now: i64,
    ) -> Self {
        // A remote branch at the same commit as its local branch adds nothing.
        let local: HashSet<(&str, &str)> = branches
            .iter()
            .filter(|b| !b.is_remote)
            .map(|b| (b.name.as_str(), b.commit_id.as_str()))
            .collect();
        let duplicates: HashSet<String> = branches
            .iter()
            .filter(|b| b.is_remote)
            .filter(|b| {
                b.name
                    .split_once('/')
                    .is_some_and(|(_, short)| local.contains(&(short, b.commit_id.as_str())))
            })
            .map(|b| b.name.clone())
            .collect();
        branches.retain(|b| !duplicates.contains(&b.name));
        branches.sort_by(|a, b| a.is_remote.cmp(&b.is_remote).then(b.time.cmp(&a.time)));
        let current = branches
            .iter()
            .find(|b| b.is_head)
            .map_or("HEAD".to_string(), |b| b.name.clone());

        let mut picker = Self {
            branches,
            default_branch,
            with_uncommitted_label: format!("{} + uncommitted", current),
            current,
            has_index,
            now,
            step: Step::Show,
            rows: Vec::new(),
            filtered: Vec::new(),
            query: String::new(),
            selected: 0,
        };
        picker.show_step();
        picker
    }

    fn show_step(&mut self) {
        let mut rows = vec![Row::Mode {
            comparison: Comparison::Uncommitted,
            label: "Uncommitted changes",
            detail: "HEAD → working tree",
        }];
        if !self.branches.is_empty() {
            rows.push(Row::WithUncommitted);
        }
        if self.has_index {
            rows.push(Row::Mode {
                comparison: Comparison::Staged,
                label: "Staged changes",
                detail: "HEAD → index",
            });
            rows.push(Row::Mode {
                comparison: Comparison::Unstaged,
                label: "Unstaged changes",
                detail: "index → working tree",
            });
        }
        rows.extend((0..self.branches.len()).map(Row::Branch));
        self.set_step(Step::Show, rows);
    }

    fn base_step(&mut self, head: String, uncommitted: bool) {
        let mut rows: Vec<Row> = (0..self.branches.len())
            .filter(|&i| self.branches[i].name != head)
            .map(Row::Branch)
            .collect();
        let default = self.default_branch.as_deref();
        if let Some(pos) = rows.iter().position(
            |row| matches!(row, Row::Branch(i) if Some(self.branches[*i].name.as_str()) == default),
        ) {
            let row = rows.remove(pos);
            rows.insert(0, row);
        }
        self.set_step(Step::Base { head, uncommitted }, rows);
    }

    fn set_step(&mut self, step: Step, rows: Vec<Row>) {
        self.step = step;
        self.rows = rows;
        self.query.clear();
        self.refilter();
    }

    fn row_text(&self, row: &Row) -> &str {
        match row {
            Row::Mode { label, .. } => label,
            Row::WithUncommitted => &self.with_uncommitted_label,
            Row::Branch(i) => &self.branches[*i].name,
        }
    }

    fn refilter(&mut self) {
        let query = self.query.to_lowercase();
        self.filtered = (0..self.rows.len())
            .filter(|&i| fuzzy_match(&self.row_text(&self.rows[i]).to_lowercase(), &query))
            .collect();
        self.selected = 0;
    }

    fn move_selection(&mut self, down: bool) {
        if down {
            self.selected = (self.selected + 1).min(self.filtered.len().saturating_sub(1));
        } else {
            self.selected = self.selected.saturating_sub(1);
        }
    }

    pub fn handle_input(&mut self, key: KeyEvent) -> Option<PickerResult> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => match self.step {
                Step::Show => return Some(PickerResult::Close),
                Step::Base { .. } => self.show_step(),
            },
            KeyCode::Char('c') if ctrl => return Some(PickerResult::Close),
            KeyCode::Down => self.move_selection(true),
            KeyCode::Char('j' | 'n') if ctrl => self.move_selection(true),
            KeyCode::Up => self.move_selection(false),
            KeyCode::Char('k' | 'p') if ctrl => self.move_selection(false),
            KeyCode::Enter => return self.choose(),
            KeyCode::Backspace if alt => {
                erase_word_backward(&mut self.query);
                self.refilter();
            }
            KeyCode::Char('w') if ctrl => {
                erase_word_backward(&mut self.query);
                self.refilter();
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.refilter();
            }
            KeyCode::Char(c) if !ctrl && !alt => {
                self.query.push(c);
                self.refilter();
            }
            _ => {}
        }
        None
    }

    fn choose(&mut self) -> Option<PickerResult> {
        let row = &self.rows[*self.filtered.get(self.selected)?];
        let branch = match row {
            Row::Mode { comparison, .. } => return Some(PickerResult::Pick(comparison.clone())),
            Row::WithUncommitted => {
                self.base_step(self.current.clone(), true);
                return None;
            }
            Row::Branch(i) => self.branches[*i].name.clone(),
        };
        match &self.step {
            Step::Show => {
                self.base_step(branch, false);
                None
            }
            Step::Base {
                uncommitted: true, ..
            } => Some(PickerResult::Pick(Comparison::BranchWithUncommitted {
                base: branch,
            })),
            Step::Base { head, .. } => Some(PickerResult::Pick(Comparison::Branches {
                base: branch,
                head: head.clone(),
            })),
        }
    }

    pub fn size(&self, area: Rect) -> (u16, u16) {
        let width = 100.min(area.width.saturating_sub(4));
        let rows = self.filtered.len().min(15) as u16;
        let height = (rows + 4).min(area.height * 80 / 100).max(8);
        (width, height)
    }

    pub fn render(&self, frame: &mut Frame, area: Rect) {
        let t = theme::get();
        let (title, hint) = match &self.step {
            Step::Show => (
                " Compare ".to_string(),
                "Pick the changes to show. After a branch, you pick its base.".to_string(),
            ),
            Step::Base {
                head,
                uncommitted: false,
            } => (
                format!(" Compare {} with ", head),
                "Pick a base. Shows the branch's changes since the base. Esc: back.".to_string(),
            ),
            Step::Base {
                uncommitted: true, ..
            } => (
                format!(" Compare {} with ", self.with_uncommitted_label),
                "Pick a base. Shows all your work since the base. Esc: back.".to_string(),
            ),
        };
        let block = Block::default()
            .title(title)
            .title_style(Style::default().fg(t.ui.border_focused).bold())
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(t.ui.border_unfocused));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
            ])
            .split(inner);

        let input = Line::from(vec![
            Span::styled("> ", Style::default().fg(t.ui.status_added)),
            Span::styled(self.query.as_str(), Style::default().fg(t.ui.text_primary)),
            Span::styled("_", Style::default().fg(t.ui.text_muted)),
        ]);
        frame.render_widget(Paragraph::new(input), chunks[0]);
        frame.render_widget(
            Paragraph::new(hint).style(Style::default().fg(t.ui.text_muted)),
            chunks[1],
        );

        let name_width = self
            .branches
            .iter()
            .map(|b| b.name.chars().count())
            .chain([
                "Uncommitted changes".len(),
                self.with_uncommitted_label.chars().count(),
            ])
            .max()
            .unwrap_or(0)
            .min(32);
        let visible = chunks[2].height as usize;
        let offset = (self.selected + 1).saturating_sub(visible);
        let items: Vec<ListItem> = self
            .filtered
            .iter()
            .enumerate()
            .skip(offset)
            .take(visible)
            .map(|(position, &row)| {
                let selected = position == self.selected;
                let style = |color: Color| {
                    if selected {
                        Style::default().fg(t.ui.selection_fg).bg(t.ui.selection_bg)
                    } else {
                        Style::default().fg(color)
                    }
                };
                let spans = match &self.rows[row] {
                    Row::Mode { label, detail, .. } => vec![
                        Span::styled("  ", style(t.ui.text_primary)),
                        Span::styled(pad(label, name_width), style(t.ui.text_primary)),
                        Span::styled(format!("  {}", detail), style(t.ui.text_muted)),
                    ],
                    Row::WithUncommitted => vec![
                        Span::styled("  ", style(t.ui.text_primary)),
                        Span::styled(
                            pad(&self.with_uncommitted_label, name_width),
                            style(t.ui.text_primary),
                        ),
                        Span::styled("  base → working tree", style(t.ui.text_muted)),
                    ],
                    Row::Branch(i) => {
                        let branch = &self.branches[*i];
                        let marker = if branch.is_head { "* " } else { "  " };
                        let name_color = if branch.is_remote {
                            t.ui.text_secondary
                        } else {
                            t.ui.text_primary
                        };
                        vec![
                            Span::styled(marker, style(t.ui.status_added)),
                            Span::styled(pad(&branch.name, name_width), style(name_color)),
                            Span::styled(
                                format!(
                                    "  {}  {:>3}  ",
                                    &branch.commit_id[..branch.commit_id.len().min(7)],
                                    age(self.now - branch.time)
                                ),
                                style(t.ui.text_muted),
                            ),
                            Span::styled(branch.summary.as_str(), style(t.ui.text_secondary)),
                        ]
                    }
                };
                ListItem::new(Line::from(spans))
            })
            .collect();
        frame.render_widget(List::new(items), chunks[2]);
    }
}

/// Pads or cuts `text` to exactly `width` characters.
fn pad(text: &str, width: usize) -> String {
    let count = text.chars().count();
    if count > width {
        let cut: String = text.chars().take(width.saturating_sub(1)).collect();
        format!("{}…", cut)
    } else {
        format!("{}{}", text, " ".repeat(width - count))
    }
}

/// A short age such as "5m", "3d" or "2y".
fn age(seconds: i64) -> String {
    const HOUR: i64 = 3600;
    const DAY: i64 = 24 * HOUR;
    let s = seconds.max(0);
    match s {
        s if s < HOUR => format!("{}m", s / 60),
        s if s < DAY => format!("{}h", s / HOUR),
        s if s < 7 * DAY => format!("{}d", s / DAY),
        s if s < 30 * DAY => format!("{}w", s / (7 * DAY)),
        s if s < 365 * DAY => format!("{}mo", s / (30 * DAY)),
        s => format!("{}y", s / (365 * DAY)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn branch(name: &str, commit_id: &str, time: i64) -> BranchInfo {
        BranchInfo {
            name: name.to_string(),
            is_remote: name.contains('/'),
            is_head: name == "feature",
            commit_id: commit_id.to_string(),
            summary: format!("tip of {}", name),
            time,
        }
    }

    fn picker(has_index: bool) -> ComparePicker {
        ComparePicker::with_branches(
            vec![
                branch("origin/main", "aaa", 10),
                branch("main", "aaa", 10),
                branch("origin/feature", "old", 5),
                branch("feature", "bbb", 30),
                branch("spike", "ccc", 20),
            ],
            Some("main".to_string()),
            has_index,
            100,
        )
    }

    fn labels(picker: &ComparePicker) -> Vec<&str> {
        picker
            .filtered
            .iter()
            .map(|&i| picker.row_text(&picker.rows[i]))
            .collect()
    }

    fn press(picker: &mut ComparePicker, code: KeyCode) -> Option<PickerResult> {
        picker.handle_input(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn type_text(picker: &mut ComparePicker, text: &str) {
        for c in text.chars() {
            press(picker, KeyCode::Char(c));
        }
    }

    fn picked(result: Option<PickerResult>) -> Comparison {
        match result {
            Some(PickerResult::Pick(comparison)) => comparison,
            _ => panic!("expected a pick"),
        }
    }

    #[test]
    fn lists_modes_then_local_then_remote_branches() {
        assert_eq!(
            labels(&picker(true)),
            [
                "Uncommitted changes",
                "feature + uncommitted",
                "Staged changes",
                "Unstaged changes",
                "feature",
                "spike",
                "main",
                // origin/main is hidden: it is at the same commit as main.
                "origin/feature",
            ]
        );
        assert_eq!(
            labels(&picker(false))[..3],
            ["Uncommitted changes", "feature + uncommitted", "feature"]
        );
        let no_branches = ComparePicker::with_branches(Vec::new(), None, true, 0);
        assert_eq!(
            labels(&no_branches),
            ["Uncommitted changes", "Staged changes", "Unstaged changes"]
        );
    }

    #[test]
    fn branch_with_uncommitted_asks_for_a_base() {
        let mut picker = picker(true);
        press(&mut picker, KeyCode::Down);
        assert!(press(&mut picker, KeyCode::Enter).is_none());
        assert_eq!(labels(&picker), ["main", "spike", "origin/feature"]);
        assert_eq!(
            picked(press(&mut picker, KeyCode::Enter)),
            Comparison::BranchWithUncommitted {
                base: "main".to_string()
            }
        );
    }

    #[test]
    fn a_mode_is_picked_at_once() {
        let mut picker = picker(true);
        type_text(&mut picker, "unst");
        assert_eq!(
            picked(press(&mut picker, KeyCode::Enter)),
            Comparison::Unstaged
        );
    }

    #[test]
    fn a_branch_asks_for_a_base_with_the_default_first() {
        let mut picker = picker(true);
        type_text(&mut picker, "spike");
        assert!(press(&mut picker, KeyCode::Enter).is_none());
        assert_eq!(labels(&picker), ["main", "feature", "origin/feature"]);
        assert_eq!(
            picked(press(&mut picker, KeyCode::Enter)),
            Comparison::Branches {
                base: "main".to_string(),
                head: "spike".to_string()
            }
        );
    }

    #[test]
    fn escape_goes_back_then_closes() {
        let mut picker = picker(true);
        type_text(&mut picker, "feature");
        press(&mut picker, KeyCode::Enter);
        assert!(press(&mut picker, KeyCode::Esc).is_none());
        assert_eq!(labels(&picker)[0], "Uncommitted changes");
        assert!(picker.query.is_empty());
        assert!(matches!(
            press(&mut picker, KeyCode::Esc),
            Some(PickerResult::Close)
        ));
    }

    #[test]
    fn apply_sets_the_diff_options() {
        let mut options = DiffOptions {
            staged: true,
            unstaged: false,
            pick: false,
            mobile: false,
            no_mobile: false,
            rex_overlay: false,
            no_resume: false,
            reference: None,
            pr: None,
            detect_pr: false,
            file: None,
            watch: false,
            theme: None,
            stacked: false,
            focus: None,
            origin: None,
            wrap: false,
        };
        Comparison::Branches {
            base: "main".to_string(),
            head: "spike".to_string(),
        }
        .apply(&mut options);
        assert!(!options.staged && !options.unstaged);
        assert!(matches!(
            options.reference,
            Some(CommitReference::TripleDots { ref from, ref to }) if from == "main" && to == "spike"
        ));
        Comparison::Unstaged.apply(&mut options);
        assert!(options.unstaged && options.reference.is_none());
        Comparison::BranchWithUncommitted {
            base: "main".to_string(),
        }
        .apply(&mut options);
        assert!(!options.unstaged);
        assert_eq!(
            options.reference,
            Some(CommitReference::MergeBaseToWorkingTree {
                from: "main".to_string()
            })
        );
    }

    #[test]
    fn ages_are_short() {
        assert_eq!(age(90), "1m");
        assert_eq!(age(3 * 3600), "3h");
        assert_eq!(age(2 * 86_400), "2d");
        assert_eq!(age(400 * 86_400), "1y");
    }
}
