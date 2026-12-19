//! The Pending moves card: delayed move or delete operations Windows will do at reboot, from
//! Sysinternals PendMoves. Read-only, in the background; without PendMoves the card is not
//! drawn.
//!
//! `PENDMOVES_EXE` names the program, else `SYSINTERNALS_DIR\pendmoves64.exe`, else it is looked
//! up on `PATH`. PendMoves lists them for the whole system, not per item, and mixes single-byte
//! text and UTF-16LE, so [`decode_mixed`] reads it.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use super::text::decode_mixed;

/// No console window for the console program we start.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Lines the card lists.
const SHOWN: usize = 5;
/// Longest line shown.
const CLIP: usize = 90;

/// What the card shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum PendingState {
    #[default]
    Idle,
    /// PendMoves is running.
    Loading,
    /// The operations, one per line (empty: none).
    Ready(Vec<String>),
    /// PendMoves is not installed, or it failed.
    Unavailable,
}

/// Reads the system's pending operations, off the UI thread.
pub(crate) fn read() -> PendingState {
    let Some(exe) = pendmoves_exe() else {
        return PendingState::Unavailable;
    };
    let mut command = Command::new(&exe);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let Ok(out) = command.output() else {
        return PendingState::Unavailable;
    };
    let text = decode_mixed(&out.stdout);
    let lines: Vec<String> = text
        .lines()
        .map(str::trim)
        // A real operation names a path; the tool's own error lines (it needs administrator
        // rights to read some) have none, and would read as pending work that isn't.
        .filter(|line| line.contains(":\\"))
        .take(SHOWN)
        .map(clip)
        .collect();
    PendingState::Ready(lines)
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

/// `PENDMOVES_EXE`, else PendMoves in `SYSINTERNALS_DIR`, else the first one on `PATH`.
fn pendmoves_exe() -> Option<PathBuf> {
    const NAMES: [&str; 2] = ["pendmoves64.exe", "pendmoves.exe"];
    if let Some(path) = std::env::var_os("PENDMOVES_EXE") {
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
