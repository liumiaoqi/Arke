// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Hard links card: every other name of a file's data, from Sysinternals FindLinks.
//! Read-only, in the background; without FindLinks the card is not drawn.
//!
//! `FINDLINKS_EXE` names the program, else `SYSINTERNALS_DIR\FindLinks64.exe`, else it is looked
//! up on `PATH`. FindLinks prints plain text.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// No console window for the console program we start.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// What the card shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum LinksState {
    #[default]
    Idle,
    /// FindLinks is running.
    Loading,
    Ready(LinksInfo),
    /// FindLinks is not installed, or it failed.
    Unavailable,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LinksInfo {
    /// Other hard links to the same data (FindLinks' own count).
    pub(crate) links: usize,
    pub(crate) paths: Vec<String>,
}

/// Reads the hard links of `path`, off the UI thread.
pub(crate) fn read(path: &Path) -> LinksState {
    let Some(exe) = findlinks_exe() else {
        return LinksState::Unavailable;
    };
    let mut command = Command::new(&exe);
    command
        .arg("-accepteula")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let Ok(out) = command.output() else {
        return LinksState::Unavailable;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    // The banner alone has no count: only an answer has one.
    if !text.contains("Links:") {
        return LinksState::Unavailable;
    }
    LinksState::Ready(parse(&text))
}

/// The count and the paths after `Linking file:`.
fn parse(text: &str) -> LinksInfo {
    let mut info = LinksInfo::default();
    let mut after = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(count) = line.strip_prefix("Links:") {
            info.links = count.trim().parse().unwrap_or(0);
        } else if line == "Linking file:" {
            after = true;
        } else if after && !line.is_empty() {
            info.paths.push(line.to_owned());
        }
    }
    info
}

/// `FINDLINKS_EXE`, else FindLinks in `SYSINTERNALS_DIR`, else the first one on `PATH`.
fn findlinks_exe() -> Option<PathBuf> {
    const NAMES: [&str; 2] = ["FindLinks64.exe", "FindLinks.exe"];
    if let Some(path) = std::env::var_os("FINDLINKS_EXE") {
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

    const TEXT: &str = "\
Findlinks v1.1 - Locate file hard links

c:\\hub\\agents.md
\tIndex:\t0x001B57E2
\tLinks:\t2

Linking file:
c:\\one\\copy.txt
c:\\two\\copy.txt
";

    #[test]
    fn parses_the_count_and_the_linked_paths() {
        let info = parse(TEXT);
        assert_eq!(info.links, 2);
        assert_eq!(info.paths, vec![r"c:\one\copy.txt", r"c:\two\copy.txt"]);
    }

    #[test]
    fn a_banner_has_no_count() {
        assert!(!TEXT.is_empty());
        assert_eq!(parse("Findlinks v1.1\nCopyright").links, 0);
    }
}
