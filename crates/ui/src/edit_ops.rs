//! Pure text edits the SQL editor performs itself (so they are unit-tested): indenting,
//! Enter that keeps the indentation, line comment toggling, and byte ↔ char offsets
//! (egui's cursors count chars; the SQL core works in bytes).

pub const INDENT: &str = "    ";

/// Char index → byte offset (clamped to the end).
pub fn byte_of(text: &str, char_idx: usize) -> usize {
    text.char_indices().nth(char_idx).map_or(text.len(), |(b, _)| b)
}

/// Byte offset → char index (a byte inside a char counts as that char).
pub fn char_of(text: &str, byte: usize) -> usize {
    text.char_indices().take_while(|(b, _)| *b < byte).count()
}

/// Byte offset of the start of the line containing `byte`.
fn line_start(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].rfind('\n').map_or(0, |n| n + 1)
}

/// Result of an edit: the new text and selection (char indices, anchor → caret).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub text: String,
    pub anchor: usize,
    pub caret: usize,
}

/// Replace the selection (chars `a..b`, any order) with `s`; caret after it.
pub fn insert(text: &str, sel: (usize, usize), s: &str) -> Edit {
    let (a, b) = (sel.0.min(sel.1), sel.0.max(sel.1));
    let (ba, bb) = (byte_of(text, a), byte_of(text, b));
    let mut out = String::with_capacity(text.len() + s.len());
    out.push_str(&text[..ba]);
    out.push_str(s);
    out.push_str(&text[bb..]);
    let caret = a + s.chars().count();
    Edit {
        text: out,
        anchor: caret,
        caret,
    }
}

/// Enter: a newline plus the current line's leading whitespace (one more level after a
/// line ending in `(` or `BEGIN`).
pub fn newline(text: &str, sel: (usize, usize)) -> Edit {
    let a = sel.0.min(sel.1);
    let ba = byte_of(text, a);
    let ls = line_start(text, ba);
    let line = &text[ls..ba];
    let mut indent: String = line.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
    let trimmed = line.trim_end();
    if trimmed.ends_with('(') || trimmed.to_ascii_uppercase().ends_with("BEGIN") {
        indent.push_str(INDENT);
    }
    insert(text, sel, &format!("\n{indent}"))
}

/// Byte ranges of the lines touched by the selection (a selection ending at column 0 of a
/// line does not touch that line).
fn touched_lines(text: &str, sel: (usize, usize)) -> Vec<(usize, usize)> {
    let (a, b) = (sel.0.min(sel.1), sel.0.max(sel.1));
    let (ba, mut bb) = (byte_of(text, a), byte_of(text, b));
    if bb > ba && line_start(text, bb) == bb {
        bb -= 1;
    }
    let mut lines = Vec::new();
    let mut start = line_start(text, ba);
    loop {
        let end = text[start..].find('\n').map_or(text.len(), |n| start + n);
        lines.push((start, end));
        if end >= bb || end >= text.len() {
            break;
        }
        start = end + 1;
    }
    lines
}

/// Tab / Shift+Tab. Without a multi-line selection Tab inserts spaces at the caret;
/// with one, every touched line is indented/dedented and the lines stay selected.
pub fn indent(text: &str, sel: (usize, usize), dedent: bool) -> Edit {
    let lines = touched_lines(text, sel);
    if !dedent && lines.len() <= 1 && sel.0 == sel.1 {
        return insert(text, sel, INDENT);
    }
    let mut out = String::with_capacity(text.len() + lines.len() * 4);
    let mut last = 0;
    for &(s, e) in &lines {
        out.push_str(&text[last..s]);
        let line = &text[s..e];
        if dedent {
            let n = line.chars().take(INDENT.len()).take_while(|c| *c == ' ').count();
            let n = if n == 0 && line.starts_with('\t') { 1 } else { n };
            out.push_str(&line[n..]);
        } else {
            out.push_str(INDENT);
            out.push_str(line);
        }
        last = e;
    }
    out.push_str(&text[last..]);
    whole_lines(out, &lines, text)
}

/// Select the edited lines in `new` (they start where the originals started).
fn whole_lines(new: String, lines: &[(usize, usize)], old: &str) -> Edit {
    let first = lines.first().map_or(0, |l| l.0);
    let anchor = char_of(old, first);
    let removed_or_added: isize = new.len() as isize - old.len() as isize;
    let last_end = lines.last().map_or(0, |l| l.1);
    let end_byte = (last_end as isize + removed_or_added).max(first as isize) as usize;
    let caret = char_of(&new, end_byte.min(new.len()));
    Edit {
        text: new,
        anchor,
        caret,
    }
}

