//! Keybindings for the diff viewer. The defaults match upstream lumen; a
//! `[diff]` table in `keybindings.toml` replaces the keys of each action it
//! names. See "Custom keybindings" in the README for the file format.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use once_cell::sync::OnceCell;
use serde::Deserialize;

use super::render::{KeyBind, KeyBindSection};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    Cancel,
    NextMatch,
    PrevMatch,
    Quit,
    FocusSidebar,
    FocusDiff,
    ToggleSidebar,
    NextFile,
    PrevFile,
    NextCommit,
    PrevCommit,
    HalfPageDown,
    HalfPageUp,
    PageDown,
    PageUp,
    MoveDown,
    MoveUp,
    ScrollLeft,
    ScrollRight,
    ScrollToTop,
    ScrollToBottom,
    Open,
    ToggleViewed,
    NextHunk,
    PrevHunk,
    ToggleHunkViewed,
    ToggleNewFullscreen,
    ToggleOldFullscreen,
    ResetFullscreen,
    FilePicker,
    Search,
    GlobalSearch,
    ToggleWatch,
    ToggleContext,
    Checkpoint,
    ToggleCheckpoint,
    ClearCheckpoint,
    Refresh,
    Copy,
    Annotate,
    ViewAnnotations,
    CopyAnnotations,
    SendReviewToClient,
    OpenInEditor,
    OpenInBrowser,
    Compare,
    ToggleHidden,
    Help,
}

/// Every action with its config name and default keys. Lookup tries actions
/// in this order, so the contextual actions come first.
const ACTIONS: &[(Action, &str, &[&str])] = &[
    (Action::Cancel, "cancel", &["esc", "ctrl+c"]),
    (Action::NextMatch, "next_match", &["n", "down"]),
    (Action::PrevMatch, "prev_match", &["N", "up"]),
    (Action::Quit, "quit", &["q", "esc", "ctrl+c"]),
    (Action::FocusSidebar, "focus_sidebar", &["1"]),
    (Action::FocusDiff, "focus_diff", &["2"]),
    (Action::ToggleSidebar, "toggle_sidebar", &["tab"]),
    (Action::NextFile, "next_file", &["ctrl+j"]),
    (Action::PrevFile, "prev_file", &["ctrl+k"]),
    (Action::NextCommit, "next_commit", &["ctrl+l"]),
    (Action::PrevCommit, "prev_commit", &["ctrl+h"]),
    (Action::HalfPageDown, "half_page_down", &["ctrl+d"]),
    (Action::HalfPageUp, "half_page_up", &["ctrl+u"]),
    (Action::PageDown, "page_down", &["pagedown"]),
    (Action::PageUp, "page_up", &["pageup"]),
    (Action::MoveDown, "move_down", &["j", "down"]),
    (Action::MoveUp, "move_up", &["k", "up"]),
    (Action::ScrollLeft, "scroll_left", &["h", "left"]),
    (Action::ScrollRight, "scroll_right", &["l", "right"]),
    (Action::ScrollToTop, "scroll_to_top", &["g g"]),
    (Action::ScrollToBottom, "scroll_to_bottom", &["G"]),
    (Action::Open, "open", &["enter"]),
    (Action::ToggleViewed, "toggle_viewed", &["space"]),
    (Action::NextHunk, "next_hunk", &["}"]),
    (Action::PrevHunk, "prev_hunk", &["{"]),
    (Action::ToggleHunkViewed, "toggle_hunk_viewed", &["m"]),
    (Action::ToggleNewFullscreen, "toggle_new_fullscreen", &["]"]),
    (Action::ToggleOldFullscreen, "toggle_old_fullscreen", &["["]),
    (Action::ResetFullscreen, "reset_fullscreen", &["="]),
    (Action::FilePicker, "file_picker", &["ctrl+p"]),
    (Action::Search, "search", &["/"]),
    (Action::GlobalSearch, "global_search", &["ctrl+f"]),
    (Action::ToggleContext, "toggle_context", &[]),
    (Action::ToggleWatch, "toggle_watch", &["w"]),
    (Action::Checkpoint, "checkpoint", &["C"]),
    (Action::ToggleCheckpoint, "toggle_checkpoint", &["v"]),
    (Action::ClearCheckpoint, "clear_checkpoint", &["V"]),
    (Action::Refresh, "refresh", &["r"]),
    (Action::Copy, "copy", &["y"]),
    (Action::Annotate, "annotate", &["i"]),
    (Action::ViewAnnotations, "view_annotations", &["I"]),
    (Action::SendReviewToClient, "send_review_to_client", &["O"]),
    (Action::CopyAnnotations, "copy_annotations", &["Y"]),
    (Action::OpenInEditor, "open_in_editor", &["e"]),
    (Action::OpenInBrowser, "open_in_browser", &["o"]),
    (Action::Compare, "compare", &["b"]),
    (Action::ToggleHidden, "toggle_hidden", &["H"]),
    (Action::Help, "help", &["?"]),
];

