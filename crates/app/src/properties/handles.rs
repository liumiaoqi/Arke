//! The Open handles card: which processes hold an item open, from Sysinternals Handle.
//! Read-only, in the background; without Handle the card is not drawn.
//!
//! `HANDLE_EXE` names the program, else `SYSINTERNALS_DIR\handle64.exe`, else it is looked up on
//! `PATH`. Handle needs administrator rights to see other users' processes; what it cannot open
//! it skips.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// No console window for the console program we start.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// What the card shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum HandlesState {
    #[default]
    Idle,
    /// AccessChk/Handle is running.
    Loading,
    Ready(Vec<HandleEntry>),
    /// Handle is not installed, or it failed.
    Unavailable,
}

/// One process holding a handle to the item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HandleEntry {
    pub(crate) process: String,
    pub(crate) pid: u32,
    pub(crate) kind: String,
}

/// Reads the handles on `path`, off the UI thread.
pub(crate) fn read(path: &Path) -> HandlesState {
    let Some(exe) = handle_exe() else {
        return HandlesState::Unavailable;
    };
    let mut command = Command::new(&exe);
    command
        .args(["-accepteula", "-nobanner"])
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
        return HandlesState::Unavailable;
    };
    HandlesState::Ready(parse(&String::from_utf8_lossy(&out.stdout)))
}

/// `HANDLE_EXE`, else Handle in `SYSINTERNALS_DIR`, else the first one on `PATH`.
fn handle_exe() -> Option<PathBuf> {
    const NAMES: [&str; 2] = ["handle64.exe", "handle.exe"];
    if let Some(path) = std::env::var_os("HANDLE_EXE") {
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

/// Handle's lines: `pwsh.exe  pid: 37808  type: File  784: C:\...`. The path is left out: it is
/// the item asked about. One entry per process, kind and pid.
fn parse(text: &str) -> Vec<HandleEntry> {
    let mut entries: Vec<HandleEntry> = Vec::new();
    for line in text.lines() {
        let Some((process, rest)) = line.split_once(" pid: ") else {
            continue;
        };
        let Some((pid, rest)) = rest.split_once(" type: ") else {
            continue;
        };
        let Some((kind, _)) = rest.split_once(' ') else {
            continue;
        };
        let Ok(pid) = pid.trim().parse() else {
            continue;
        };
        let entry = HandleEntry {
            process: process.trim().to_owned(),
            pid,
            kind: kind.trim().to_owned(),
        };
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: &str = "\
pwsh.exe           pid: 37808  type: File           784: C:\\Users\\me\\a.txt
pwsh.exe           pid: 37808  type: File           788: C:\\Users\\me\\a.txt
notepad.exe        pid: 1234   type: File           2A4: C:\\Users\\me\\a.txt
";

    #[test]
    fn parses_one_entry_per_process_kind_and_pid() {
        let entries = parse(OUT);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].process, "pwsh.exe");
        assert_eq!(entries[0].pid, 37808);
        assert_eq!(entries[0].kind, "File");
        assert_eq!(entries[1].process, "notepad.exe");
    }

    #[test]
    fn ignores_what_is_not_a_handle_line() {
        assert!(parse("No matching handles found.\n").is_empty());
        assert!(parse("").is_empty());
    }

    /// End to end with the real tool: this process holds a file open, so Handle must report it.
    /// Skipped where Handle is not installed.
    #[test]
    fn finds_this_process_holding_a_file() {
        if handle_exe().is_none() {
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("held.txt");
        std::fs::write(&file, b"x").expect("write");
        let held = std::fs::File::open(&file).expect("open");
        let state = read(&file);
        drop(held);
        let HandlesState::Ready(entries) = state else {
            panic!("handle did not answer: {state:?}");
        };
        assert!(
            entries.iter().any(|entry| entry.pid == std::process::id()),
            "this process ({}) holds it: {entries:?}",
            std::process::id()
        );
    }
}