/// Ctrl+/: comment the touched lines with `-- `, or uncomment them if all are commented.
pub fn toggle_comment(text: &str, sel: (usize, usize)) -> Edit {
    let lines = touched_lines(text, sel);
    let code_lines: Vec<&(usize, usize)> = lines.iter().filter(|(s, e)| !text[*s..*e].trim().is_empty()).collect();
    let all_commented = !code_lines.is_empty()
        && code_lines
            .iter()
            .all(|(s, e)| text[*s..*e].trim_start().starts_with("--"));
    let mut out = String::with_capacity(text.len() + lines.len() * 3);
    let mut last = 0;
    for &(s, e) in &lines {
        out.push_str(&text[last..s]);
        let line = &text[s..e];
        let ws = line.len() - line.trim_start().len();
        if all_commented {
            let rest = &line[ws..];
            let rest = rest
                .strip_prefix("-- ")
                .or_else(|| rest.strip_prefix("--"))
                .unwrap_or(rest);
            out.push_str(&line[..ws]);
            out.push_str(rest);
        } else if line.trim().is_empty() {
            out.push_str(line);
        } else {
            out.push_str(&line[..ws]);
            out.push_str("-- ");
            out.push_str(&line[ws..]);
        }
        last = e;
    }
    out.push_str(&text[last..]);
    whole_lines(out, &lines, text)
}

/// Upper- or lower-case the selection (chars `a..b`, any order), keeping it selected in
/// the same direction. Case mapping can change the length (`ß` → `SS`); the selection
/// covers the new text.
pub fn change_case(text: &str, sel: (usize, usize), upper: bool) -> Edit {
    let (a, b) = (sel.0.min(sel.1), sel.0.max(sel.1));
    let (ba, bb) = (byte_of(text, a), byte_of(text, b));
    let part = &text[ba..bb];
    let mapped = if upper {
        part.to_uppercase()
    } else {
        part.to_lowercase()
    };
    let end = a + mapped.chars().count();
    let mut out = String::with_capacity(text.len() + mapped.len() - part.len().min(mapped.len()));
    out.push_str(&text[..ba]);
    out.push_str(&mapped);
    out.push_str(&text[bb..]);
    let (anchor, caret) = if sel.0 <= sel.1 { (a, end) } else { (end, a) };
    Edit {
        text: out,
        anchor,
        caret,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_char_conversions_with_unicode() {
        let t = "aé€b";
        assert_eq!(byte_of(t, 0), 0);
        assert_eq!(byte_of(t, 2), 3);
        assert_eq!(byte_of(t, 3), 6);
        assert_eq!(byte_of(t, 99), t.len());
        assert_eq!(char_of(t, 6), 3);
        assert_eq!(char_of(t, t.len()), 4);
    }

    #[test]
    fn insert_replaces_selection() {
        let e = insert("select x from t", (7, 8), "id");
        assert_eq!(e.text, "select id from t");
        assert_eq!(e.caret, 9);
    }

    #[test]
    fn newline_keeps_and_extends_indentation() {
        let e = newline("    select a,", (13, 13));
        assert_eq!(e.text, "    select a,\n    ");
        assert_eq!(e.caret, 18);
        let e = newline("where x in (", (12, 12));
        assert_eq!(e.text, "where x in (\n    ");
    }

    #[test]
    fn tab_inserts_or_indents_lines() {
        assert_eq!(indent("ab", (1, 1), false).text, "a    b");
        let e = indent("a\nb\nc", (0, 3), false);
        assert_eq!(e.text, "    a\n    b\nc");
        let e = indent("    a\n  b", (0, 9), true);
        assert_eq!(e.text, "a\nb");
    }

    #[test]
    fn comment_toggle_round_trips_and_skips_blank_lines() {
        let src = "select 1\n\n  from t";
        let on = toggle_comment(src, (0, src.chars().count()));
        assert_eq!(on.text, "-- select 1\n\n  -- from t");
        let off = toggle_comment(&on.text, (0, on.text.chars().count()));
        assert_eq!(off.text, src);
        // a single caret comments its own line
        assert_eq!(toggle_comment("a\nb", (2, 2)).text, "a\n-- b");
    }

    #[test]
    fn change_case_maps_only_the_selection_and_keeps_it_selected() {
        let e = change_case("select a from t", (7, 13), true);
        assert_eq!(e.text, "select A FROM t");
        assert_eq!((e.anchor, e.caret), (7, 13));
        // backwards selection stays backwards
        let e = change_case("SELECT X", (8, 7), false);
        assert_eq!(e.text, "SELECT x");
        assert_eq!((e.anchor, e.caret), (8, 7));
        // length-changing mapping: the selection covers the new text
        let e = change_case("é straße", (2, 8), true);
        assert_eq!(e.text, "é STRASSE");
        assert_eq!((e.anchor, e.caret), (2, 9));
    }

    #[test]
    fn selection_ending_at_line_start_excludes_that_line() {
        let e = indent("a\nb\nc", (0, 2), false);
        assert_eq!(e.text, "    a\nb\nc");
    }
}
