use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

use crate::commit_reference::CommitReference;

/// VCS backend override option
#[derive(Copy, Clone, PartialEq, Eq, ValueEnum, Debug)]
pub enum VcsOverride {
    /// Use git backend
    Git,
    /// Use jj (Jujutsu) backend
    Jj,
}

#[derive(Parser)]
#[command(version, about)]
pub struct Cli {
    /// Path to a JSON file with theme and wrap settings
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Version control system to use (auto-detected if not specified)
    #[arg(value_enum, long = "vcs")]
    pub vcs: Option<VcsOverride>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Launch the adaptive unified and side-by-side diff viewer
    Diff(DiffOptions),
    #[command(hide = true)]
    Resume { id: String },
}

#[derive(clap::Args, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct DiffOptions {
    /// Commit reference: SHA, HEAD, HEAD~3..HEAD, main..feature, main...feature,
    /// main...- (this branch + uncommitted changes since it left main)
    /// Can also be a PR number or URL (e.g., 123 or https://github.com/owner/repo/pull/123)
    #[arg(value_parser = clap::value_parser!(CommitReference))]
    pub reference: Option<CommitReference>,

    /// Show only staged changes (HEAD vs index; Git only)
    #[arg(long, visible_alias = "cached", conflicts_with_all = ["unstaged", "reference", "pr", "detect_pr", "stacked"])]
    pub staged: bool,

    /// Show only unstaged tracked changes (index vs working tree; Git only)
    #[arg(long, conflicts_with_all = ["staged", "reference", "pr", "detect_pr", "stacked"])]
    pub unstaged: bool,

    /// Use the phone layout at any terminal width (automatic below 64 columns)
    #[arg(long, conflicts_with = "no_mobile")]
    pub mobile: bool,

    /// Keep desktop controls even in a narrow terminal
    #[arg(long)]
    pub no_mobile: bool,

    /// Checkpoint on Rex overlay hide and show changes on return
    #[arg(long, hide = true)]
    pub rex_overlay: bool,

    /// Start a temporary review without reading or writing saved progress
    #[arg(long)]
    pub no_resume: bool,

    /// Open the compare picker at start, to choose a branch or staged/unstaged changes
    #[arg(long, conflicts_with_all = ["pr", "detect_pr", "stacked"])]
    pub pick: bool,

    /// View a GitHub pull request (number or URL)
    #[arg(long)]
    pub pr: Option<String>,

    /// Detect the PR associated with the current branch and view it
    #[arg(long = "detect-pr", conflicts_with = "pr")]
    pub detect_pr: bool,

    /// Filter to specific files
    #[arg(short, long)]
    pub file: Option<Vec<String>>,

    /// Watch for file changes and auto-reload
    #[arg(short, long)]
    pub watch: bool,

    /// Color theme (e.g., dracula, nord, gruvbox-dark, catppuccin-mocha)
    #[arg(short, long)]
    pub theme: Option<String>,

    /// Show commits stacked (commit-by-commit navigation with ctrl+l/h)
    #[arg(long)]
    pub stacked: bool,

    /// Initially focus on this file path
    #[arg(long)]
    pub focus: Option<String>,

    /// Origin repository in owner/repo format (default: origin git remote)
    #[arg(long)]
    pub origin: Option<String>,

    /// Soft-wrap long diff lines instead of scrolling horizontally
    #[arg(long)]
    pub wrap: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vcs_git_parses() {
        let cli = Cli::try_parse_from(["erence", "--vcs", "git", "diff"]).unwrap();
        assert_eq!(cli.vcs, Some(VcsOverride::Git));
    }

    #[test]
    fn test_vcs_jj_parses() {
        let cli = Cli::try_parse_from(["erence", "--vcs", "jj", "diff"]).unwrap();
        assert_eq!(cli.vcs, Some(VcsOverride::Jj));
    }

    #[test]
    fn test_vcs_not_specified() {
        let cli = Cli::try_parse_from(["erence", "diff"]).unwrap();
        assert_eq!(cli.vcs, None);
    }

    #[test]
    fn test_diff_index_filters() {
        for flag in ["--staged", "--cached", "--unstaged"] {
            let cli = Cli::try_parse_from(["erence", "diff", flag, "--watch", "--file", "a.txt"])
                .unwrap();
            let Commands::Diff(options) = cli.command else {
                panic!("expected diff")
            };
            assert_eq!(options.staged, flag != "--unstaged");
            assert_eq!(options.unstaged, flag == "--unstaged");
            assert!(options.watch);
            for incompatible in [
                vec!["HEAD"],
                vec!["--pr", "142"],
                vec!["--detect-pr"],
                vec!["--stacked"],
                vec![if flag == "--unstaged" {
                    "--staged"
                } else {
                    "--unstaged"
                }],
            ] {
                let mut args = vec!["erence", "diff", flag];
                args.extend(incompatible);
                assert!(Cli::try_parse_from(args).is_err());
            }
        }
    }

    #[test]
    fn test_diff_wrap_flag_parses() {
        let cli = Cli::try_parse_from(["erence", "diff", "--wrap"]).unwrap();
        let Commands::Diff(options) = cli.command else {
            panic!("expected diff")
        };
        assert!(options.wrap);
    }

    #[test]
    fn rejects_removed_commands_and_flags() {
        for command in ["explain", "list", "draft", "operate", "configure"] {
            let err = Cli::try_parse_from(["erence", command]).err().unwrap();
            assert_eq!(err.kind(), clap::error::ErrorKind::InvalidSubcommand);
        }
        for flag in ["--provider", "--model", "--api-key", "-p", "-m", "-k"] {
            assert!(Cli::try_parse_from(["erence", flag, "value", "diff"]).is_err());
        }
    }
}
