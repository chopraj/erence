//! Narrow terminal controls for clients that deliver taps as mouse events.
//! Rendering and hit testing share the same rectangles, including after rotation.
use std::collections::{HashMap, HashSet};

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::{
    prelude::*,
    widgets::{Block, Paragraph},
};

use super::diff_algo::count_added_removed;
use super::keymap::Action;
use super::render::footer::FooterData;
use super::render::modal::fuzzy_match;
use super::state::AppState;
use super::theme;
use super::types::{FileStatus, SidebarItem};

fn cells<const N: usize>(area: Rect) -> [Rect; N] {
    std::array::from_fn(|i| {
        let edge = |j| area.x + (area.width as usize * j / N) as u16;
        Rect::new(edge(i), area.y, edge(i + 1) - edge(i), area.height)
    })
}

fn button(frame: &mut Frame, rect: Rect, text: &str, style: Style) {
    if rect.is_empty() {
        return;
    }
    frame.render_widget(Block::new().style(style), rect);
    let y = rect.y + (rect.height - 1) / 2;
    frame.render_widget(
        Paragraph::new(text).centered().style(style),
        Rect::new(rect.x, y, rect.width, 1),
    );
}

fn shorten(s: &str, width: usize) -> String {
    if Line::raw(s).width() <= width {
        return s.to_owned();
    }
    let mut remaining = width.saturating_sub(1);
    let mut start = s.len();
    for (offset, c) in s.char_indices().rev() {
        let mut utf8 = [0; 4];
        let columns = Span::raw(&*c.encode_utf8(&mut utf8)).width();
        if columns > remaining {
            break;
        }
        remaining -= columns;
        start = offset;
    }
    format!("…{}", &s[start..])
}

pub fn footer_height(height: u16) -> u16 {
    match height {
        0..=6 => 1,
        7..=15 => 2,
        16..=29 => 3,
        _ => 4,
    }
}

fn nav_cells(area: Rect) -> [Rect; 4] {
    let extra = u16::from(area.height > 1);
    cells(Rect::new(
        area.x,
        area.y + extra,
        area.width,
        area.height.saturating_sub(extra),
    ))
}

pub fn navigation_action(area: Rect, pos: Position) -> Option<Action> {
    let height = footer_height(area.height).min(area.height);
    let footer = Rect::new(area.x, area.bottom() - height, area.width, height);
    if !footer.contains(pos) {
        return None;
    }
    let actions = [
        Action::PrevFile,
        Action::FocusSidebar,
        Action::NextFile,
        Action::ToggleViewed,
    ];
    let hit = nav_cells(footer).iter().position(|r| r.contains(pos));
    Some(hit.map_or(Action::FocusSidebar, |i| actions[i]))
}

pub fn file_order(items: &[SidebarItem]) -> impl Iterator<Item = usize> + '_ {
    items.iter().filter_map(|item| match item {
        SidebarItem::File { file_index, .. } => Some(*file_index),
        _ => None,
    })
}

