// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Streams card: the alternate data streams of an item, from Sysinternals Streams.
//! Read-only, in the background; without Streams the card is not drawn.
//!
//! `STREAMS_EXE` names the program, else `SYSINTERNALS_DIR\streams64.exe`, else it is looked up
//! on `PATH`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::text::decode;

/// No console window for the console program we start.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// What the card shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum StreamsState {
    #[default]
    Idle,
    Ready(Vec<Stream>),
    /// Streams is not installed, or it failed.
    Unavailable,
}

/// One alternate data stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stream {
    pub(crate) name: String,
    pub(crate) size: Option<u64>,
}

/// Reads the streams of `path`, off the UI thread.
pub(crate) fn read(path: &Path) -> StreamsState {
    let Some(exe) = streams_exe() else {
        return StreamsState::Unavailable;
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
        return StreamsState::Unavailable;
    };
    StreamsState::Ready(parse(&decode(&out.stdout)))
}

/// `STREAMS_EXE`, else Streams in `SYSINTERNALS_DIR`, else the first one on `PATH`.
fn streams_exe() -> Option<PathBuf> {
    const NAMES: [&str; 2] = ["streams64.exe", "streams.exe"];
    if let Some(path) = std::env::var_os("STREAMS_EXE") {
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

/// Streams' lines: a path line, then `\t:name:$DATA\tsize` for each stream.
fn parse(text: &str) -> Vec<Stream> {
    let mut streams: Vec<Stream> = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix(':') else {
            continue;
        };
        let Some((name, rest)) = rest.split_once(':') else {
            continue;
        };
        let size = rest
            .split_once('\t')
            .and_then(|(_, size)| size.trim().parse().ok());
        if streams.iter().all(|stream| stream.name != name) {
            streams.push(Stream {
                name: name.to_owned(),
                size,
            });
        }
    }
    streams
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_streams_and_their_sizes() {
        let text = "C:\\tmp\\a.txt:\r\n   :mytest:$DATA\t8\r\n   :Zone.Identifier:$DATA\t26\r\n";
        let streams = parse(text);
        assert_eq!(streams.len(), 2);
        assert_eq!(streams[0].name, "mytest");
        assert_eq!(streams[0].size, Some(8));
        assert_eq!(streams[1].name, "Zone.Identifier");
    }

    #[test]
    fn a_file_without_streams_has_none() {
        assert!(parse("").is_empty());
    }
}
