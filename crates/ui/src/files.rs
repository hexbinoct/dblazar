//! Reading and writing `.sql` files, keeping their encoding. SSMS saves scripts as
//! UTF-16 LE with a BOM by default, so that must round-trip, as must UTF-8 with/without BOM.

use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Encoding {
    #[default]
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
}

impl Encoding {
    pub fn label(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf8Bom => "UTF-8 BOM",
            Encoding::Utf16Le => "UTF-16 LE",
            Encoding::Utf16Be => "UTF-16 BE",
        }
    }
}

/// Files bigger than this are refused (the editor is not meant for multi-hundred-MB dumps).
pub const MAX_OPEN_BYTES: u64 = 50 * 1024 * 1024;

/// Decode file bytes, detecting the encoding from the BOM (UTF-8 without BOM otherwise;
/// invalid UTF-8 is replaced rather than refused).
pub fn decode(bytes: &[u8]) -> (String, Encoding) {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return (String::from_utf8_lossy(rest).into_owned(), Encoding::Utf8Bom);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        return (String::from_utf16_lossy(&units), Encoding::Utf16Le);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        return (String::from_utf16_lossy(&units), Encoding::Utf16Be);
    }
    (String::from_utf8_lossy(bytes).into_owned(), Encoding::Utf8)
}

pub fn encode(text: &str, enc: Encoding) -> Vec<u8> {
    match enc {
        Encoding::Utf8 => text.as_bytes().to_vec(),
        Encoding::Utf8Bom => [&[0xEF, 0xBB, 0xBF][..], text.as_bytes()].concat(),
        Encoding::Utf16Le => {
            let mut out = vec![0xFF, 0xFE];
            out.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
            out
        }
        Encoding::Utf16Be => {
            let mut out = vec![0xFE, 0xFF];
            out.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
            out
        }
    }
}

/// Editors work with `\n`; remember whether the file used CRLF so saving keeps it.
pub fn normalize_newlines(text: &str) -> (String, bool) {
    let crlf = text.contains("\r\n");
    (text.replace("\r\n", "\n"), crlf)
}

pub fn read_sql(path: &Path) -> Result<(String, Encoding, bool), String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.len() > MAX_OPEN_BYTES {
        return Err(format!(
            "{} is {} MB — too large to open in the editor",
            path.display(),
            meta.len() / 1_048_576
        ));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let (text, enc) = decode(&bytes);
    let (text, crlf) = normalize_newlines(&text);
    Ok((text, enc, crlf))
}

pub fn write_sql(path: &Path, text: &str, enc: Encoding, crlf: bool) -> Result<(), String> {
    let text = if crlf {
        text.replace('\n', "\r\n")
    } else {
        text.to_string()
    };
    let tmp = path.with_extension("dblazar-tmp");
    std::fs::write(&tmp, encode(&text, enc)).map_err(|e| format!("{}: {e}", path.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_encoding_round_trips() {
        let text = "select N'ünïcødé €', 1 -- ✓\n";
        for enc in [Encoding::Utf8, Encoding::Utf8Bom, Encoding::Utf16Le, Encoding::Utf16Be] {
            let (back, detected) = decode(&encode(text, enc));
            assert_eq!(back, text, "{enc:?}");
            assert_eq!(detected, enc);
        }
    }

    #[test]
    fn ssms_style_utf16_file_with_crlf() {
        let dir = std::env::temp_dir().join(format!("dblazar-files-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).ok();
        let p = dir.join("q.sql");
        std::fs::write(&p, encode("USE archive\r\nGO\r\nSELECT 1\r\n", Encoding::Utf16Le)).ok();
        let (text, enc, crlf) = read_sql(&p).unwrap_or_default_for_test();
        assert_eq!(text, "USE archive\nGO\nSELECT 1\n");
        assert_eq!(enc, Encoding::Utf16Le);
        assert!(crlf);
        write_sql(&p, &format!("{text}-- edited\n"), enc, crlf).ok();
        let raw = std::fs::read(&p).unwrap_or_default();
        assert!(raw.starts_with(&[0xFF, 0xFE]), "still UTF-16 LE");
        let (again, _) = decode(&raw);
        assert!(again.ends_with("-- edited\r\n"), "CRLF kept");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_utf8_is_replaced_not_refused() {
        let (t, e) = decode(&[b'a', 0xFF, b'b']);
        assert_eq!(e, Encoding::Utf8);
        assert!(t.starts_with('a') && t.ends_with('b'));
    }

    trait OrDefault {
        fn unwrap_or_default_for_test(self) -> (String, Encoding, bool);
    }
    impl OrDefault for Result<(String, Encoding, bool), String> {
        fn unwrap_or_default_for_test(self) -> (String, Encoding, bool) {
            match self {
                Ok(v) => v,
                Err(e) => (e, Encoding::Utf8, false),
            }
        }
    }
}