pub fn render_navigation(
    frame: &mut Frame,
    area: Rect,
    data: &FooterData,
    position: usize,
    count: usize,
) {
    let ui = &theme::get().ui;
    let base = Style::default().bg(ui.bg).fg(ui.text_primary);
    let viewed = data.viewed_files.contains(&data.current_file);
    if area.height > 1 {
        let name = data.filename.rsplit('/').next().unwrap_or(data.filename);
        let marker = if data.commit_ref.starts_with("Since checkpoint") {
            "Δ "
        } else {
            ""
        };
        let index = format!(" {}/{} ", position + 1, count);
        let stats = format!(" +{} -{}", data.line_stats_added, data.line_stats_removed);
        let room = (area.width as usize).saturating_sub(index.len() + marker.len() + 1);
        let mut spans = vec![Span::styled(format!(" {marker}"), base.fg(ui.highlight))];
        if let Some(msg) = data.notice {
            spans.push(Span::styled(shorten(msg, room), base.fg(ui.highlight)));
        } else if data.search_state.has_query() {
            let label = format!(
                "[{}] /{}",
                data.search_state.match_count(),
                data.search_state.query
            );
            spans.push(Span::styled(shorten(&label, room), base));
        } else {
            let show_stats = room >= stats.len() + 12;
            let available = if show_stats { room - stats.len() } else { room };
            spans.push(Span::styled(shorten(name, available), base.bold()));
            if show_stats {
                spans.push(Span::styled(
                    format!(" +{}", data.line_stats_added),
                    base.fg(ui.stats_added),
                ));
                spans.push(Span::styled(
                    format!(" -{}", data.line_stats_removed),
                    base.fg(ui.stats_removed),
                ));
            }
        }
        let strip = Rect::new(area.x, area.y, area.width, 1);
        frame.render_widget(Paragraph::new(Line::from(spans)), strip);
        frame.render_widget(
            Paragraph::new(index.as_str())
                .right_aligned()
                .style(base.fg(ui.text_secondary)),
            Rect::new(
                strip.right().saturating_sub(index.len() as u16),
                strip.y,
                strip.width.min(index.len() as u16),
                1,
            ),
        );
    }

    let normal = base.bg(ui.footer_branch_bg).fg(ui.footer_branch_fg);
    let muted = normal.fg(ui.text_muted);
    let compact = area.width < 32;
    let labels = if compact {
        ["‹", "Files", "›", if viewed { "Undo" } else { "✓" }]
    } else {
        [
            "‹ Prev",
            "Files",
            "Next ›",
            if viewed { "Undo ✓" } else { "✓ Done" },
        ]
    };
    let styles = [
        if position == 0 { muted } else { normal },
        base.bg(ui.selection_bg).fg(ui.selection_fg).bold(),
        if position + 1 >= count { muted } else { normal },
        if viewed {
            normal.fg(ui.viewed)
        } else {
            base.bg(ui.status_added).fg(ui.bg).bold()
        },
    ];
    for (i, rect) in nav_cells(area).into_iter().enumerate() {
        button(frame, rect, labels[i], styles[i]);
    }
}

struct FileLayout {
    header: Rect,
    search: Rect,
    list: Rect,
    tabs: [Rect; 3],
    row_height: u16,
}

impl FileLayout {
    fn new(area: Rect) -> Self {
        let h = if area.height >= 18 { 2 } else { 1 };
        let [header, search, list, tabs] = Layout::vertical([
            Constraint::Length(h),
            Constraint::Length(h),
            Constraint::Min(1),
            Constraint::Length(h),
        ])
        .areas(area);
        Self {
            header,
            search,
            list,
            tabs: cells(tabs),
            row_height: h,
        }
    }

    fn capacity(&self) -> usize {
        (self.list.height / self.row_height).max(1) as usize
    }
}

pub(super) enum Choice {
    Close,
    File(usize),
}

#[derive(Default)]
pub(super) struct Explorer {
    // Indices into the existing file tree. Watch reloads wait until dismissal.
    rows: Vec<usize>,
    collapsed: HashSet<usize>,
    selected: usize,
    top: usize,
    filter: usize,
    typing: bool,
    query: String,
    stats: HashMap<usize, (usize, usize)>,
}

impl Explorer {
    pub fn new(state: &AppState, typing: bool) -> Self {
        let mut this = Self {
            typing,
            ..Self::default()
        };
        this.rebuild(state, Some(state.current_file));
        this
    }

    fn rebuild(&mut self, state: &AppState, focus: Option<usize>) {
        let query = self.query.to_lowercase();
        let mut parents = Vec::new();
        self.rows.clear();
        self.selected = 0;
        self.top = 0;
        let mut first = true;
        // Delay emitting each parent until it has a matching descendant.
        for (i, item) in state.sidebar_items.iter().enumerate() {
            match item {
                SidebarItem::Directory { depth, .. } => {
                    parents.truncate(*depth);
                    parents.push(i);
                }
                SidebarItem::File {
                    path,
                    file_index,
                    depth,
                    ..
                } => {
                    parents.truncate(*depth);
                    let viewed = state.viewed_files.contains(file_index);
                    if (self.filter == 1 && viewed)
                        || (self.filter == 2 && !viewed)
                        || (!query.is_empty() && !fuzzy_match(&path.to_lowercase(), &query))
                    {
                        continue;
                    }
                    let mut hidden = false;
                    for &dir in &parents {
                        if self.rows.last().is_none_or(|&last| last < dir) {
                            self.rows.push(dir);
                        }
                        if self.collapsed.contains(&dir) {
                            hidden = true;
                            break;
                        }
                    }
                    if !hidden {
                        if first || Some(*file_index) == focus {
                            self.selected = self.rows.len();
                            first = false;
                        }
                        self.rows.push(i);
                    }
                }
            }
        }
    }

