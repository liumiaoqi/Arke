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
}
