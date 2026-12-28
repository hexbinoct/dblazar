//! Splitting scripts into statements and batches, and picking what Ctrl+Enter runs.

use std::ops::Range;

use crate::dialect::Dialect;
use crate::lexer::{Token, TokenKind, tokenize};

/// Is token `k` a statement break: `;`, or (SQL Server) `GO` alone on its line?
pub fn is_break(src: &str, toks: &[Token], k: usize, dialect: Dialect) -> bool {
    let Some(t) = toks.get(k) else { return false };
    if t.is_punct(';') {
        return true;
    }
    dialect.has_go_batches() && t.kind == TokenKind::Word && t.upper(src) == "GO" && go_line(src, t).is_some()
}

/// Token indices of every statement break. Like [`is_break`], but knows the two PostgreSQL
/// statements that contain bare semicolons: SQL-standard routine bodies
/// (`CREATE FUNCTION … BEGIN ATOMIC …; END`) and `CREATE RULE … DO (…; …)`.
pub fn breaks(src: &str, toks: &[Token], dialect: Dialect) -> Vec<usize> {
    if dialect != Dialect::Postgres {
        return (0..toks.len()).filter(|&k| is_break(src, toks, k, dialect)).collect();
    }
    let mut out = Vec::new();
    // The statement's leading words, enough to recognise CREATE [OR REPLACE] FUNCTION/RULE.
    let mut head: Vec<String> = Vec::new();
    let mut prev = String::new();
    let mut body = 0usize; // BEGIN ATOMIC … END nesting (CASE … END inside counts too)
    let mut parens = 0usize;
    for (k, t) in toks.iter().enumerate() {
        if t.is_comment() {
            continue;
        }
        if t.is_punct(';') && body == 0 && parens == 0 {
            out.push(k);
            head.clear();
            prev.clear();
            continue;
        }
        let word = t.upper(src);
        if head.len() < 4 {
            head.push(word.clone());
        }
        let create = head.first().is_some_and(|w| w == "CREATE");
        if create && head.iter().any(|w| w == "FUNCTION" || w == "PROCEDURE") {
            match word.as_str() {
                "ATOMIC" if body == 0 && prev == "BEGIN" => body = 1,
                "CASE" if body > 0 => body += 1,
                "END" => body = body.saturating_sub(1),
                _ => {}
            }
        } else if create && head.iter().any(|w| w == "RULE") {
            if t.is_punct('(') {
                parens += 1;
            } else if t.is_punct(')') {
                parens = parens.saturating_sub(1);
            }
        }
        prev = word;
    }
    out
}

/// Every statement of a `;`-separated script (without the semicolons), skipping pieces that
/// hold only comments. PostgreSQL runs them one by one, each in its own transaction unless
/// the script opens one, as psql does.
pub fn statements(src: &str, dialect: Dialect) -> Vec<Range<usize>> {
    let toks = tokenize(src, dialect);
    let mut out = Vec::new();
    let mut first = 0usize;
    let mut start = 0usize;
    let ends = breaks(src, &toks, dialect);
    let ends = ends.iter().filter_map(|&k| toks.get(k).map(|t| (k, t.start, t.end)));
    for (k, end, next) in ends.chain(std::iter::once((toks.len(), src.len(), src.len()))) {
        let code = toks.get(first..k).unwrap_or(&[]);
        if code.iter().any(|t| !t.is_comment()) {
            out.push(trim_range(src, start..end));
        }
        first = k + 1;
        start = next;
    }
    out
}

/// If `t` is a `GO` / `GO 5` line, the repeat count.
fn go_line(src: &str, t: &Token) -> Option<u32> {
    let line_start = src[..t.start].rfind('\n').map_or(0, |n| n + 1);
    let line_end = src[t.end..].find('\n').map_or(src.len(), |n| t.end + n);
    let line = src.get(line_start..line_end)?.trim();
    let mut parts = line.split_whitespace();
    if !parts.next()?.eq_ignore_ascii_case("GO") {
        return None;
    }
    match parts.next() {
        None => Some(1),
        Some(n) => {
            let n: u32 = n.parse().ok()?;
            if parts.next().is_some() {
                None
            } else {
                Some(n.clamp(1, 10_000))
            }
        }
    }
}

