// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Open handles card: which programs have an item open, from the Windows Restart Manager
//! (`arke-platform`'s `inuse`), the API installers use. Read-only, in the background.
//!
//! It replaces Sysinternals Handle here: a dump caught Handle hanging in `NtQueryObject` on a
//! File handle, and a per-process bisect found no single owner. The Restart Manager answers the
//! same question (which programs hold it) without walking every handle in the system.

use std::path::{Path, PathBuf};

use crate::platform::Holder;

/// What the card shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum HandlesState {
    #[default]
    Idle,
    /// The Restart Manager is being asked.
    Loading,
    Ready(Vec<Holder>),
}

/// Reads the programs holding `path`, off the UI thread.
pub(crate) fn read(path: &Path) -> HandlesState {
    HandlesState::Ready(crate::platform::holders(path))
}

/// The command that runs the detailed query by hand (Handle shows the handle types the Restart
/// Manager doesn't). `None` when Handle is not installed.
pub(crate) fn fallback_command(path: &Path) -> Option<String> {
    let exe = handle_exe()?;
    Some(format!(
        "& \"{}\" -accepteula -nobanner -u -g \"{}\"",
        exe.display(),
        path.display()
    ))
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
