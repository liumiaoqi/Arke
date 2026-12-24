// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Strings card: printable runs in a file, from Sysinternals Strings.
//! Read-only, in the background; without Strings the card is not drawn.
//!
//! `STRINGS_EXE` names the program, else `SYSINTERNALS_DIR\strings64.exe`, else it is looked
//! up on `PATH`. Only the first few runs are shown; a binary can print millions.

use std::io::BufRead as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// No console window for the console program we start.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Shortest run kept (Strings' -n), so addresses and code noise stay out.
const MIN: usize = 12;
/// Runs read at most: past this the child is killed.
const MAX: usize = 2000;
/// Runs the card lists.
const SHOWN: usize = 8;
/// Longest run shown; the rest is marked with an ellipsis.
const CLIP: usize = 72;

/// What the card shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum StringsState {
    #[default]
    Idle,
    /// Strings is running.
    Loading,
    Ready(StringsInfo),
    /// Strings is not installed, or it failed.
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StringsInfo {
    pub(crate) lines: Vec<String>,
    /// Runs found (up to [`MAX`]).
    pub(crate) total: usize,
    /// It was stopped at [`MAX`]: there may be more.
    pub(crate) truncated: bool,
}

/// Reads the strings of `path`, off the UI thread.
pub(crate) fn read(path: &Path) -> StringsState {
    let Some(exe) = strings_exe() else {
        return StringsState::Unavailable;
    };
    let mut command = Command::new(&exe);
    command
        .arg("-n")
        .arg(MIN.to_string())
        .arg("-nobanner")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let Ok(mut child) = command.spawn() else {
        return StringsState::Unavailable;
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        return StringsState::Unavailable;
    };
    let mut lines = Vec::new();
    let mut total = 0;
    let mut truncated = false;
    for line in std::io::BufReader::new(stdout).lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        total += 1;
        if lines.len() < SHOWN {
            lines.push(clip(line));
        }
        if total >= MAX {
            truncated = true;
            break;
        }
    }
    // The reader has what it needs: a still-running child stops here.
    let _ = child.kill();
    let _ = child.wait();
    StringsState::Ready(StringsInfo {
        lines,
        total,
        truncated,
    })
}

/// At most [`CLIP`] characters, the rest marked.
fn clip(line: &str) -> String {
    if line.chars().count() <= CLIP {
        return line.to_owned();
    }
    let mut out: String = line.chars().take(CLIP).collect();
    out.push('…');
    out
}

/// `STRINGS_EXE`, else Strings in `SYSINTERNALS_DIR`, else the first one on `PATH`.
fn strings_exe() -> Option<PathBuf> {
    const NAMES: [&str; 2] = ["strings64.exe", "strings.exe"];
    if let Some(path) = std::env::var_os("STRINGS_EXE") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(dir) = std::env::var_os("SYSINTERNALS_DIR") {
        let dir = PathBuf::from(dir);
        if let Some(found) = NAMES
            .iter()
            .map(|name| dir.join(name))
            .find(|candidate| candidate.is_file())
        {
            return Some(found);
        }
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .flat_map(|dir| NAMES.map(|name| dir.join(name)))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_only_what_is_too_long() {
        assert_eq!(clip("short"), "short");
        let long = "x".repeat(CLIP + 5);
        let clipped = clip(&long);
        assert_eq!(clipped.chars().count(), CLIP + 1);
        assert!(clipped.ends_with('…'));
    }
}