impl Action {
    pub fn name(self) -> &'static str {
        ACTIONS
            .iter()
            .find(|(action, _, _)| *action == self)
            .map(|(_, name, _)| *name)
            .expect("every action is listed in ACTIONS")
    }

    fn from_name(name: &str) -> Option<Self> {
        ACTIONS
            .iter()
            .find(|(_, action_name, _)| *action_name == name)
            .map(|(action, _, _)| *action)
    }

    /// Contextual actions only apply in some states (an active search or
    /// selection). They can share a key with an ordinary action, and the
    /// ordinary action runs when the contextual one does not apply.
    fn is_contextual(self) -> bool {
        matches!(self, Action::Cancel | Action::NextMatch | Action::PrevMatch)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    code: KeyCode,
    modifiers: KeyModifiers,
}

impl Key {
    fn new(code: KeyCode, modifiers: KeyModifiers) -> Self {
        let mut modifiers = modifiers
            & (KeyModifiers::CONTROL
                | KeyModifiers::ALT
                | KeyModifiers::SHIFT
                | KeyModifiers::SUPER);
        let code = match code {
            KeyCode::BackTab => {
                modifiers.insert(KeyModifiers::SHIFT);
                KeyCode::Tab
            }
            // Terminals disagree on whether a shifted character also carries
            // SHIFT ('G' vs shift+'g', '?' vs shift+'/'), so the character
            // alone decides.
            KeyCode::Char(c) => {
                let c = if modifiers.contains(KeyModifiers::SHIFT) {
                    c.to_ascii_uppercase()
                } else {
                    c
                };
                modifiers.remove(KeyModifiers::SHIFT);
                KeyCode::Char(c)
            }
            code => code,
        };
        Self { code, modifiers }
    }

    pub fn from_event(event: &KeyEvent) -> Self {
        Self::new(event.code, event.modifiers)
    }

    fn parse(text: &str) -> Result<Self, String> {
        let (modifier_text, key_text) = if text == "+" {
            ("", "+")
        } else if let Some(modifier_text) = text.strip_suffix("++") {
            (modifier_text, "+")
        } else {
            text.rsplit_once('+').unwrap_or(("", text))
        };

        let mut modifiers = KeyModifiers::NONE;
        for modifier in modifier_text.split('+').filter(|m| !m.is_empty()) {
            modifiers |= match modifier.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => KeyModifiers::CONTROL,
                "alt" | "opt" | "option" => KeyModifiers::ALT,
                "shift" => KeyModifiers::SHIFT,
                "super" | "cmd" | "command" => KeyModifiers::SUPER,
                _ => return Err(format!("unknown modifier \"{modifier}\" in \"{text}\"")),
            };
        }