    fn activate(&mut self, state: &AppState) -> Option<Choice> {
        let &index = self.rows.get(self.selected)?;
        match &state.sidebar_items[index] {
            SidebarItem::File { file_index, .. } => Some(Choice::File(*file_index)),
            SidebarItem::Directory { .. } => {
                if !self.collapsed.remove(&index) {
                    self.collapsed.insert(index);
                }
                let top = self.top;
                self.rebuild(state, None);
                self.selected = self.rows.iter().position(|&i| i == index).unwrap_or(0);
                self.top = top;
                None
            }
        }
    }

    fn move_by(&mut self, delta: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(self.rows.len().saturating_sub(1));
    }

    fn filter(&mut self, state: &AppState, tab: usize) {
        self.filter = tab;
        self.collapsed.clear();
        self.rebuild(state, Some(state.current_file));
    }

    pub fn handle(&mut self, event: Event, area: Rect, state: &AppState) -> Option<Choice> {
        let layout = FileLayout::new(area);
        match event {
            Event::Key(k) if k.kind == KeyEventKind::Press => {
                let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
                match k.code {
                    KeyCode::Esc | KeyCode::Tab => return Some(Choice::Close),
                    KeyCode::Char('c') if ctrl => return Some(Choice::Close),
                    KeyCode::Char('q' | '1' | '2') if !self.typing => return Some(Choice::Close),
                    KeyCode::Enter => return self.activate(state),
                    KeyCode::Down => self.move_by(1),
                    KeyCode::Up => self.move_by(-1),
                    KeyCode::Char('j' | 'n') if ctrl || !self.typing => self.move_by(1),
                    KeyCode::Char('k' | 'p') if ctrl || !self.typing => self.move_by(-1),
                    KeyCode::PageUp => self.move_by(-(layout.capacity() as isize)),
                    KeyCode::PageDown => self.move_by(layout.capacity() as isize),
                    KeyCode::Left => self.filter(state, (self.filter + 2) % 3),
                    KeyCode::Right => self.filter(state, (self.filter + 1) % 3),
                    KeyCode::Char('/') if !self.typing => self.typing = true,
                    KeyCode::Backspace => {
                        if self.query.pop().is_none() {
                            self.typing = false;
                        }
                        self.rebuild(state, None);
                    }
                    KeyCode::Char(ch)
                        if !ctrl
                            && !k
                                .modifiers
                                .intersects(KeyModifiers::ALT | KeyModifiers::SUPER) =>
                    {
                        self.typing = true;
                        self.query.push(ch);
                        self.collapsed.clear();
                        self.rebuild(state, None);
                    }
                    _ => {}
                }
            }
            Event::Mouse(m) => match m.kind {
                MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                    let limit = self.rows.len().saturating_sub(layout.capacity());
                    self.top = if m.kind == MouseEventKind::ScrollDown {
                        (self.top + 3).min(limit)
                    } else {
                        self.top.saturating_sub(3)
                    };
                    self.selected = self
                        .selected
                        .clamp(self.top, self.top + layout.capacity() - 1)
                        .min(self.rows.len().saturating_sub(1));
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    let p = Position::new(m.column, m.row);
                    if layout.header.contains(p) {
                        return Some(Choice::Close);
                    }
                    if layout.search.contains(p) {
                        self.typing = true;
                        if m.column >= layout.search.right().saturating_sub(7) {
                            self.query.clear();
                            self.rebuild(state, Some(state.current_file));
                        }
                    } else if let Some(tab) = layout.tabs.iter().position(|r| r.contains(p)) {
                        self.filter(state, tab);
                    } else if layout.list.contains(p) {
                        let row = ((m.row - layout.list.y) / layout.row_height) as usize;
                        if row < layout.capacity() && self.top + row < self.rows.len() {
                            self.selected = self.top + row;
                            return self.activate(state);
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
        None
    }

    pub fn render(&mut self, frame: &mut Frame, state: &AppState) {
        let area = frame.area();
        let layout = FileLayout::new(area);
        let ui = &theme::get().ui;
        let base = Style::default().bg(ui.bg).fg(ui.text_primary);
        let bar = base.bg(ui.footer_branch_bg).fg(ui.footer_branch_fg);
        let active = base.bg(ui.selection_bg).fg(ui.selection_fg);
        frame.render_widget(Block::new().style(base), area);
        let count = state.file_diffs.len();
        let done = state.viewed_files.len();
        let title = if area.width < 39 {
            format!("‹ Back   Files   {done}/{count}")
        } else {
            format!("‹ Back    Changed files    {done}/{count} viewed")
        };
        button(frame, layout.header, &title, bar.bold());
        let query = if self.typing && self.query.is_empty() {
            "  / _  Search files".to_string()
        } else if self.typing {
            format!(
                "  / {}_",
                shorten(&self.query, area.width.saturating_sub(11) as usize)
            )
        } else {
            "  / Search files".to_string()
        };
        frame.render_widget(
            Paragraph::new(query).style(base.fg(ui.highlight)),
            layout.search,
        );
        if !self.query.is_empty() {
            let clear = Rect::new(
                area.width.saturating_sub(7),
                layout.search.y,
                7.min(area.width),
                1,
            );
            button(frame, clear, "Clear", bar);
        }
        let capacity = layout.capacity();
        self.top = self
            .top
            .min(self.selected)
            .min(self.rows.len().saturating_sub(capacity))
            .max((self.selected + 1).saturating_sub(capacity));
        if self.rows.is_empty() {
            button(
                frame,
                layout.list,
                "No matching files",
                base.fg(ui.text_muted),
            );
        }
        for (offset, &idx) in self.rows.iter().skip(self.top).take(capacity).enumerate() {
            let rect = Rect::new(
                0,
                layout.list.y + offset as u16 * layout.row_height,
                area.width,
                layout.row_height,
            );
            let selected = self.top + offset == self.selected;
            let style = if selected { active.bold() } else { base };
            let line = match &state.sidebar_items[idx] {
                SidebarItem::Directory { name, depth, .. } => {
                    let icon = if self.collapsed.contains(&idx) {
                        "▸"
                    } else {
                        "▾"
                    };
                    let pad = " ".repeat((*depth * 2).min(6) + 1);
                    let width = (area.width as usize).saturating_sub(pad.len() + 3);
                    Line::styled(
                        format!("{pad}{icon} {}/", shorten(name, width)),
                        if selected {
                            style
                        } else {
                            style.fg(ui.border_focused).bold()
                        },
                    )
                }
                SidebarItem::File {
                    name,
                    file_index,
                    status,
                    depth,
                    ..
                } => {
                    let file = &state.file_diffs[*file_index];
                    let (plus, minus) = *self.stats.entry(*file_index).or_insert_with(|| {
                        count_added_removed(&file.old_content, &file.new_content)
                    });
                    let mark = if state.viewed_files.contains(file_index) {
                        "✓"
                    } else if *file_index == state.current_file {
                        "●"
                    } else {
                        " "
                    };
                    let pad = " ".repeat((*depth * 2).min(6) + 1);
                    let stats = if area.width < 28 {
                        String::new()
                    } else if file.is_binary {
                        " binary ".into()
                    } else {
                        format!(" +{plus} -{minus} ")
                    };
                    let width = (area.width as usize).saturating_sub(pad.len() + 4 + stats.len());
                    let name = shorten(name, width);
                    let gap = " ".repeat(width.saturating_sub(Line::raw(&name).width()));
                    let color = match status {
                        FileStatus::Added => ui.status_added,
                        FileStatus::Deleted => ui.status_deleted,
                        FileStatus::Modified => ui.status_modified,
                    };
                    Line::from(vec![
                        Span::raw(format!("{pad}{mark} ")),
                        Span::styled(
                            format!("{} ", status.symbol()),
                            if selected { style } else { style.fg(color) },
                        ),
                        Span::raw(name),
                        Span::raw(gap),
                        Span::styled(
                            stats,
                            if selected {
                                style
                            } else {
                                style.fg(ui.text_secondary)
                            },
                        ),
                    ])
                }
            };
            frame.render_widget(Paragraph::new(line).style(style), rect);
        }
        for (tab, label) in ["All", "Unreviewed", "Viewed"].iter().enumerate() {
            let label = if tab == 1 && area.width < 30 {
                "Open"
            } else {
                label
            };
            button(
                frame,
                layout.tabs[tab],
                label,
                if tab == self.filter {
                    active.bold()
                } else {
                    bar
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::diff::types::{FileDiff, FileStatus};
    use crossterm::event::{KeyEvent, MouseEvent};

    #[test]
    fn toolbar_targets_follow_terminal_resize() {
        for width in [25, 54, 63, 130] {
            let area = Rect::new(0, 0, width, 43);
            for (i, action) in [
                Action::PrevFile,
                Action::FocusSidebar,
                Action::NextFile,
                Action::ToggleViewed,
            ]
            .iter()
            .enumerate()
            {
                for y in 40..43 {
                    let x = (2 * i as u16 + 1) * width / 8;
                    assert_eq!(navigation_action(area, Position::new(x, y)), Some(*action));
                }
            }
            assert_eq!(
                navigation_action(area, Position::new(2, 39)),
                Some(Action::FocusSidebar)
            );
            assert_eq!(navigation_action(area, Position::new(2, 38)), None);
        }
    }

    fn state() -> AppState {
        let files = [
            "app/components/dialog.tsx",
            "app/components/form.tsx",
            "lib/net.ts",
        ]
        .into_iter()
        .map(|name| FileDiff {
            filename: name.into(),
            old_content: "before".into(),
            new_content: "after".into(),
            is_binary: false,
            status: FileStatus::Modified,
        })
        .collect();
        AppState::new(files, None)
    }

    fn tap(x: u16, y: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        })
    }

    #[test]
    fn both_halves_of_an_explorer_row_open_the_correct_file() {
        let state = state();
        let mut files = Explorer::new(&state, false);
        let area = Rect::new(0, 0, 54, 43);
        let first = FileLayout::new(area).list.y;
        assert_eq!(files.rows.len(), 5);
        files.handle(tap(3, first), area, &state);
        assert_eq!(files.rows.len(), 3);
        files.handle(tap(3, first + 1), area, &state);
        assert_eq!(files.rows.len(), 5);
        for y in [first + 4, first + 5] {
            assert!(matches!(
                files.handle(tap(8, y), area, &state),
                Some(Choice::File(1))
            ));
        }
    }

    #[test]
    fn filters_keep_only_matching_parents_and_search_reaches_collapsed_files() {
        let mut state = state();
        state.viewed_files.insert(2);
        let mut files = Explorer::new(&state, false);
        let area = Rect::new(0, 0, 54, 43);
        files.handle(tap(45, 42), area, &state);
        assert_eq!(files.rows, vec![3, 4]);
        assert!(matches!(files.activate(&state), Some(Choice::File(2))));
        files.handle(tap(25, 41), area, &state);
        assert_eq!(files.rows, vec![0, 1, 2]);
        files.handle(tap(6, 4), area, &state);
        for c in "/frm".chars() {
            files.handle(Event::Key(KeyEvent::from(KeyCode::Char(c))), area, &state);
        }
        assert_eq!(files.rows, vec![0, 2]);
        assert!(matches!(files.activate(&state), Some(Choice::File(1))));
    }
}
