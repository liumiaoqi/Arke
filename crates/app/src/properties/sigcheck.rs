//! The Signature card: what Sigcheck says about a file's Authenticode signature and version
//! resources. Read-only, in the background; without Sigcheck the card is not drawn.
//!
//! `SIGCHECK_EXE` names the program, else `SYSINTERNALS_DIR\sigcheck64.exe`, else it is looked up
//! on `PATH`. Sigcheck writes UTF-16LE, so its output is decoded before parsing.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// No console window for the console program we start.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// What the card shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum SignatureState {
    #[default]
    Idle,
    Ready(Signature),
    /// Sigcheck is not installed, or it failed.
    Unavailable,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Signature {
    /// Sigcheck's own words: `Signed`, `Unsigned`, or why it could not tell.
    pub(crate) verified: String,
    pub(crate) publisher: Option<String>,
    pub(crate) company: Option<String>,
    pub(crate) version: Option<String>,
}

/// Reads the signature of `path`, off the UI thread.
pub(crate) fn read(path: &Path) -> SignatureState {
    let Some(exe) = sigcheck_exe() else {
        return SignatureState::Unavailable;
    };
    let mut command = Command::new(&exe);
    command
        .args(["-accepteula", "-nobanner", "-q", "-a"])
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
        return SignatureState::Unavailable;
    };
    let signature = parse(&decode(&out.stdout));
    if signature.verified.is_empty() {
        SignatureState::Unavailable
    } else {
        SignatureState::Ready(signature)
    }
}

/// `SIGCHECK_EXE`, else Sigcheck in `SYSINTERNALS_DIR`, else the first one on `PATH`.
fn sigcheck_exe() -> Option<PathBuf> {
    const NAMES: [&str; 2] = ["sigcheck64.exe", "sigcheck.exe"];
    if let Some(path) = std::env::var_os("SIGCHECK_EXE") {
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

/// Sigcheck writes UTF-16LE; anything else is taken as UTF-8. A console code page's bytes are
/// read lossily rather than dropped.
fn decode(bytes: &[u8]) -> String {
    let pairs = bytes.as_chunks::<2>().0;
    let zero_high = pairs.iter().filter(|pair| pair[1] == 0).count();
    // ASCII text in UTF-16LE has a zero in every second byte; plain text almost never does.
    if !pairs.is_empty() && zero_high * 2 > pairs.len() {
        let units: Vec<u16> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// The fields of Sigcheck's output we show. The first line is the path, the rest are
/// `Field: value` pairs; `n/a` is no value.
fn parse(text: &str) -> Signature {
    let mut signature = Signature::default();
    for line in text.lines() {
        let Some((key, value)) = line.trim().split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "Verified" => value.clone_into(&mut signature.verified),
            "Publisher" if value != "n/a" => signature.publisher = Some(value.to_owned()),
            "Company" if value != "n/a" => signature.company = Some(value.to_owned()),
            "File version" if value != "n/a" => signature.version = Some(value.to_owned()),
            _ => {}
        }
    }
    signature
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sigcheck's output for a signed file, as text.
    const SIGNED: &str = "\
c:\\windows\\system32\\notepad.exe:

\tVerified:\tSigned

\tPublisher:\tMicrosoft Windows

\tCompany:\tMicrosoft Corporation

\tFile version:\t10.0.26100.9818 (WinBuild.160101.0800)
";

    #[test]
    fn parses_the_fields_it_shows() {
        let signature = parse(SIGNED);
        assert_eq!(signature.verified, "Signed");
        assert_eq!(signature.publisher.as_deref(), Some("Microsoft Windows"));
        assert_eq!(signature.company.as_deref(), Some("Microsoft Corporation"));
        assert_eq!(
            signature.version.as_deref(),
            Some("10.0.26100.9818 (WinBuild.160101.0800)")
        );
    }

    #[test]
    fn decodes_utf16le() {
        let text = "Verified:\tUnsigned\r\n";
        let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode(&bytes), text);
        assert_eq!(decode(b"Verified:\tUnsigned\n"), "Verified:\tUnsigned\n");
    }
}
