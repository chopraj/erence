//! Optional terminal integration. Keep OSC records off pipes and never include
//! code, paths, repository names or review comments in activity messages.
use base64::{engine::general_purpose::STANDARD, Engine};
use std::io::{self, IsTerminal, Write};

use super::checkpoint::Checkpoint;
use super::state::AppState;

pub(super) fn enabled() -> bool {
    std::env::var_os("REX_BLOCK").is_some_and(|id| !id.is_empty())
}

pub(super) fn emit(sequence: &str) -> io::Result<()> {
    let write = |out: &mut dyn Write| {
        out.write_all(sequence.as_bytes())?;
        out.flush()
    };
    if io::stdout().is_terminal() {
        return write(&mut io::stdout().lock());
    }
    #[cfg(unix)]
    return write(&mut std::fs::OpenOptions::new().write(true).open("/dev/tty")?);
    #[cfg(not(unix))]
    Err(io::Error::other("no terminal"))
}

fn report(state: &str, message: &str, progress: Option<usize>) {
    if !enabled() {
        return;
    }
    let mut body = format!("id=erence:state={state}");
    if !message.is_empty() {
        body.push_str(&format!(":app=erence:msg={}", STANDARD.encode(message)));
    }
    if let Some(n) = progress {
        body.push_str(&format!(":progress={}", n.min(100)));
    }
    let _ = emit(&format!("\x1b]7501;{body}\x1b\\"));
}

pub(super) fn loading() {
    report("working", "Loading review", None);
}

pub(crate) fn failed() {
    report("error", "Could not load review", None);
}

pub(super) fn fetching(done: usize, total: usize) {
    if !enabled() || total == 0 {
        return;
    }
    let percent = done * 100 / total;
    if done == 1 || percent / 5 != ((done - 1) * 100 / total) / 5 {
        report(
            "working",
            &format!("Fetching PR · {done}/{total} versions"),
            Some(percent),
        );
    }
}

#[derive(Default)]
pub(super) struct Activity {
    previous: Option<(&'static str, String)>,
    invalidated: usize,
    watched_edit: bool,
}

impl Activity {
    pub fn changed(&mut self, previous_viewed: usize, state: &AppState, watched_edit: bool) {
        self.invalidated += previous_viewed.saturating_sub(state.viewed_files.len());
        self.watched_edit |= watched_edit;
    }

    pub fn acknowledge(&mut self) {
        self.invalidated = 0;
        self.watched_edit = false;
    }

    pub fn update(&mut self, state: &AppState, checkpoint: &Checkpoint) {
        if !enabled() {
            return;
        }
        let next = self.summary(state, checkpoint);
        if self.previous.as_ref() != Some(&next) {
            report(next.0, &next.1, None);
            self.previous = Some(next);
        }
    }

    fn summary(&self, state: &AppState, checkpoint: &Checkpoint) -> (&'static str, String) {
        let viewed = state.viewed_files.len();
        let total = state.file_diffs.len();
        let outdated = state
            .annotations
            .iter()
            .filter(|note| note.outdated)
            .count();
        let complete = total > 0 && viewed == total;
        let mut messages = Vec::new();
        if checkpoint.away && checkpoint.pending_count > 0 {
            messages.push(format!(
                "{} changed since checkpoint",
                checkpoint.pending_count
            ));
        } else if self.watched_edit && self.invalidated == 0 && !checkpoint.away {
            messages.push("Changes detected".to_owned());
        }
        if self.invalidated > 0 {
            messages.push(format!("Re-review {}", self.invalidated));
        }
        if outdated > 0 {
            messages.push(format!("Outdated comments · {outdated}"));
        }
        let ready = !messages.is_empty() || complete;
        if complete {
            messages.push(format!("Review complete · {total}/{total}"));
        } else {
            messages.push(format!("{viewed}/{total} viewed"));
        }
        if !state.annotations.is_empty() && outdated == 0 {
            messages.push(format!("Comments · {}", state.annotations.len()));
        }
        (if ready { "done" } else { "idle" }, messages.join(" · "))
    }

