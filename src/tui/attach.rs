//! Attaching files: an external picker (yazi by default) that gets the terminal for a moment,
//! and, without a picker, Tab completion for typed paths.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use tuilibr::terminal::LendError;

use super::{App, Lent, actions};
use crate::{config::AttachPicker, model::ConvId, paths::expand_tilde};

/// Completion candidates listed in the status line before "+N more".
const LISTED: usize = 6;

/// The picker command for `config`, with `{out}` / `{dir}` still unfilled. When `find` locates
/// yazi, `auto` is yazi.
pub(super) fn picker_command(
    config: &AttachPicker,
    find: impl Fn(&str) -> Option<PathBuf>,
) -> Option<Vec<String>> {
    match config {
        AttachPicker::None => None,
        AttachPicker::Auto => find("yazi").map(|yazi| {
            vec![
                yazi.display().to_string(),
                "--chooser-file={out}".to_owned(),
                "{dir}".to_owned(),
            ]
        }),
        AttachPicker::Command(command) => {
            Some(command.split_whitespace().map(str::to_owned).collect())
        }
    }
}

/// `command` with the chooser file and the start directory filled in.
pub(super) fn fill(command: &[String], out: &Path, dir: &Path) -> Vec<String> {
    command
        .iter()
        .map(|arg| {
            arg.replace("{out}", &out.to_string_lossy())
                .replace("{dir}", &dir.to_string_lossy())
        })
        .collect()
}

/// The paths a picker wrote, one per line, in the order that the user picked them.
pub(super) fn chosen(contents: &str) -> Vec<PathBuf> {
    contents
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// After `a`: `pick` runs the filled picker command with the terminal. Then the TUI sends what
/// it chose, also after a failed take-back of the terminal. Afterwards the TUI draws the screen
/// again in full, because the picker drew over it.
pub(super) fn run_pending<B>(
    app: &mut App,
    terminal: &mut ratatui::Terminal<B>,
    pick: &mut impl FnMut(&mut ratatui::Terminal<B>, &[String]) -> Lent,
) -> Result<()>
where
    B: ratatui::backend::Backend,
    B::Error: Send + Sync + 'static,
{
    let (Some(conv), Some(command)) = (
        app.composer.pending_picker.take(),
        app.composer.picker.clone(),
    ) else {
        return Ok(());
    };
    let out = app
        .paths
        .cache_dir
        .join(format!("attach-{}.txt", std::process::id()));
    if let Err(e) = std::fs::create_dir_all(&app.paths.cache_dir) {
        tracing::debug!("attach: cache directory: {e}");
    }
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the file is usually absent, and its name has the process id, so only this TUI reads it"
    )]
    let _ = std::fs::remove_file(&out);
    let dir = app
        .composer
        .last_attach_dir
        .clone()
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    match pick(terminal, &fill(&command, &out, &dir)) {
        Ok(Ok(_)) => send_chosen(app, &conv, &out),
        Ok(Err(e)) => fall_back(app, &e),
        // Both failed: the user learns of each error.
        Err(LendError {
            error,
            value: Some(Err(e)),
        }) => {
            fall_back(app, &e);
            app.status
                .alert(format!("Taking back the terminal failed: {error}"));
        }
        // The picker ran, so its files go out. Only the terminal did not come back in full.
        Err(LendError {
            error,
            value: Some(Ok(_)),
        }) => {
            send_chosen(app, &conv, &out);
            app.status
                .alert(format!("Taking back the terminal failed: {error}"));
        }
        // The terminal did not let go, so the picker did not start.
        Err(LendError { error, value: None }) => fall_back(app, &error),
    }
    // The files go out before the clear, so a clear that fails keeps them.
    terminal.clear()?;
    // The clear deleted every picture, so the next frame sends them again.
    app.images.screen_cleared();
    Ok(())
}

/// Sends the files that the picker wrote to `out`, then deletes `out`.
fn send_chosen(app: &mut App, conv: &ConvId, out: &Path) {
    let files = std::fs::read_to_string(out).map_or_default(|s| chosen(&s));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the file names are read already, and the next pick deletes the file first"
    )]
    let _ = std::fs::remove_file(out);
    send_files(app, conv, files);
}

/// A failed picker gives the path field, so the user can type the path.
fn fall_back(app: &mut App, error: &dyn std::fmt::Display) {
    app.status.alert(format!(
        "File picker failed: {error:#}. Type the path instead."
    ));
    actions::start_typed_attach(app);
}

/// The program of the picker and its arguments. An empty command is an error.
pub(super) fn picker_program(args: &[String]) -> Result<(&String, &[String])> {
    args.split_first().context("empty attach_picker command")
}

/// Runs the picker command in the terminal and waits for it.
pub(super) fn run_command(args: &[String]) -> Result<()> {
    let (program, rest) = picker_program(args)?;
    let status = std::process::Command::new(program)
        .args(rest)
        .status()
        .with_context(|| format!("start {program}"))?;
    anyhow::ensure!(status.success(), "{program} exited with {status}");
    Ok(())
}

