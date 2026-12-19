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

/// Whether a UTF-16LE run can start at `i`: a printable byte followed by its NUL.
fn utf16_start(bytes: &[u8], i: usize) -> bool {
    i + 1 < bytes.len()
        && bytes[i + 1] == 0
        && (bytes[i] == b' '
            || bytes[i] == b'\t'
            || bytes[i] == b'\r'
            || bytes[i] == b'\n'
            || bytes[i].is_ascii_graphic())
}

/// Decodes a stream that mixes single-byte text and UTF-16LE, as Contig and PendMoves write
/// it: a UTF-16 run starts at a printable byte followed by a NUL and lasts to the end of its
/// line, or on while the next line starts the same way. Everything else is taken as ASCII.
pub(super) fn decode_mixed(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        if utf16_start(bytes, i) {
            let mut units = Vec::new();
            loop {
                if i + 1 >= bytes.len() {
                    break;
                }
                let unit = u16::from_le_bytes([bytes[i], bytes[i + 1]]);
                units.push(unit);
                i += 2;
                if unit == u16::from(b'\n') && !utf16_start(bytes, i) {
                    break;
                }
            }
            out.push_str(&String::from_utf16_lossy(&units));
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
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
        // Contig and PendMoves write an ANSI banner and UTF-16 prose.
        let mut bytes = b"Banner v1.0\r\n".to_vec();
        let body = "Summary: 1 file\r\nDone.\r\n";
        bytes.extend(body.encode_utf16().flat_map(u16::to_le_bytes));
        let text = decode_mixed(&bytes);
        assert!(text.contains("Banner v1.0"), "{text:?}");
        assert!(text.contains("Summary: 1 file"), "{text:?}");
        assert!(text.contains("Done."), "{text:?}");
    }
}