        let mut chars = key_text.chars();
        let code = match (chars.next(), chars.next()) {
            (None, _) => return Err(format!("missing key in \"{text}\"")),
            (Some(c), None) => KeyCode::Char(c),
            _ => match key_text.to_ascii_lowercase().as_str() {
                "space" => KeyCode::Char(' '),
                "enter" | "return" => KeyCode::Enter,
                "esc" | "escape" => KeyCode::Esc,
                "tab" => KeyCode::Tab,
                "backtab" => KeyCode::BackTab,
                "backspace" => KeyCode::Backspace,
                "delete" | "del" => KeyCode::Delete,
                "insert" => KeyCode::Insert,
                "up" => KeyCode::Up,
                "down" => KeyCode::Down,
                "left" => KeyCode::Left,
                "right" => KeyCode::Right,
                "home" => KeyCode::Home,
                "end" => KeyCode::End,
                "pageup" => KeyCode::PageUp,
                "pagedown" => KeyCode::PageDown,
                name => match name.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
                    Some(n) if (1..=12).contains(&n) => KeyCode::F(n),
                    _ => return Err(format!("unknown key \"{key_text}\" in \"{text}\"")),
                },
            },
        };
        Ok(Self::new(code, modifiers))
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (modifier, name) in [
            (KeyModifiers::CONTROL, "ctrl"),
            (KeyModifiers::ALT, "alt"),
            (KeyModifiers::SUPER, "super"),
            (KeyModifiers::SHIFT, "shift"),
        ] {
            if self.modifiers.contains(modifier) {
                write!(f, "{name}+")?;
            }
        }
        match self.code {
            KeyCode::Char(' ') => write!(f, "space"),
            KeyCode::Char(c) => write!(f, "{c}"),
            KeyCode::Enter => write!(f, "enter"),
            KeyCode::Esc => write!(f, "esc"),
            KeyCode::Tab => write!(f, "tab"),
            KeyCode::Backspace => write!(f, "backspace"),
            KeyCode::Delete => write!(f, "delete"),
            KeyCode::Insert => write!(f, "insert"),
            KeyCode::Up => write!(f, "up"),
            KeyCode::Down => write!(f, "down"),
            KeyCode::Left => write!(f, "left"),
            KeyCode::Right => write!(f, "right"),
            KeyCode::Home => write!(f, "home"),
            KeyCode::End => write!(f, "end"),
            KeyCode::PageUp => write!(f, "pageup"),
            KeyCode::PageDown => write!(f, "pagedown"),
            KeyCode::F(n) => write!(f, "f{n}"),
            other => write!(f, "{other:?}"),
        }
    }
}

fn parse_sequence(text: &str) -> Result<Vec<Key>, String> {
    let keys = text
        .split_whitespace()
        .map(Key::parse)
        .collect::<Result<Vec<_>, _>>()?;
    if keys.is_empty() {
        return Err(format!(
            "empty key \"{text}\" (write \"space\" for the space bar)"
        ));
    }
    Ok(keys)
}

fn sequence_label(keys: &[Key]) -> String {
    keys.iter()
        .map(Key::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Debug)]
struct Binding {
    action: Action,
    keys: Vec<Key>,
}

