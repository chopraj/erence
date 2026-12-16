//! Rex restores an executable plus an opaque id. Keep mutable options out of
//! both shell command strings and the trust rule. Review owns the actual notes.
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::rex;
use super::{DiffOptions, PrInfo};
use crate::vcs::VcsBackendType;

static TOKEN: OnceLock<String> = OnceLock::new();

/// Called before starting threads or subprocesses. The terminal token must
/// never reach a Git helper, an editor, or a logged command line.
pub(crate) fn init() {
    if let Ok(token) = std::env::var("OSC7577_TOKEN") {
        std::env::remove_var("OSC7577_TOKEN");
        if rex::enabled() && !token.is_empty() {
            let _ = TOKEN.set(token);
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Launch {
    cwd: PathBuf,
    backend: String,
    options: DiffOptions,
}

fn directory() -> io::Result<PathBuf> {
    super::review::state_home()
        .map(|dir| dir.join("erence/rex/v1"))
        .ok_or_else(|| io::Error::other("No state directory for Rex resume"))
}

fn id_for(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(crate) fn load(id: &str) -> io::Result<(DiffOptions, VcsBackendType)> {
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("Invalid review ID"));
    }
    let bytes = fs::read(directory()?.join(format!("{id}.json")))?;
    if id_for(&bytes) != id {
        return Err(io::Error::other("Saved launch settings have changed"));
    }
    let launch: Launch = serde_json::from_slice(&bytes)?;
    if std::env::current_dir()? != launch.cwd {
        return Err(io::Error::other("Review belongs to another directory"));
    }
    let backend = match launch.backend.as_str() {
        "git" => VcsBackendType::Git,
        "jj" => VcsBackendType::Jj,
        _ => return Err(io::Error::other("Unknown saved VCS")),
    };
    Ok((launch.options, backend))
}

fn signed(token: &str, pid: u32, time: u64, fields: &str) -> String {
    let body = format!("pid={pid}:time={time}:{fields}");
    let mac = Sha256::new()
        .chain_update(&body)
        .chain_update(b":")
        .chain_update(token)
        .finalize();
    format!("\x1b]7577;{body}:mac={mac:x}\x1b\\")
}

fn send(token: &str, fields: &str) -> io::Result<()> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    rex::emit(&signed(token, std::process::id(), now.as_secs(), fields))
}

pub(super) fn clear() {
    if let Some(token) = TOKEN.get() {
        let _ = send(token, "clear=1");
    }
}

fn resolved_options(options: &DiffOptions, pr: Option<&PrInfo>, watching: bool) -> DiffOptions {
    let mut opts = options.clone();
    opts.pick = false;
    opts.focus = None;
    opts.watch = watching;
    if let Some(pr) = pr {
        // Freeze --detect-pr and shorthand references to the actual PR.
        opts.pr = Some(format!(
            "https://github.com/{}/{}/pull/{}",
            pr.repo_owner, pr.repo_name, pr.number
        ));
        opts.origin = None;
        opts.detect_pr = false;
        opts.reference = None;
    }
    opts
}

pub(super) fn register(
    options: &DiffOptions,
    pr: Option<&PrInfo>,
    watching: bool,
    backend: &str,
) -> io::Result<()> {
    let Some(token) = TOKEN.get().filter(|_| !options.no_resume) else {
        return Ok(());
    };
    let launch = Launch {
        cwd: std::env::current_dir()?,
        backend: backend.into(),
        options: resolved_options(options, pr, watching),
    };
    let bytes = serde_json::to_vec(&launch)?;
    let id = id_for(&bytes);
    let dir = directory()?;
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{id}.json"));
    if fs::read(&path).ok().as_deref() != Some(&bytes) {
        let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
        temp.write_all(&bytes)?;
        temp.persist(&path)?;
    }
    let exe = std::env::current_exe()?.canonicalize()?;
    let encode = |path: &std::path::Path| {
        path.to_str()
            .filter(|s| !s.chars().any(char::is_control))
            .map(|s| STANDARD.encode(s))
            .ok_or_else(|| io::Error::other("Path cannot be encoded for Rex"))
    };
    let fields = format!(
        "argv={},{},{}:cwd={}",
        encode(&exe)?,
        STANDARD.encode("resume"),
        STANDARD.encode(id),
        encode(&launch.cwd)?
    );
    send(token, &fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_rex_protocol_vector() {
        let report = signed(
            "dummy-token-replace-me",
            74877,
            1795543200,
            "argv=bnZpbQ==,LVM=,L2hvbWUvdXNlci8ubG9jYWwvc3RhdGUvbnZpbS9zZXNzaW9ucy84ZjJjMWQudmlt",
        );
        assert!(report.ends_with(
            ":mac=9dbb99bfb856749a87563839d7ce9062818d78cf25909db93f309e0cd3b1909b\x1b\\"
        ));
        assert!(!report.contains("dummy-token"));
    }

    #[test]
    fn never_load_paths_as_ids() {
        assert!(load("../other").is_err());
        assert!(load(&"/".repeat(64)).is_err());
    }

    #[test]
    fn resumes_the_detected_pr_even_after_switching_branches() {
        let options = DiffOptions {
            origin: Some("upstream".into()),
            detect_pr: true,
            ..Default::default()
        };
        let pr = PrInfo {
            number: 17,
            node_id: "node".into(),
            repo_owner: "me".into(),
            repo_name: "work".into(),
            base_ref: "main".into(),
            head_ref: "topic".into(),
            base_repo_owner: "me".into(),
            head_repo_owner: None,
        };
        let opts = resolved_options(&options, Some(&pr), false);
        assert_eq!(
            opts.pr.as_deref(),
            Some("https://github.com/me/work/pull/17")
        );
        assert!(!opts.detect_pr && opts.origin.is_none() && opts.reference.is_none());
    }

    #[test]
    fn restores_the_comparison_not_the_startup_picker_or_focus() {
        let options = DiffOptions {
            pick: true,
            focus: Some("first.rs".into()),
            file: Some(vec!["first.rs".into(), "two words.rs".into()]),
            reference: Some("main...-".parse().unwrap()),
            wrap: true,
            ..Default::default()
        };
        let opts = resolved_options(&options, None, true);
        assert!(opts.watch && opts.wrap && !opts.pick);
        assert_eq!(opts.focus, None);
        assert_eq!(opts.file, options.file);
        assert_eq!(opts.reference, options.reference);
    }
}
