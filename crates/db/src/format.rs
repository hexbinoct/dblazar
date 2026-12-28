//! Turning driver values into grid text (SSMS-like formats).

use std::fmt::Write as _;

/// `0x0A1B…` preview of binary data: first 64 bytes, then the total size.
pub fn hex_preview(bytes: &[u8]) -> String {
    const MAX: usize = 64;
    let mut s = String::with_capacity(2 + bytes.len().min(MAX) * 2 + 24);
    s.push_str("0x");
    for b in bytes.iter().take(MAX) {
        let _ = write!(s, "{b:02X}");
    }
    if bytes.len() > MAX {
        let _ = write!(s, "… ({} bytes)", bytes.len());
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_preview_short_and_long() {
        assert_eq!(hex_preview(&[0x0a, 0xff]), "0x0AFF");
        assert_eq!(hex_preview(&[]), "0x");
        let long = vec![0u8; 100];
        let p = hex_preview(&long);
        assert!(p.ends_with("… (100 bytes)"));
        assert_eq!(p.len(), 2 + 128 + "… (100 bytes)".len());
    }
}
