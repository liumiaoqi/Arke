// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Fragmentation card: what Contig says about a file's fragments.
//! Read-only, in the background; without Contig the card is not drawn.
//!
//! `CONTIG_EXE` names the program, else `SYSINTERNALS_DIR\Contig64.exe`, else it is looked up
//! on `PATH`. Contig mixes single-byte text and UTF-16LE, so [`decode_mixed`] reads it.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::text::decode_mixed;

/// No console window for the console program we start.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Lines the card lists.
const SHOWN: usize = 4;
/// Longest line shown.
const CLIP: usize = 90;

/// What the card shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum ContigState {
    #[default]
    Idle,
    /// Contig is running.
    Loading,
    /// The lines that talk about fragments.
    Ready(Vec<String>),
    /// Contig is not installed, or it failed.
    Unavailable,
}

/// Reads the fragmentation of `path`, off the UI thread.
pub(crate) fn read(path: &Path) -> ContigState {
    let Some(exe) = contig_exe() else {
        return ContigState::Unavailable;
    };
    let mut command = Command::new(&exe);
    command
        // -a: analyze only. Without it Contig defragments the file, which a Properties view
        // must not do (and is slow on a USB disk).
        .args(["-accepteula", "-a", "-nobanner"])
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
        return ContigState::Unavailable;
    };
    let text = decode_mixed(&out.stdout);
    let lines: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|line| line.to_lowercase().contains("fragment"))
        .take(SHOWN)
        .map(|line| clip(&clean(line)))
        .collect();
    if lines.is_empty() {
        ContigState::Unavailable
    } else {
        ContigState::Ready(lines)
    }
}

/// Control characters out (carriage returns made Contig's rows draw over each other) and
/// whitespace runs collapsed.
fn clean(line: &str) -> String {
    let mut out = String::new();
    for c in line.chars() {
        if c.is_control() {
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.push(c);
        }
    }
    out.trim().to_owned()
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

/// `CONTIG_EXE`, else Contig in `SYSINTERNALS_DIR`, else the first one on `PATH`.
fn contig_exe() -> Option<PathBuf> {
    const NAMES: [&str; 2] = ["Contig64.exe", "Contig.exe"];
    if let Some(path) = std::env::var_os("CONTIG_EXE") {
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