/// SQL Server batches: the script split on `GO` lines (`GO n` repeats a batch n times).
/// Each item is (text range, repeat). Empty batches are dropped. For SQLite the whole
/// script is one batch — SQLite itself walks the statements.
pub fn batches(src: &str, dialect: Dialect) -> Vec<(Range<usize>, u32)> {
    if !dialect.has_go_batches() {
        return if src.trim().is_empty() {
            vec![]
        } else {
            vec![(0..src.len(), 1)]
        };
    }
    let toks = tokenize(src, dialect);
    let mut out = Vec::new();
    let mut start = 0;
    for t in &toks {
        if t.kind == TokenKind::Word
            && t.upper(src) == "GO"
            && let Some(n) = go_line(src, t)
        {
            let line_start = src[..t.start].rfind('\n').map_or(0, |n| n + 1);
            push_batch(&mut out, src, start..line_start, n);
            start = src[t.end..].find('\n').map_or(src.len(), |n| t.end + n + 1);
        }
    }
    push_batch(&mut out, src, start..src.len(), 1);
    out
}

fn push_batch(out: &mut Vec<(Range<usize>, u32)>, src: &str, r: Range<usize>, n: u32) {
    if src.get(r.clone()).is_some_and(|t| !only_comments(t)) {
        out.push((r, n));
    }
}

/// True when `text` contains nothing but whitespace and comments.
pub fn only_comments(text: &str) -> bool {
    tokenize(text, Dialect::MsSql).iter().all(Token::is_comment)
}

/// Trim whitespace (not comments) from both ends of `r` within `src`.
fn trim_range(src: &str, r: Range<usize>) -> Range<usize> {
    let Some(s) = src.get(r.clone()) else { return r };
    let lead = s.len() - s.trim_start().len();
    let trail = s.len() - s.trim_end().len();
    let start = r.start + lead;
    (start)..(r.end - trail).max(start)
}

/// The statement around `caret`: delimited by `;`/`GO`, and narrowed to the blank-line
/// separated paragraph when the statement spans several (SSMS-style scripts often have
/// no semicolons). Returns a trimmed range, or None if there is only whitespace/comments.
pub fn statement_at(src: &str, caret: usize, dialect: Dialect) -> Option<Range<usize>> {
    let toks = tokenize(src, dialect);
    let mut a = 0usize; // token index range of the statement
    let mut b = toks.len();
    let mut start = 0usize;
    let mut end = src.len();
    for k in breaks(src, &toks, dialect) {
        if toks[k].end <= caret {
            a = k + 1;
            start = toks[k].end;
        } else {
            b = k;
            end = toks[k].start;
            break;
        }
    }
    let stmt = &toks[a..b];
    // Paragraphs: split where the gap between two tokens contains a blank line.
    let mut p0 = 0;
    let mut p1 = stmt.len();
    for k in 1..stmt.len() {
        let gap = src.get(stmt[k - 1].end..stmt[k].start).unwrap_or("");
        if !has_blank_line(gap) {
            continue;
        }
        if stmt[k].start <= caret {
            p0 = k;
        } else {
            p1 = k;
            break;
        }
    }
    let para = &stmt[p0..p1];
    let code: Vec<&Token> = para.iter().filter(|t| !t.is_comment()).collect();
    if code.is_empty() {
        return None;
    }
    let r_start = if p0 == 0 {
        start
    } else {
        para.first().map_or(start, |t| t.start)
    };
    let r_end = if p1 == stmt.len() {
        end
    } else {
        para.last().map_or(end, |t| t.end)
    };
    let r = trim_range(src, r_start..r_end);
    if r.is_empty() { None } else { Some(r) }
}

/// The gap between two tokens is pure whitespace (comments are tokens), so it holds a
/// blank line exactly when it has two or more line breaks.
fn has_blank_line(gap: &str) -> bool {
    gap.matches('\n').count() >= 2
}

