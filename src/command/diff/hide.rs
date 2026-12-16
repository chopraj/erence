//! Hides noise files, such as lockfiles, from the diff.
//!
//! The patterns come from `hide` in the `[diff]` table of
//! `~/.config/erence/config.toml` and use .gitignore rules.

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use once_cell::sync::OnceCell;
use serde::Deserialize;

use super::types::FileDiff;

const DEFAULT_PATTERNS: &[&str] = &[
    "*.lock",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "bun.lockb",
    "go.sum",
];

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    #[serde(default)]
    diff: DiffSection,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct DiffSection {
    hide: Option<Vec<String>>,
}

pub struct HideRules(Gitignore);

impl HideRules {
    fn new<S: AsRef<str>>(patterns: &[S]) -> Result<Self, String> {
        let mut builder = GitignoreBuilder::new("");
        for pattern in patterns {
            builder
                .add_line(None, pattern.as_ref())
                .map_err(|e| format!("hide: {e}"))?;
        }
        builder.build().map(Self).map_err(|e| format!("hide: {e}"))
    }

    fn defaults() -> Self {
        Self::new(DEFAULT_PATTERNS).expect("the default hide patterns are valid")
    }

    fn from_toml(text: &str) -> Result<Self, String> {
        let file: ConfigFile = toml::from_str(text).map_err(|e| e.to_string())?;
        match file.diff.hide {
            Some(patterns) => Self::new(&patterns),
            None => Ok(Self::defaults()),
        }
    }

    fn is_hidden(&self, path: &str) -> bool {
        self.0.matched_path_or_any_parents(path, false).is_ignore()
    }
}

static RULES: OnceCell<HideRules> = OnceCell::new();

/// Loads the config file, if there is one. Call once before the TUI starts,
/// so a bad file fails with a readable error.
pub fn init() -> Result<(), String> {
    let rules = match super::config_dir().map(|dir| dir.join("config.toml")) {
        None => HideRules::defaults(),
        Some(path) => match std::fs::read_to_string(&path) {
            Ok(text) => {
                HideRules::from_toml(&text).map_err(|e| format!("{}: {e}", path.display()))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HideRules::defaults(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        },
    };
    let _ = RULES.set(rules);
    Ok(())
}

/// Splits `file_diffs` into the files to show and the hidden files.
pub fn partition(file_diffs: Vec<FileDiff>) -> (Vec<FileDiff>, Vec<FileDiff>) {
    let rules = RULES.get_or_init(HideRules::defaults);
    file_diffs
        .into_iter()
        .partition(|diff| !rules.is_hidden(&diff.filename))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_hide_lockfiles_at_any_depth() {
        let rules = HideRules::defaults();
        assert!(rules.is_hidden("Cargo.lock"));
        assert!(rules.is_hidden("admin-portal/bun.lock"));
        assert!(rules.is_hidden("web/package-lock.json"));
        assert!(!rules.is_hidden("src/lock.rs"));
        assert!(!rules.is_hidden("package.json"));
    }

    #[test]
    fn patterns_follow_gitignore_rules() {
        let rules = HideRules::from_toml(
            r#"
            [diff]
            hide = ["generated/", "/docs/*.md", "*.snap", "!keep.snap"]
            "#,
        )
        .unwrap();
        assert!(rules.is_hidden("src/generated/api.ts"));
        assert!(rules.is_hidden("docs/guide.md"));
        assert!(!rules.is_hidden("src/docs/guide.md"));
        assert!(rules.is_hidden("tests/a.snap"));
        assert!(!rules.is_hidden("tests/keep.snap"));
        // A configured list replaces the defaults.
        assert!(!rules.is_hidden("Cargo.lock"));
    }

    #[test]
    fn an_empty_list_hides_nothing() {
        let rules = HideRules::from_toml("[diff]\nhide = []\n").unwrap();
        assert!(!rules.is_hidden("Cargo.lock"));
    }

    #[test]
    fn rejects_unknown_settings() {
        assert!(HideRules::from_toml("[diff]\nhidden = []\n").is_err());
        assert!(HideRules::from_toml("[diffs]\n").is_err());
    }
}
