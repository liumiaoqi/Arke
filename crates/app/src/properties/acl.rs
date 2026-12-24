// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Permissions card: what AccessChk reports about an item's ACL, and the current user's
//! effective access. Read-only, in the background. Without AccessChk (or when it fails) the card
//! is simply not drawn.
//!
//! `ACCESSCHK_EXE` names the program; otherwise `accesschk64.exe` / `accesschk.exe` is looked up
//! on `PATH`. Sysinternals' tools are English-only, which is why its output can be parsed.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// No console window for the console program we start.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// What the card shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum AclState {
    /// Not asked (several items), or nothing to show.
    #[default]
    Idle,
    Ready(AclInfo),
    /// AccessChk is not installed, or it failed.
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AclInfo {
    pub(crate) owner: Option<String>,
    /// The current user's effective access, as AccessChk prints it (`RW`).
    pub(crate) mine: Option<String>,
    pub(crate) entries: Vec<Ace>,
}

/// One access control entry, summarized.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ace {
    pub(crate) deny: bool,
    pub(crate) trustee: String,
    pub(crate) inherited: bool,
    /// `R` read, `W` write, `X` execute, `D` delete, `F` full control.
    pub(crate) rights: String,
}

/// Reads the ACL of `path` and the current user's effective access, off the UI thread.
pub(crate) fn read(path: &Path) -> AclState {
    let Some(exe) = accesschk_exe() else {
        return AclState::Unavailable;
    };
    // `-d` lists only the directory itself; with a file it matches nothing.
    let scope: &[&str] = if path.is_dir() {
        &["-accepteula", "-q", "-nobanner", "-d", "-l"]
    } else {
        &["-accepteula", "-q", "-nobanner", "-l"]
    };
    let Some(acl) = run(&exe, scope, None, path) else {
        return AclState::Unavailable;
    };
    let mut info = parse_acl(&acl);
    if let Some(user) = std::env::var("USERNAME")
        .ok()
        .filter(|user| !user.is_empty())
    {
        let scope: &[&str] = if path.is_dir() {
            &["-accepteula", "-q", "-nobanner", "-d"]
        } else {
            &["-accepteula", "-q", "-nobanner"]
        };
        info.mine = run(&exe, scope, Some(&user), path).and_then(|text| parse_access(&text));
    }
    AclState::Ready(info)
}

/// `ACCESSCHK_EXE`, else the first AccessChk on `PATH`.
fn accesschk_exe() -> Option<PathBuf> {
    const NAMES: [&str; 2] = ["accesschk64.exe", "accesschk.exe"];
    if let Some(path) = std::env::var_os("ACCESSCHK_EXE") {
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

/// Runs AccessChk and returns its stdout. `user` asks for that account's effective access
/// instead of the security descriptor.
fn run(exe: &Path, before: &[&str], user: Option<&str>, path: &Path) -> Option<String> {
    let mut command = Command::new(exe);
    command
        .args(before)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(user) = user {
        command.arg(user);
    }
    command.arg(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let out = command.output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The owner and the ACEs of `accesschk -l` output. Other blocks (descriptor flags, the
/// mandatory label, object GUIDs) are skipped.
fn parse_acl(text: &str) -> AclInfo {
    let mut owner = None;
    let mut entries: Vec<Ace> = Vec::new();
    let mut current: Option<Ace> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("OWNER:") {
            owner = Some(rest.trim().to_owned());
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('[')
            && let Some((inside, after)) = rest.split_once(']')
        {
            // `[0] ACCESS_ALLOWED_ACE_TYPE: trustee` starts an entry; `[INHERITED_ACE]` and the
            // other flag lines only describe it.
            if inside.chars().all(|c| c.is_ascii_digit()) {
                if let Some(ace) = current.take() {
                    entries.push(ace);
                }
                let header = after.trim();
                let (kind, trustee) = header.split_once(':').unwrap_or((header, ""));
                let kind = kind.trim();
                if !kind.contains("MANDATORY_LABEL") {
                    current = Some(Ace {
                        deny: kind.contains("DENIED"),
                        trustee: trustee.trim().to_owned(),
                        inherited: false,
                        rights: String::new(),
                    });
                }
            } else if inside == "INHERITED_ACE"
                && let Some(ace) = current.as_mut()
            {
                ace.inherited = true;
            }
            continue;
        }
        if let Some(ace) = current.as_mut()
            && let Some(letter) = right_letter(trimmed)
            && !ace.rights.contains(letter)
        {
            ace.rights.push(letter);
        }
    }
    if let Some(ace) = current.take() {
        entries.push(ace);
    }
    AclInfo {
        owner,
        mine: None,
        entries,
    }
}

/// One letter for an AccessChk right name.
fn right_letter(right: &str) -> Option<char> {
    if right.contains("ALL_ACCESS") || right == "GENERIC_ALL" {
        Some('F')
    } else if right.contains("READ") || right.contains("LIST_DIRECTORY") {
        Some('R')
    } else if right.contains("WRITE") || right.contains("ADD_FILE") || right.contains("APPEND") {
        Some('W')
    } else if right.contains("EXECUTE") || right.contains("TRAVERSE") {
        Some('X')
    } else if right.contains("DELETE") {
        Some('D')
    } else {
        None
    }
}

/// The access flags of `accesschk <user>` output: its first token on the line that has them.
fn parse_access(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let flags = line.split_whitespace().next()?;
        (!flags.is_empty() && flags.chars().all(|c| "RWXD".contains(c))).then(|| flags.to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACL: &str = "\
C:\\hub
  DESCRIPTOR FLAGS:
      [SE_DACL_PRESENT]
  OWNER: LAPTOP-LMQ\\lmq
  LABEL: Low Mandatory Level
  [0] ACCESS_DENIED_ACE_TYPE: Everyone
          [CONTAINER_INHERIT_ACE]
\tFILE_DELETE_CHILD
  [1] ACCESS_ALLOWED_ACE_TYPE: BUILTIN\\Administrators
          [INHERITED_ACE]
\tFILE_ALL_ACCESS
  [2] ACCESS_ALLOWED_ACE_TYPE: BUILTIN\\Users
          [INHERITED_ACE]
\tFILE_LIST_DIRECTORY
\tFILE_READ_ATTRIBUTES
";

    #[test]
    fn parses_owner_and_entries() {
        let info = parse_acl(ACL);
        assert_eq!(info.owner.as_deref(), Some(r"LAPTOP-LMQ\lmq"));
        assert_eq!(info.entries.len(), 3);
        assert!(info.entries[0].deny);
        assert_eq!(info.entries[0].rights, "D");
        assert_eq!(info.entries[1].rights, "F");
        assert!(info.entries[1].inherited);
        assert_eq!(info.entries[2].rights, "R");
    }

    #[test]
    fn reads_effective_access() {
        assert_eq!(parse_access("RW C:\\hub\n").as_deref(), Some("RW"));
        assert_eq!(parse_access(" R C:\\hub\n").as_deref(), Some("R"));
        assert_eq!(parse_access("Accesschk v6.15 - Reports\n"), None);
    }
}
