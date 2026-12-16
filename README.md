# erence

A fast terminal diff viewer and code review TUI, written in Rust.

> **erence** is a fork of [lumen](https://github.com/jnsahaj/lumen). It installs as `erence` (for example `erence diff`), so it can sit next to an upstream `lumen` install. It adds [adaptive layouts and review resume](#adaptive-layout-and-review-resume), [custom keybindings](#custom-keybindings), a [compare picker](#compare-picker), `--staged`/`--unstaged` views, a [branch + uncommitted](#compare-picker) view (`main...-`), and [hidden noise files](#hide-noise-files).

Review changes in Git or Jujutsu, compare branches, and annotate lines, hunks, or whole files. In a GitHub pull request, you can sync viewed files with GitHub.

In [Rex](#reviewing-in-rex), press `Ctrl+B` then `d` to pop up the diff. Hide it, make another edit and bring it back to see just the new changes.

## Installation

With Rust and Cargo installed, run the following from the repository root.

```bash
cargo install --locked --path .
```

For a Git-only build, add `--no-default-features`. For GitHub pull requests, install the [GitHub CLI](https://cli.github.com/) and sign in with `gh auth login`.

## Usage

Run `erence diff` in a repository. Press `?` for keybindings or `q` to quit.

<img width="3456" height="2122" alt="image" src="https://github.com/user-attachments/assets/757e1187-1615-4e90-bee2-5a1f59ec0960" />

```bash
# View uncommitted changes
erence diff

# View staged changes only (HEAD vs index; Git only)
erence diff --staged # --cached is an alias

# View unstaged tracked changes only (index vs working tree; Git only)
erence diff --unstaged

# Pick what to compare from a list (also: press b in the viewer)
erence diff --pick

# View changes for a specific commit
erence diff HEAD~1

# View changes between branches
erence diff main..feature/A

# View this branch's commits plus uncommitted changes, since it left main
erence diff main...-

# View changes in a GitHub Pull Request
erence diff --pr 123 # (--pr is optional)
erence diff https://github.com/owner/repo/pull/123

# Open the PR associated with the current branch
erence diff --detect-pr

# Filter to specific files
erence diff --file src/main.rs --file src/lib.rs

# Watch mode - auto-refresh on file changes
erence diff --watch

# Stacked mode - review commits one by one
erence diff main..feature --stacked

# Jump to a specific file on open
erence diff --focus src/main.rs

# Soft-wrap long lines (also settable in lumen.config.json)
erence diff --wrap
```

`--staged` and `--unstaged` are mutually exclusive and cannot be combined with
commit references, PR modes, or `--stacked`. Both support `--file` and `--watch`.

### Adaptive layout and review resume

Run `erence diff` in a terminal pane. With at least 100 columns available for the diff, erence shows old and new code side by side. In a narrower pane it shows a unified diff, with removed lines marked `-` and additions marked `+`. Resize or zoom the pane to switch layouts while keeping your place.

- Below 64 columns the [phone layout](#phone-layout) opens files in a full-screen explorer. In wider panes, `Tab` toggles the sidebar.
- Press `[` or `]` to see just the old or new version. Press `=` to return to the adaptive layout.
- Added and deleted files use the full diff area at any width.

Reopen the same comparison to resume your file, scroll position, focused hunk, saved comments, viewed files and hunks, and sidebar choice. In stacked mode erence remembers the active commit and keeps separate progress for each commit. GitHub remains the source of viewed files for PR reviews.

Progress is separate for each worktree, branch, comparison and file filter. A PR is identified by its repository and number. Switching comparisons with `b` saves the previous review. Use `--focus path/to/file` to override the starting file, or `erence diff --no-resume` for a temporary session that leaves saved progress untouched.

If a file changes, its viewed marks reset. Comments whose original lines changed are marked outdated in `I` and exported without a code snippet. Hiding files with `H` keeps their comments.

Erence saves after a second of inactivity and on normal exit. It stores local JSON files under `$XDG_STATE_HOME/erence/reviews/v1/` (default `~/.local/state/erence/reviews/v1/`). They contain comment text, paths, positions and content hashes. No file bodies are saved. To clear all local reviews, close erence and remove that directory.

### Phone layout

The phone layout turns on below 64 columns, including when you resize a running Rex review. It wraps code, uses a smaller line-number gutter and keeps two lines of context next to each change. Run `erence diff --mobile` to keep it at any width or `erence diff --no-mobile` to keep the desktop controls. Widening a pane in automatic mode restores the desktop sidebar and wrapping preferences.

| Tap | Keyboard | Action |
| --- | --- | --- |
| Filename or **Files** | `1` or `Tab` | Browse changed files and folders. |
| Search field in Files | `f` or `Ctrl+P` from the diff | Search changed paths. Type part of a name and press Return. |
| **Prev** or **Next** | `a` or `s` | Move between files. |
| | `z` or `x` | Jump to the previous or next hunk. |
| **Done** or **Undo** | `Space` | Toggle viewed status. Marking a file viewed advances to the next unviewed file if available. In PR mode this also updates GitHub. |
| Collapsed lines | | Expand one section. |
| Diff title | `c` | Switch between changes only and all lines. |

In Files, tap a folder to fold it or a file to return to the diff. The bottom tabs filter by **All**, **Unreviewed** and **Viewed**. With the keyboard, use `j` / `k` or the arrows to browse, left / right to switch filters, `/` to search, Return to open and Esc to go back. Taps require a terminal client that sends mouse events. The single-letter shortcuts work without mouse input and respect [custom keybindings](#custom-keybindings).

### Reviewing in Rex

Install erence on the machine running the Rex server. The example configuration expects `~/.local/bin/erence`. From this repository you can install there with `cargo install --locked --path . --root "$HOME/.local"`. If you use a different install location, set `erence_bin` to the absolute executable path.

Add [contrib/rex.lua](contrib/rex.lua) once to `~/.config/rex/init.lua`, then run `rex config check` and `rex config reload`. The two actions use a `Ctrl+B` prefix. You can change the two `rex.bind` lines to suit your setup.

| Keys | Action |
| --- | --- |
| `Ctrl+B` then `d` | Open a floating, watched review of the focused terminal's worktree. Repeat inside the viewer to hide it. |
| `Ctrl+B` then `Shift+D` | Open a side-by-side split, dock a floating review or float the focused split. |
| `q` | Quit the viewer and clear its Rex restore command. |
| `y` / `Y` | Copy the selection or filename / all comments as Markdown to the Rex client clipboard. |
| `o` | In a PR, open the current file on GitHub in the client's browser. |
| `O` or `I` then `O` | Send `erence-review.md` to the connected client through `rex open`. Use `I` then `o` to save on the host instead. |

Each worktree gets its own viewer within a Rex window. Hiding it keeps the process alive. Rex activity shows PR fetch progress, watched edits, files that need another review, outdated comments and review completion. The activity messages contain counts only, with no code, paths or comments.

When Rex supplies a [program resume token](https://www.superlogical.com/rex/docs/build/program-resume), erence registers a restart command for the current comparison, including changes made with `b` or `w`. It resolves detected PRs to a specific PR URL. The command uses an ID that identifies local launch settings under `$XDG_STATE_HOME/erence/rex/v1/` (default `~/.local/state/erence/rex/v1/`). It reopens the saved review in its original directory. Use `--no-resume` to skip both restart registration and saved progress.

### Changes since a checkpoint

Hiding the Rex viewer with the shortcut takes an in-memory checkpoint. On return, erence compares the current files with what you last saw, including edits within files that were already dirty. If nothing changed, the full review stays visible.

These keys also work in an ordinary terminal, for local working tree, staged and unstaged comparisons.

| Keys | Action |
| --- | --- |
| `C` | Set or replace a manual checkpoint. It stays pinned across hides. |
| `v` | Switch between changes since the checkpoint and the full review. |
| `m` | Mark the file viewed in the checkpoint view. In the full review this marks a hunk. |
| `V` | Clear the checkpoint and return to the full review. The next hide can set a new one. |

Review comments are shared between views. Viewed marks and scroll positions are separate. Quitting or restarting restores the normal saved review and discards the temporary checkpoint and its file contents.

### Compare picker

Press `b` in the viewer (or start with `--pick`) to choose what to compare. Type to filter the list.

- **Uncommitted changes**, **Staged changes** and **Unstaged changes** switch the view at once.
- **`<branch> + uncommitted`** asks for a base next, then shows all your work since the branch left the base: its commits and the uncommitted changes. This is `erence diff main...-` on the command line.
- A **branch** asks for a base next. The default branch (`origin/HEAD`, `main` or `master`) comes first. The viewer then shows `base...branch`: the changes on the branch since it left the base.
- Branches are listed newest first: local branches, then remote branches. A remote branch at the same commit as its local branch is hidden.
- `esc` goes back one step, then closes the picker.

The footer always shows what you compare, for example `feature · unstaged`, `main...feature` or `main...feature + uncommitted`. The picker does not work in PR or stacked mode.

### Hide noise files

erence hides lockfiles from the diff. The footer shows how many files it hides. Press `H` to show or hide them.

To set your own list, put `hide` in `~/.config/erence/config.toml` (or `$XDG_CONFIG_HOME/erence/config.toml`). The patterns use .gitignore rules, and your list replaces the default list:

```toml
[diff]
hide = [
  "*.lock", "package-lock.json", "npm-shrinkwrap.json", "pnpm-lock.yaml", "bun.lockb", "go.sum", # the defaults
  "generated/",     # a folder with this name, at any depth
  "/docs/*.md",     # a leading / matches from the repo root only
  "!keep.lock",     # ! shows a file again
]
```

Set `hide = []` to show all files.

### Stacked Diff Mode

Review a range of commits one at a time with `--stacked`:

```bash
erence diff main..feature --stacked
erence diff HEAD~5..HEAD --stacked
```

This displays each commit individually, letting you navigate through them:
- `ctrl+h` / `ctrl+l`: Previous / next commit
- Click the `‹` / `›` arrows in the header

The header shows the current commit position, SHA, and message. Viewed files are tracked per commit, so your progress is preserved when navigating.

When viewing a PR, you can mark files as viewed (syncs with GitHub) using the `space` keybinding.

### Theme and line wrapping

Use `erence diff --theme dracula --wrap` for a single review. To save display preferences, put the following in `~/.config/lumen/lumen.config.json` or specify a JSON file with `erence --config path/to/config.json diff`.

```json
{
  "theme": "dracula",
  "wrap": true
}
```

Only `theme` and `wrap` are read from this file. Existing files work without editing. The theme flag takes precedence over the file, followed by `LUMEN_THEME` and automatic detection.

**Available themes**

| Theme | Value |
|-------|-------|
| Default (auto-detect) | `dark`, `light` |
| Catppuccin | `catppuccin-mocha`, `catppuccin-latte` |
| Dracula | `dracula` |
| Nord | `nord` |
| One Dark | `one-dark` |
| Gruvbox | `gruvbox-dark`, `gruvbox-light` |
| Solarized | `solarized-dark`, `solarized-light` |
| Flexoki | `flexoki-dark`, `flexoki-light` |

### Selection & Annotations

**Selection**: Click-drag in the content area for character-level selection, or on line numbers for line-level selection. Selected text can be copied or annotated.

**Annotations**: Add review comments at three levels of granularity:
- **Selection** — select lines with mouse, press `i` to annotate the selected range
- **Hunk** — focus a hunk with `{`/`}`, press `i` to annotate the hunk
- **File** — press `i` with no selection or hunk focus to annotate the whole file

Annotated lines display a `▍` gutter indicator. Press `I` to view, edit, or delete annotations. Press `Y` to [copy all comments as Markdown](#exporting-review-comments).

### Keybindings

- `j/k` or arrow keys: Navigate
- `{/}`: Jump between hunks
- `w`: Toggle watch mode
- `tab`: Toggle sidebar
- `space`: Mark file as viewed
- `e`: Open file in editor
- `y`: Copy selection (or filename)
- `i`: Annotate selection / hunk / file
- `I`: View all annotations
- `Y`: Copy all comments to the clipboard
- `ctrl+h/l`: Previous/next commit (stacked mode)
- `b`: Choose what to compare
- `H`: Show / hide noise files
- `?`: Show all keybindings

### Custom keybindings

Put a `[diff]` table in `~/.config/erence/keybindings.toml` (or `$XDG_CONFIG_HOME/erence/keybindings.toml`). Each entry replaces all keys of one action. Actions you leave out keep their defaults.

```toml
[diff]
next_file = ["J", "ctrl+j"]   # one key or a list of keys
prev_file = "K"
scroll_to_top = ["home", "g g"] # "g g" is a sequence: g, then g
toggle_watch = []               # an empty list unbinds the action
```

Key syntax: a character (`j`, `J`, `?`, `{`), or a name: `space`, `enter`, `esc`, `tab`, `backspace`, `delete`, `insert`, `up`, `down`, `left`, `right`, `home`, `end`, `pageup`, `pagedown`, `f1`–`f12`. Add modifiers with `ctrl+`, `alt+`, `shift+` or `super+`. `shift+j` is the same key as `J`. Separate keys with spaces to make a sequence.

When you give an action a key that another action has by default, that other action loses the key. `cancel`, `next_match` and `prev_match` keep theirs, because they only apply while a search or selection is active. A key that two of your entries share, or a sequence that starts with another key of yours, is an error. erence stops and names the clash.

Press `?` in the viewer to see the keys in effect. These are the actions and their defaults:

```toml
[diff]
cancel = ["esc", "ctrl+c"]       # clear the selection, then the search
next_match = ["n", "down"]       # only while a search is active
prev_match = ["N", "up"]         # only while a search is active
quit = ["q", "esc", "ctrl+c"]
focus_sidebar = "1"
focus_diff = "2"
toggle_sidebar = "tab"
next_file = "ctrl+j"
prev_file = "ctrl+k"
next_commit = "ctrl+l"           # stacked mode
prev_commit = "ctrl+h"           # stacked mode
half_page_down = "ctrl+d"
half_page_up = "ctrl+u"
page_down = "pagedown"
page_up = "pageup"
move_down = ["j", "down"]
move_up = ["k", "up"]
scroll_left = ["h", "left"]
scroll_right = ["l", "right"]
scroll_to_top = "g g"
scroll_to_bottom = "G"
open = "enter"                   # sidebar: open file / toggle directory
toggle_viewed = "space"
next_hunk = "}"
prev_hunk = "{"
toggle_hunk_viewed = "m"
toggle_new_fullscreen = "]"
toggle_old_fullscreen = "["
reset_fullscreen = "="
file_picker = "ctrl+p"
search = "/"
global_search = "ctrl+f"
toggle_watch = "w"
checkpoint = "C"
toggle_checkpoint = "v"
clear_checkpoint = "V"
refresh = "r"
copy = "y"
annotate = "i"
view_annotations = "I"
copy_annotations = "Y"
send_review_to_client = "O"      # Rex only
open_in_editor = "e"
open_in_browser = "o"            # PR mode
compare = "b"
toggle_hidden = "H"
help = "?"
```

Keys inside pop-ups (file picker, search input, annotation editor) are not configurable yet.

## Exporting review comments

Press `Y` to copy your review as Markdown. To save it to a file, press `I`, then `o`, enter the filename and press `Enter`. To clear the comments, press `I`, then `D`, then `Enter`.

Comments are sorted by file and line. Each line comment includes the relevant code.

````markdown
# Review comments on main...feature + uncommitted

## src/app.rs:120-121

```rs
let x = load();
let y = x.clone();
```

Rename x and y. Do not clone here.

## README.md (whole file)

Add the new flag to the usage section.
````

A comment on the old side of the diff says `(old version)` after the line numbers.

## Contributors

<a href="https://github.com/jnsahaj/lumen/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=jnsahaj/lumen" />
</a>

Made with [contrib.rocks](https://contrib.rocks).

### Interested in Contributing?

Contributions are welcome! Please feel free to submit a Pull Request.

# Star History

<p align="center">
  <a target="_blank" href="https://star-history.com/#jnsahaj/lumen&Date">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=jnsahaj/lumen&type=Date&theme=dark">
      <img alt="GitHub Star History for jnsahaj/lumen" src="https://api.star-history.com/svg?repos=jnsahaj/lumen&type=Date">
    </picture>
  </a>
</p>