/// Every picked file as its own attachment, in order. The TUI names and skips missing files.
pub(super) fn send_files(app: &mut App, conv: &ConvId, files: Vec<PathBuf>) {
    if files.is_empty() {
        app.status.notice("Nothing attached");
        return;
    }
    let (found, missing): (Vec<PathBuf>, Vec<PathBuf>) =
        files.into_iter().partition(|f| f.is_file());
    if let Some(last) = found.last() {
        app.composer.last_attach_dir = last.parent().map(Path::to_path_buf);
    }
    let sending = found.len();
    if sending > 0 {
        // Every file of the batch answers the message that the composer replied to.
        let reply_to = app.composer.reply_to.take();
        actions::send_files(app, conv, found, reply_to.as_deref());
    }

    match (sending, missing.first()) {
        (_, Some(gone)) => app.status.alert(format!(
            "not a file, skipped: {}{}",
            gone.display(),
            if missing.len() > 1 {
                format!(" (+{} more)", missing.len() - 1)
            } else {
                String::new()
            }
        )),
        (1, None) => app.status.notice("Sending…"),
        (n, None) => app.status.notice(format!("Sending {n} files…")),
    }
}

/// Where Tab completion stands: the matches of the last Tab and which one is shown.
#[derive(Debug, Default)]
pub(crate) struct Completion {
    matches: Vec<String>,
    at: Option<usize>,
    /// The composer text that this completion produced. Any other edit starts a new completion.
    shown: String,
}

/// The directory part as typed (through the last `/`) and the name prefix after it.
pub(super) fn split(input: &str) -> (&str, &str) {
    // `/` is ASCII, so the byte after it is always a character boundary.
    input
        .rfind('/')
        .map_or(("", input), |i| input.split_at(i + 1))
}

/// The completed inputs for `input` from the `(name, is_dir)` entries of its directory. If the
/// prefix does not start with a dot, hidden entries stay out. Directories get a trailing `/`.
pub(super) fn completions(input: &str, entries: &[(String, bool)]) -> Vec<String> {
    let (dir, prefix) = split(input);
    let mut out: Vec<String> = entries
        .iter()
        .filter(|(name, _)| {
            name.starts_with(prefix) && (prefix.starts_with('.') || !name.starts_with('.'))
        })
        .map(|(name, is_dir)| format!("{dir}{name}{}", if *is_dir { "/" } else { "" }))
        .collect();
    out.sort();
    out
}

/// The longest prefix that every match shares, on character boundaries.
pub(super) fn common_prefix<S: AsRef<str>>(matches: &[S]) -> String {
    let Some((first, rest)) = matches.split_first() else {
        return String::new();
    };
    let mut prefix: Vec<char> = first.as_ref().chars().collect();
    for other in rest {
        let shared = prefix
            .iter()
            .zip(other.as_ref().chars())
            .take_while(|(a, b)| **a == *b)
            .count();
        prefix.truncate(shared);
    }
    prefix.into_iter().collect()
}

/// The directory listing of `input` (`~` expanded, relative to the working directory). An
/// unreadable directory lists nothing.
fn entries(input: &str) -> Vec<(String, bool)> {
    let (dir, _) = split(input);
    let dir = if dir.is_empty() {
        PathBuf::from(".")
    } else {
        let Ok(dir) = expand_tilde(dir) else {
            return Vec::new();
        };
        dir
    };
    std::fs::read_dir(dir).map_or_default(|read| {
        read.flatten()
            .map(|e| {
                let is_dir = e.path().is_dir();
                (e.file_name().to_string_lossy().into_owned(), is_dir)
            })
            .collect()
    })
}

/// Tab (`back` = shift+Tab) in the typed-path field: complete to the longest shared prefix,
/// then cycle through the matches. The candidates show in the status line.
pub(super) fn complete(app: &mut App, back: bool) {
    if let Some(c) = &mut app.composer.completion
        && c.shown == app.composer.field.text()
        && c.matches.len() > 1
    {
        let n = c.matches.len();
        let next = match (c.at, back) {
            (None, false) => 0,
            (None, true) => n - 1,
            (Some(i), false) => (i + 1) % n,
            (Some(i), true) => (i + n - 1) % n,
        };
        c.at = Some(next);
        c.shown = c.matches[next].clone();
        let text = c.shown.clone();
        set_input(app, &text);
        return;
    }
    if app.composer.field.text() == "~" {
        set_input(app, "~/");
        return;
    }
    let matches = completions(
        app.composer.field.text(),
        &entries(app.composer.field.text()),
    );
    match matches.len() {
        0 => {
            app.composer.completion = None;
            app.status.notice("No matching file");
        }
        1 => {
            app.composer.completion = None;
            set_input(app, &matches[0]);
        }
        _ => {
            let common = common_prefix(&matches);
            if common.len() > app.composer.field.text().len() {
                set_input(app, &common);
            }
            app.status.notice(listing(&matches));
            app.composer.completion = Some(Completion {
                matches,
                at: None,
                shown: app.composer.field.text().to_owned(),
            });
        }
    }
}

/// "a.png  b.png  docs/  +3 more": the names of the first matches.
fn listing(matches: &[String]) -> String {
    let names: Vec<&str> = matches
        .iter()
        .take(LISTED)
        .map(|m| {
            let trimmed = m.trim_end_matches('/');
            let start = trimmed.rfind('/').map_or(0, |i| i + 1);
            m.split_at(start).1
        })
        .collect();
    let more = matches.len().saturating_sub(LISTED);
    let names = names.join("  ");
    if more > 0 {
        format!("{names}  +{more} more")
    } else {
        names
    }
}

/// Replace the composer text and put the cursor at the end.
fn set_input(app: &mut App, text: &str) {
    app.composer.field.set_text(text.to_owned());
}