/// Decide what Ctrl+Enter runs: the selection if any, else the statement at the caret.
pub fn run_target(src: &str, selection: Range<usize>, caret: usize, dialect: Dialect) -> Option<Range<usize>> {
    if selection.start < selection.end {
        let r = trim_range(src, selection);
        return if r.is_empty() { None } else { Some(r) };
    }
    statement_at(src, caret, dialect)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(src: &str, dialect: Dialect) -> Option<String> {
        let caret = src.find('|')?;
        let text = src.replacen('|', "", 1);
        statement_at(&text, caret, dialect).map(|r| text[r].to_string())
    }

    #[test]
    fn statement_by_semicolon() {
        assert_eq!(
            at("select 1; sel|ect 2; select 3", Dialect::Sqlite).as_deref(),
            Some("select 2")
        );
        assert_eq!(at("select 1;\nselect 2|", Dialect::Sqlite).as_deref(), Some("select 2"));
        assert_eq!(at("select ';' as a; |", Dialect::Sqlite), None);
    }

    #[test]
    fn statement_by_go_and_paragraph() {
        let src = "select * from a\nGO\nselect * from b where x = 1|\n\nselect 3";
        assert_eq!(at(src, Dialect::MsSql).as_deref(), Some("select * from b where x = 1"));
        let src = "select * from a\n\nselect *\nfrom b|\n\nselect 3";
        assert_eq!(at(src, Dialect::MsSql).as_deref(), Some("select *\nfrom b"));
        // a blank line inside a string does not split
        let src = "select '\n\n' as x, |1";
        assert_eq!(at(src, Dialect::MsSql).as_deref(), Some("select '\n\n' as x, 1"));
    }

    #[test]
    fn batches_split_on_go_lines_with_counts() {
        let src = "create table t(a int)\nGO\ninsert t values(1)\ngo 3\n-- only a comment\nGO\nselect 1";
        let b: Vec<(String, u32)> = batches(src, Dialect::MsSql)
            .into_iter()
            .map(|(r, n)| (src[r].trim().to_string(), n))
            .collect();
        assert_eq!(
            b,
            vec![
                ("create table t(a int)".to_string(), 1),
                ("insert t values(1)".to_string(), 3),
                ("select 1".to_string(), 1)
            ]
        );
        // "GO" inside a statement is not a separator
        let src = "select go from t";
        assert_eq!(batches(src, Dialect::MsSql).len(), 1);
        // SQLite: one batch
        assert_eq!(batches("select 1; select 2", Dialect::Sqlite).len(), 1);
        assert!(batches("  -- nothing\n", Dialect::MsSql).is_empty());
    }

    #[test]
    fn run_target_prefers_selection() {
        let src = "select 1; select 2";
        assert_eq!(run_target(src, 10..18, 0, Dialect::Sqlite), Some(10..18));
        assert_eq!(run_target(src, 3..3, 3, Dialect::Sqlite), Some(0..8));
    }

    #[test]
    fn postgres_statements_keep_bodies_whole() {
        let all = |src: &str| -> Vec<String> {
            statements(src, Dialect::Postgres)
                .into_iter()
                .filter_map(|r| src.get(r).map(str::to_string))
                .collect()
        };
        assert_eq!(all("select 1; select ';' ;; -- end\n"), vec!["select 1", "select ';'"]);
        assert_eq!(all(" -- nothing\n"), Vec::<String>::new());
        assert_eq!(all(""), Vec::<String>::new());
        assert_eq!(
            all("-- why\nselect 1;"),
            vec!["-- why\nselect 1"],
            "comments stay (hints)"
        );
        let plpgsql = "create function f() returns int language plpgsql as $$ begin return 1; end; $$";
        assert_eq!(all(&format!("{plpgsql};\nselect f()")), vec![plpgsql, "select f()"]);
        let atomic = "create or replace function g(a int) returns int begin atomic select 1; \
                      select case when a > 1 then 2 else 3 end; end";
        assert_eq!(all(&format!("{atomic}; select 2")), vec![atomic, "select 2"]);
        let rule = "create rule r as on insert to t do also (insert into a values (1); insert into b values (2))";
        assert_eq!(all(&format!("{rule}; select 2")), vec![rule, "select 2"]);
        // BEGIN / END as transaction commands are ordinary statements
        assert_eq!(all("begin; select 1; end; select 2").len(), 4);
        assert_eq!(
            at(&format!("select 1; {plpgsql}|; select 2"), Dialect::Postgres).as_deref(),
            Some(plpgsql)
        );
    }
}
