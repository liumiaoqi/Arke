//! The Open handles card: which programs have an item open, from the Windows Restart Manager
//! (`arke-platform`'s `inuse`), the API installers use. Read-only, in the background.
//!
//! It replaces Sysinternals Handle here: a dump caught Handle hanging in `NtQueryObject` on a
//! File handle, and a per-process bisect found no single owner. The Restart Manager answers the
//! same question (which programs hold it) without walking every handle in the system.

use std::path::Path;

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