    pub fn clear(&self) {
        report("clear", "", None);
    }
}

/// In a Rex pane the person pressing y may be on a different computer.
/// OSC 52 routes the copy to the client that owns this terminal.
pub(super) fn copy(text: &str) -> io::Result<()> {
    if enabled() {
        return emit(&format!("\x1b]52;c;{}\x1b\\", STANDARD.encode(text)));
    }
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.set_text(text))
        .map_err(io::Error::other)
}

/// Let Rex identify the connected client from the calling block. Never open
/// the host's browser as a fallback if the client is disconnected.
pub(super) fn open(target: &std::ffi::OsStr) -> io::Result<()> {
    let output = std::process::Command::new("rex")
        .args(["open", "--"])
        .arg(target)
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        let error = String::from_utf8_lossy(&output.stderr);
        Err(io::Error::other(
            error
                .lines()
                .next()
                .unwrap_or("No Rex client available")
                .to_owned(),
        ))
    }
}

/// The CLI transfers local files before returning. Send a Markdown file
/// only on the user's explicit export action, never on an ordinary save.
pub(super) fn export(text: &str) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    const LOCAL_FILE_REFUSAL: &str = "Error: Rex opens a file link only from a terminal on another computer, by downloading the file.";

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("erence-review.md");
    std::fs::write(&path, text)?;
    match open(path.as_os_str()) {
        // Rex 1.0.1 refuses file transfers to the same Mac. Other errors can
        // mean the remote client disconnected, so never open those on the host.
        #[cfg(target_os = "macos")]
        Err(error) if error.to_string() == LOCAL_FILE_REFUSAL => {
            let output = std::process::Command::new("/usr/bin/open")
                .arg(&path)
                .output()?;
            if !output.status.success() {
                return Err(io::Error::other(
                    String::from_utf8_lossy(&output.stderr).trim().to_owned(),
                ));
            }
            // Launch Services returns before the editor has read the file.
            let _ = dir.keep();
            Ok(())
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::diff::state::AnnotationTarget;
    use crate::command::diff::types::{FileDiff, FileStatus};

    #[test]
    fn watch_reports_changed_content_and_lost_marks_without_exposing_code() {
        let mut activity = Activity::default();
        let mut checkpoint = Checkpoint::default();
        let mut state = AppState::new(vec![], None);
        let mut file = FileDiff {
            filename: "private.rs".into(),
            status: FileStatus::Modified,
            old_content: "old".into(),
            new_content: "private value".into(),
            is_binary: false,
        };
        assert_eq!(activity.summary(&state, &checkpoint).0, "idle");
        let changed = state.reload(vec![file.clone()], None);
        activity.changed(0, &state, changed);
        assert_eq!(
            activity.summary(&state, &checkpoint),
            ("done", "Changes detected · 0/1 viewed".into())
        );
        activity.acknowledge();
        let changed = state.reload(vec![file.clone()], None);
        activity.changed(0, &state, changed);
        assert_eq!(activity.summary(&state, &checkpoint).0, "idle");
        state.viewed_files.insert(0);
        assert_eq!(
            activity.summary(&state, &checkpoint),
            ("done", "Review complete · 1/1".into())
        );
        file.new_content.push('!');
        let changed = state.reload(vec![file], None);
        activity.changed(1, &state, changed);
        checkpoint.away = true;
        checkpoint.pending_count = 1;
        assert_eq!(
            activity.summary(&state, &checkpoint).1,
            "1 changed since checkpoint · Re-review 1 · 0/1 viewed"
        );
        state.add_annotation(
            "private.rs".into(),
            AnnotationTarget::File,
            "private thought".into(),
            std::time::SystemTime::now(),
        );
        state.reload(vec![], None);
        activity.acknowledge();
        checkpoint.away = false;
        assert_eq!(
            activity.summary(&state, &checkpoint),
            ("done", "Outdated comments · 1 · 0/0 viewed".into())
        );
    }
}
