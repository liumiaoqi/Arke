// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Decoding what the Sysinternals tools write on a pipe.

/// Sigcheck and Streams write UTF-16LE; anything else is taken as UTF-8. A console code page's
/// bytes are read lossily rather than dropped.
pub(super) fn decode(bytes: &[u8]) -> String {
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

/// Decodes a stream that mixes single-byte text and UTF-16LE, as Contig and PendMoves write
/// it: the prefix is ASCII, the rest UTF-16LE. The split is the first NUL-aligned text pair,
/// in either byte order (an odd prefix shifts it), and everything after it is read as UTF-16LE
/// so a CJK line doesn't end the run.
pub(super) fn decode_mixed(bytes: &[u8]) -> String {
    let mut split = None;
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i + 1] == 0 && is_text_byte(bytes[i]) {
            split = Some(i);
            break;
        }
        if bytes[i] == 0 && is_text_byte(bytes[i + 1]) {
            split = Some(i + 1);
            break;
        }
        i += 1;
    }
    let Some(split) = split else {
        return String::from_utf8_lossy(bytes).into_owned();
    };
    let mut out = String::new();
    for &byte in &bytes[..split] {
        out.push(byte as char);
    }
    let units: Vec<u16> = bytes[split..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    out.push_str(&String::from_utf16_lossy(&units));
    out
}

/// A byte that can start text: printable ASCII, a space, or a line break.
fn is_text_byte(byte: u8) -> bool {
    byte == b' ' || byte == b'\t' || byte == b'\r' || byte == b'\n' || byte.is_ascii_graphic()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_utf16le() {
        let text = "Verified:\tUnsigned\r\n";
        let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode(&bytes), text);
        assert_eq!(decode(b"Verified:\tUnsigned\n"), "Verified:\tUnsigned\n");
    }

    #[test]
    fn decodes_mixed_ansi_and_utf16() {
        // Contig and PendMoves write an ANSI banner and UTF-16 prose, here with an odd
        // prefix and a CJK line, which used to end the UTF-16 run.
        let mut bytes = b"Banner v1.0\n".to_vec();
        let body = "Summary: 1 file\r\n路径: C:\\下载\\文件.zip\r\nDone.\r\n";
        bytes.extend(body.encode_utf16().flat_map(u16::to_le_bytes));
        let text = decode_mixed(&bytes);
        assert!(text.contains("Banner v1.0"), "{text:?}");
        assert!(text.contains("Summary: 1 file"), "{text:?}");
        assert!(text.contains("路径: C:\\下载\\文件.zip"), "{text:?}");
        assert!(text.contains("Done."), "{text:?}");
    }
}