impl Binding {
    /// Two bindings clash when one sequence is a prefix of the other (the
    /// longer one could never finish), or when two ordinary actions share the
    /// same sequence.
    fn clashes_with(&self, other: &Binding) -> bool {
        let shared = self.keys.len().min(other.keys.len());
        if self.keys[..shared] != other.keys[..shared] {
            return false;
        }
        if self.keys.len() != other.keys.len() {
            return true;
        }
        self.action != other.action && !self.action.is_contextual() && !other.action.is_contextual()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeybindingsFile {
    #[serde(default)]
    diff: HashMap<String, KeyList>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum KeyList {
    One(String),
    Many(Vec<String>),
}

#[derive(Debug)]
pub struct Keymap {
    bindings: Vec<Binding>,
    overridden: HashSet<Action>,
}

impl Keymap {
    pub fn defaults() -> Self {
        Self::with_overrides(&HashMap::new()).expect("default keybindings do not clash")
    }

    fn from_toml(text: &str) -> Result<Self, String> {
        let file: KeybindingsFile = toml::from_str(text).map_err(|e| e.to_string())?;
        let mut overrides = HashMap::new();
        for (name, keys) in file.diff {
            let action = Action::from_name(&name).ok_or_else(|| {
                let names: Vec<&str> = ACTIONS.iter().map(|(_, name, _)| *name).collect();
                format!(
                    "unknown action \"{name}\" in [diff]. Actions: {}",
                    names.join(", ")
                )
            })?;
            let texts = match keys {
                KeyList::One(text) => vec![text],
                KeyList::Many(texts) => texts,
            };
            let sequences = texts
                .iter()
                .map(|text| parse_sequence(text))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("{name}: {e}"))?;
            overrides.insert(action, sequences);
        }
        Self::with_overrides(&overrides)
    }

    /// Configured actions get exactly the configured keys. A default key that
    /// clashes with a configured key is dropped, so binding `j` to `next_file`
    /// takes `j` away from `move_down` without more config.
    fn with_overrides(overrides: &HashMap<Action, Vec<Vec<Key>>>) -> Result<Self, String> {
        let configured: Vec<Binding> = overrides
            .iter()
            .flat_map(|(action, sequences)| {
                sequences.iter().map(|keys| Binding {
                    action: *action,
                    keys: keys.clone(),
                })
            })
            .collect();

        let mut bindings = Vec::new();
        for (action, _, default_keys) in ACTIONS {
            if let Some(sequences) = overrides.get(action) {
                bindings.extend(sequences.iter().map(|keys| Binding {
                    action: *action,
                    keys: keys.clone(),
                }));
                continue;
            }
            for text in *default_keys {
                let binding = Binding {
                    action: *action,
                    keys: parse_sequence(text).expect("default keys parse"),
                };
                if !configured.iter().any(|c| binding.clashes_with(c)) {
                    bindings.push(binding);
                }
            }
        }

        for (i, a) in bindings.iter().enumerate() {
            if let Some(b) = bindings[i + 1..].iter().find(|b| a.clashes_with(b)) {
                return Err(format!(
                    "\"{}\" for {} clashes with \"{}\" for {}",
                    sequence_label(&a.keys),
                    a.action.name(),
                    sequence_label(&b.keys),
                    b.action.name(),
                ));
            }
        }
        Ok(Self {
            bindings,
            overridden: overrides.keys().copied().collect(),
        })
    }

    /// Extra one-handed shortcuts must respect both explicit unbindings and
    /// the first key of any configured sequence.
    pub fn for_mobile(&self) -> Self {
        use Action::*;
        let mut bindings = self.bindings.clone();
        for (action, key) in [
            (ToggleContext, 'c'),
            (FilePicker, 'f'),
            (PrevFile, 'a'),
            (NextFile, 's'),
            (PrevHunk, 'z'),
            (NextHunk, 'x'),
        ] {
            if self.overridden.contains(&action) {
                continue;
            }
            let binding = Binding {
                action,
                keys: vec![Key::from_event(&KeyEvent::from(KeyCode::Char(key)))],
            };
            if !bindings.iter().any(|b| b.keys.starts_with(&binding.keys)) {
                bindings.insert(0, binding);
            }
        }
        Self {
            bindings,
            overridden: self.overridden.clone(),
        }
    }

    /// Adds `key` to the keys typed so far. Returns the actions bound to the
    /// finished sequence, most specific first, or nothing while a sequence
    /// such as `g g` is still incomplete.
    pub fn feed(&self, pending: &mut Vec<Key>, key: Key) -> Vec<Action> {
        pending.push(key);
        if self
            .bindings
            .iter()
            .any(|b| b.keys.len() > pending.len() && b.keys.starts_with(pending))
        {
            return Vec::new();
        }
        let actions: Vec<Action> = self
            .bindings
            .iter()
            .filter(|b| b.keys == *pending)
            .map(|b| b.action)
            .collect();
        let broke_a_sequence = actions.is_empty() && pending.len() > 1;
        pending.clear();
        if broke_a_sequence {
            // The key that broke the sequence can still start its own binding.
            return self.feed(pending, key);
        }
        actions
    }

    fn sequences(&self, action: Action) -> impl Iterator<Item = &[Key]> {
        self.bindings
            .iter()
            .filter(move |b| b.action == action)
            .map(|b| b.keys.as_slice())
    }

    /// The first key of `action`, for short hints in the UI.
    pub fn primary_label(&self, action: Action) -> Option<String> {
        self.sequences(action).next().map(sequence_label)
    }

    pub(super) fn label(&self, action: Action) -> String {
        let labels: Vec<String> = self.sequences(action).map(sequence_label).collect();
        if labels.is_empty() {
            "unbound".to_string()
        } else {
            labels.join(", ")
        }
    }

    pub fn help_sections(&self, checkpoint_active: bool) -> Vec<KeyBindSection> {
        use Action::*;
        let row = |actions: &[Action], description: &'static str| KeyBind {
            key: actions
                .iter()
                .map(|action| self.label(*action))
                .collect::<Vec<_>>()
                .join(" / "),
            description,
        };
        let mut annotations = vec![
            row(&[Copy], "Copy selection (or filename)"),
            row(&[Annotate], "Annotate selection / hunk / file"),
            row(&[ViewAnnotations], "View all annotations"),
            row(&[CopyAnnotations], "Copy all comments to the clipboard"),
        ];
        if super::rex::enabled() {
            annotations.push(row(&[SendReviewToClient], "Download review to Rex client"));
        }
        let mut sections = vec![
            KeyBindSection {
                title: "Global",
                bindings: vec![
                    row(&[Quit], "Quit"),
                    row(&[ToggleSidebar], "Toggle sidebar"),
                    row(&[FocusSidebar, FocusDiff], "Focus sidebar / diff"),
                    row(&[NextFile, PrevFile], "Next / previous file"),
                    row(&[HalfPageDown, HalfPageUp], "Scroll half page down / up"),
                    row(&[FilePicker], "Open file picker"),
                    row(&[Compare], "Choose what to compare"),
                    row(&[ToggleHidden], "Show / hide noise files"),
                    row(&[Checkpoint], "Set checkpoint"),
                    row(&[ToggleCheckpoint], "Since checkpoint / all changes"),
                    row(&[ClearCheckpoint], "Clear checkpoint"),
                    row(&[Refresh], "Refresh diff / PR"),
                    row(&[OpenInEditor], "Edit file (at hunk line if focused)"),
                    row(&[OpenInBrowser], "Open file in browser (PR mode)"),
                    row(&[NextCommit, PrevCommit], "Next / prev commit (stacked)"),
                    row(&[Help], "Show keybindings"),
                ],
            },
            KeyBindSection {
                title: "Sidebar",
                bindings: vec![
                    row(&[MoveDown, MoveUp], "Navigate files"),
                    row(&[ScrollLeft, ScrollRight], "Scroll horizontally"),
                    row(&[Open], "Open file in diff view / toggle directory"),
                    row(&[ToggleViewed], "Toggle file as viewed"),
                ],
            },
            KeyBindSection {
                title: "Diff View",
                bindings: vec![
                    row(&[MoveDown, MoveUp], "Scroll vertically"),
                    row(&[ScrollLeft, ScrollRight], "Scroll horizontally"),
                    row(&[ToggleWatch], "Toggle watch mode"),
                    row(&[ScrollToTop, ScrollToBottom], "Scroll to top / bottom"),
                    row(&[PrevHunk, NextHunk], "Focus prev / next hunk"),
                    row(&[PageUp, PageDown], "Scroll by page"),
                    row(&[ToggleViewed], "Mark viewed & next file"),
                    row(
                        &[ToggleHunkViewed],
                        if checkpoint_active {
                            "Mark file viewed since checkpoint"
                        } else {
                            "Mark hunk viewed & next hunk"
                        },
                    ),
                    row(&[ToggleNewFullscreen], "Toggle new panel fullscreen"),
                    row(&[ToggleOldFullscreen], "Toggle old panel fullscreen"),
                    row(&[ResetFullscreen], "Return to adaptive layout"),
                ],
            },
            KeyBindSection {
                title: "Search",
                bindings: vec![
                    row(&[Search], "In-file incremental search"),
                    row(
                        &[GlobalSearch],
                        "Global fuzzy search (all files, with preview)",
                    ),
                    row(&[NextMatch], "Next match (in-file)"),
                    row(&[PrevMatch], "Previous match (in-file)"),
                    row(&[Cancel], "Clear selection / search"),
                ],
            },
            KeyBindSection {
                title: "Selection & Annotations",
                bindings: annotations,
            },
        ];
        if self.primary_label(ToggleContext).is_some() {
            sections[0]
                .bindings
                .push(row(&[ToggleContext], "Show changes / all lines (mobile)"));
        }
        sections
    }
}

static KEYMAP: OnceCell<Keymap> = OnceCell::new();

/// `$XDG_CONFIG_HOME/erence/keybindings.toml`, or
/// `~/.config/erence/keybindings.toml` when `XDG_CONFIG_HOME` is not set.
pub fn config_path() -> Option<PathBuf> {
    super::config_dir().map(|dir| dir.join("keybindings.toml"))
}

/// Loads the keybindings file, if there is one. Call once before the TUI
/// starts, so a bad file fails with a readable error.
pub fn init() -> Result<(), String> {
    let keymap = match config_path() {
        None => Keymap::defaults(),
        Some(path) => match std::fs::read_to_string(&path) {
            Ok(text) => Keymap::from_toml(&text).map_err(|e| format!("{}: {e}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Keymap::defaults(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        },
    };
    let _ = KEYMAP.set(keymap);
    Ok(())
}

pub fn get() -> &'static Keymap {
    KEYMAP.get_or_init(Keymap::defaults)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str) -> Key {
        Key::parse(text).unwrap()
    }

    fn press(keymap: &Keymap, pending: &mut Vec<Key>, text: &str) -> Vec<Action> {
        keymap.feed(pending, key(text))
    }

    fn actions_for(keymap: &Keymap, text: &str) -> Vec<Action> {
        let mut pending = Vec::new();
        let mut actions = Vec::new();
        for part in text.split_whitespace() {
            actions = press(keymap, &mut pending, part);
        }
        actions
    }

    #[test]
    fn mobile_shortcuts_respect_custom_bindings_sequences_and_unbinds() {
        let base = Keymap::from_toml("[diff]\ncompare='f g'\nprev_file=[]\nnext_hunk='p'").unwrap();
        let mobile = base.for_mobile();
        assert_eq!(actions_for(&mobile, "f g"), vec![Action::Compare]);
        assert!(actions_for(&mobile, "a").is_empty());
        assert!(actions_for(&mobile, "x").is_empty());
        assert_eq!(actions_for(&mobile, "s"), vec![Action::NextFile]);
        assert_eq!(actions_for(&mobile, "ctrl+j"), vec![Action::NextFile]);
        assert_eq!(actions_for(&mobile, "z"), vec![Action::PrevHunk]);
        assert!(actions_for(&base, "s").is_empty());
    }

    #[test]
    fn defaults_bind_every_action() {
        let keymap = Keymap::defaults();
        for (action, name, _) in ACTIONS {
            if *action == Action::ToggleContext {
                assert_eq!(
                    keymap.for_mobile().primary_label(*action).as_deref(),
                    Some("c")
                );
                continue;
            }
            assert!(keymap.primary_label(*action).is_some(), "{name} has no key");
        }
    }

    #[test]
    fn terminal_events_match_parsed_keys() {
        let event = |code, modifiers| Key::from_event(&KeyEvent::new(code, modifiers));
        assert_eq!(event(KeyCode::Char('G'), KeyModifiers::SHIFT), key("G"));
        assert_eq!(event(KeyCode::Char('g'), KeyModifiers::SHIFT), key("G"));
        assert_eq!(key("shift+g"), key("G"));
        assert_eq!(event(KeyCode::Char('?'), KeyModifiers::SHIFT), key("?"));
        assert_eq!(
            event(KeyCode::BackTab, KeyModifiers::SHIFT),
            key("shift+tab")
        );
        assert_eq!(
            event(KeyCode::Char('j'), KeyModifiers::CONTROL),
            key("ctrl+j")
        );
        assert_eq!(event(KeyCode::Char(' '), KeyModifiers::NONE), key("space"));
        assert_eq!(
            event(KeyCode::Char('+'), KeyModifiers::CONTROL),
            key("ctrl++")
        );
    }

    #[test]
    fn rejects_bad_keys() {
        assert!(Key::parse("hyper+x").is_err());
        assert!(Key::parse("ctrl+").is_err());
        assert!(Key::parse("pgdn").is_err());
        assert!(parse_sequence("   ").is_err());
    }

    #[test]
    fn contextual_action_comes_before_the_ordinary_one() {
        let keymap = Keymap::defaults();
        assert_eq!(
            actions_for(&keymap, "esc"),
            vec![Action::Cancel, Action::Quit]
        );
        assert_eq!(
            actions_for(&keymap, "down"),
            vec![Action::NextMatch, Action::MoveDown]
        );
    }

    #[test]
    fn sequences_wait_for_the_next_key() {
        let keymap = Keymap::defaults();
        let mut pending = Vec::new();
        assert!(press(&keymap, &mut pending, "g").is_empty());
        assert_eq!(press(&keymap, &mut pending, "g"), vec![Action::ScrollToTop]);
        assert!(pending.is_empty());
    }

    #[test]
    fn a_broken_sequence_keeps_the_key_that_broke_it() {
        let keymap = Keymap::defaults();
        let mut pending = Vec::new();
        assert!(press(&keymap, &mut pending, "g").is_empty());
        assert_eq!(
            press(&keymap, &mut pending, "G"),
            vec![Action::ScrollToBottom]
        );
    }

    #[test]
    fn a_configured_key_moves_off_its_default_action() {
        let keymap = Keymap::from_toml("[diff]\nnext_file = \"j\"").unwrap();
        assert_eq!(actions_for(&keymap, "j"), vec![Action::NextFile]);
        assert_eq!(keymap.label(Action::MoveDown), "down");
        assert!(actions_for(&keymap, "ctrl+j").is_empty());
    }

    #[test]
    fn a_configured_key_keeps_contextual_defaults() {
        let keymap = Keymap::from_toml("[diff]\ntoggle_sidebar = \"esc\"").unwrap();
        assert_eq!(
            actions_for(&keymap, "esc"),
            vec![Action::Cancel, Action::ToggleSidebar]
        );
        assert_eq!(keymap.label(Action::Quit), "q, ctrl+c");
    }

    #[test]
    fn a_single_key_replaces_a_default_sequence_it_starts() {
        let keymap = Keymap::from_toml("[diff]\nnext_file = \"g\"").unwrap();
        assert_eq!(actions_for(&keymap, "g"), vec![Action::NextFile]);
        assert_eq!(keymap.label(Action::ScrollToTop), "unbound");
    }

    #[test]
    fn an_empty_list_unbinds_an_action() {
        let keymap = Keymap::from_toml("[diff]\ntoggle_watch = []").unwrap();
        assert!(actions_for(&keymap, "w").is_empty());
    }

    #[test]
    fn rejects_clashes_inside_the_file() {
        let err = Keymap::from_toml("[diff]\nnext_file = \"x\"\nprev_file = \"x\"").unwrap_err();
        assert!(err.contains("clashes"), "{err}");
        let err =
            Keymap::from_toml("[diff]\nscroll_to_top = \"g g\"\nnext_file = \"g\"").unwrap_err();
        assert!(err.contains("clashes"), "{err}");
    }

    #[test]
    fn rejects_unknown_names() {
        let err = Keymap::from_toml("[diff]\nexplode = \"x\"").unwrap_err();
        assert!(err.contains("unknown action \"explode\""), "{err}");
        assert!(Keymap::from_toml("[dif]\nquit = \"x\"").is_err());
    }
}
