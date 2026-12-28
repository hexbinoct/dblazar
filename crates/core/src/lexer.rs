//! A forgiving SQL lexer. It never fails: unterminated strings/comments/quoted names run
//! to the end of the input and are flagged `open`, which is exactly what an editor needs
//! while the user is still typing. Offsets are byte offsets into the input.

use std::ops::Range;

use crate::dialect::Dialect;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    /// Keyword or bare identifier (`SELECT`, `tblBuyer`, `#temp`).
    Word,
    /// `[x]`, `"x"` or `` `x` `` — the name inside is [`Token::name`].
    QuotedIdent {
        open: bool,
    },
    /// `'...'`, `N'...'`, `X'..'` (SQLite blob), `E'..'` and `$tag$..$tag$` (PostgreSQL).
    String {
        open: bool,
    },
    Number,
    /// `@name` / `@@name` (T-SQL variables and globals; also SQLite `@param`), `:name`, `?1`,
    /// `$1` (PostgreSQL).
    Variable,
    LineComment,
    BlockComment {
        open: bool,
    },
    /// Any other single character (`,`, `(`, `=`, `;`, `.` …).
    Punct(char),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub start: usize,
    pub end: usize,
}

impl Token {
    pub fn range(&self) -> Range<usize> {
        self.start..self.end
    }

    pub fn text<'a>(&self, src: &'a str) -> &'a str {
        src.get(self.start..self.end).unwrap_or("")
    }

    /// The identifier a word or quoted identifier names (quotes removed, `]]` unescaped).
    pub fn name(&self, src: &str) -> Option<String> {
        let t = self.text(src);
        match self.kind {
            TokenKind::Word => Some(t.to_string()),
            TokenKind::QuotedIdent { open } => {
                let mut chars = t.chars();
                let q = chars.next()?;
                let inner = &t[q.len_utf8()..];
                let inner = if open {
                    inner
                } else {
                    &inner[..inner.len().saturating_sub(1)]
                };
                Some(match q {
                    '[' => inner.replace("]]", "]"),
                    '"' => inner.replace("\"\"", "\""),
                    _ => inner.replace("``", "`"),
                })
            }
            _ => None,
        }
    }

    /// Upper-cased text of a word (for keyword checks); empty for other kinds.
    pub fn upper(&self, src: &str) -> String {
        if self.kind == TokenKind::Word {
            self.text(src).to_ascii_uppercase()
        } else {
            String::new()
        }
    }

    pub fn is_punct(&self, c: char) -> bool {
        self.kind == TokenKind::Punct(c)
    }

    pub fn is_comment(&self) -> bool {
        matches!(self.kind, TokenKind::LineComment | TokenKind::BlockComment { .. })
    }

    /// A word or quoted identifier.
    pub fn is_name_like(&self) -> bool {
        matches!(self.kind, TokenKind::Word | TokenKind::QuotedIdent { .. })
    }
}

fn is_word_start(c: char, dialect: Dialect) -> bool {
    c.is_alphabetic() || c == '_' || (c == '#' && dialect != Dialect::Postgres)
}

/// `#` and `@` belong to names in T-SQL; in PostgreSQL they start operators (`#>`, `@>`).
fn is_word_char(c: char, dialect: Dialect) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$') || (matches!(c, '#' | '@') && dialect != Dialect::Postgres)
}

/// Tokenize `src`. Whitespace is skipped; comments are kept (callers filter them).
pub fn tokenize(src: &str, dialect: Dialect) -> Vec<Token> {
    let pg = dialect == Dialect::Postgres;
    let is_word_start = |c| is_word_start(c, dialect);
    let is_word_char = |c| is_word_char(c, dialect);
    let mut out = Vec::new();
    let mut it = src.char_indices().peekable();
    while let Some(&(i, c)) = it.peek() {
        if c.is_whitespace() {
            it.next();
            continue;
        }
        let rest = &src[i..];
        let push = |out: &mut Vec<Token>, kind, end| out.push(Token { kind, start: i, end });

        // comments
        if rest.starts_with("--") {
            let end = rest.find('\n').map_or(src.len(), |n| i + n);
            push(&mut out, TokenKind::LineComment, end);
            skip_to(&mut it, end);
            continue;
        }
        if rest.starts_with("/*") {
            let (end, open) = block_comment_end(src, i, dialect);
            push(&mut out, TokenKind::BlockComment { open }, end);
            skip_to(&mut it, end);
            continue;
        }
        if pg && let Some((end, open)) = pg_string_end(src, i) {
            push(&mut out, TokenKind::String { open }, end);
            skip_to(&mut it, end);
            continue;
        }
        // strings, including N'..' (T-SQL unicode) and X'..' (blob literal)
        let prefixed =
            (rest.starts_with("N'") || rest.starts_with("n'") || rest.starts_with("X'") || rest.starts_with("x'"))
                && !src[..i].chars().next_back().is_some_and(is_word_char);
        if c == '\'' || prefixed {
            let quote_at = if prefixed { i + 1 } else { i };
            let (end, open) = quoted_end(src, quote_at, '\'');
            push(&mut out, TokenKind::String { open }, end);
            skip_to(&mut it, end);
            continue;
        }
        // quoted identifiers (`a[1]` is an array element in PostgreSQL)
        if c == '"' || (!pg && (c == '[' || c == '`')) {
            let close = if c == '[' { ']' } else { c };
            let (end, open) = quoted_end(src, i, close);
            push(&mut out, TokenKind::QuotedIdent { open }, end);
            skip_to(&mut it, end);
            continue;
        }
        // variables / parameters
        let variable = if pg {
            // `::`, `@>` and `?` are operators; only `$1` is a parameter.
            c == '$' && rest[1..].starts_with(|n: char| n.is_ascii_digit())
        } else {
            c == '@' || ((c == ':' || c == '$') && rest[1..].starts_with(is_word_start)) || (c == '?')
        };
        if variable {
            let mut end = i + c.len_utf8();
            for (j, ch) in src[end..].char_indices() {
                if is_word_char(ch) || (c == '?' && ch.is_ascii_digit()) {
                    end = i + c.len_utf8() + j + ch.len_utf8();
                } else {
                    break;
                }
            }
            push(&mut out, TokenKind::Variable, end);
            skip_to(&mut it, end);
            continue;
        }
        // numbers: 12, 1.5, .5, 1e10, 0x1F
        if c.is_ascii_digit() || (c == '.' && rest[1..].starts_with(|n: char| n.is_ascii_digit())) {
            let end = number_end(src, i);
            push(&mut out, TokenKind::Number, end);
            skip_to(&mut it, end);
            continue;
        }
        if is_word_start(c) {
            let mut end = i + c.len_utf8();
            for (j, ch) in src[end..].char_indices() {
                if is_word_char(ch) {
                    end = i + c.len_utf8() + j + ch.len_utf8();
                } else {
                    break;
                }
            }
            push(&mut out, TokenKind::Word, end);
            skip_to(&mut it, end);
            continue;
        }
        push(&mut out, TokenKind::Punct(c), i + c.len_utf8());
        it.next();
    }
    out
}

/// PostgreSQL-only strings starting at `i`: `E'it\'s'` (backslash escapes) and
/// `$$ … $$` / `$tag$ … $tag$`. Returns (end, still_open), or None if there is none.
fn pg_string_end(src: &str, i: usize) -> Option<(usize, bool)> {
    let rest = src.get(i..)?;
    if rest.starts_with("E'") || rest.starts_with("e'") {
        let mut chars = rest[2..].char_indices().peekable();
        while let Some((j, ch)) = chars.next() {
            let doubled = ch == '\'' && chars.peek().is_some_and(|&(_, n)| n == '\'');
            if ch == '\\' || doubled {
                chars.next();
            } else if ch == '\'' {
                return Some((i + 2 + j + 1, false));
            }
        }
        return Some((src.len(), true));
    }
    let tag_len = rest.strip_prefix('$')?.find('$')?;
    let tag = rest.get(1..1 + tag_len)?;
    if tag.starts_with(|c: char| c.is_ascii_digit()) || !tag.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return None;
    }
    let delimiter = rest.get(..tag_len + 2)?;
    let body = i + delimiter.len();
    Some(match src.get(body..)?.find(delimiter) {
        Some(n) => (body + n + delimiter.len(), false),
        None => (src.len(), true),
    })
}

fn skip_to(it: &mut std::iter::Peekable<std::str::CharIndices<'_>>, end: usize) {
    while let Some(&(j, _)) = it.peek() {
        if j >= end {
            break;
        }
        it.next();
    }
}

/// End of a quoted run starting with the opening quote at `start`; a doubled closing
/// quote is an escape. Returns (end, still_open).
fn quoted_end(src: &str, start: usize, close: char) -> (usize, bool) {
    let open_len = src[start..].chars().next().map_or(1, char::len_utf8);
    let mut chars = src[start + open_len..].char_indices().peekable();
    while let Some((j, ch)) = chars.next() {
        if ch == close {
            if chars.peek().is_some_and(|&(_, n)| n == close) {
                chars.next();
                continue;
            }
            return (start + open_len + j + ch.len_utf8(), false);
        }
    }
    (src.len(), true)
}

/// T-SQL and PostgreSQL block comments nest; SQLite's don't.
fn block_comment_end(src: &str, start: usize, dialect: Dialect) -> (usize, bool) {
    let bytes = src.as_bytes();
    let mut depth = 0usize;
    let mut k = start;
    while k + 1 < bytes.len() {
        if bytes[k] == b'/' && bytes[k + 1] == b'*' {
            if depth == 0 || dialect != Dialect::Sqlite {
                depth += 1;
            }
            k += 2;
        } else if bytes[k] == b'*' && bytes[k + 1] == b'/' {
            depth = depth.saturating_sub(1);
            k += 2;
            if depth == 0 {
                return (k, false);
            }
        } else {
            k += 1;
        }
    }
    (src.len(), true)
}

fn number_end(src: &str, start: usize) -> usize {
    let bytes = src.as_bytes();
    let mut k = start;
    if bytes.get(k) == Some(&b'0') && matches!(bytes.get(k + 1), Some(b'x' | b'X')) {
        k += 2;
        while bytes.get(k).is_some_and(u8::is_ascii_hexdigit) {
            k += 1;
        }
        return k;
    }
    while bytes.get(k).is_some_and(u8::is_ascii_digit) {
        k += 1;
    }
    if bytes.get(k) == Some(&b'.') {
        k += 1;
        while bytes.get(k).is_some_and(u8::is_ascii_digit) {
            k += 1;
        }
    }
    if matches!(bytes.get(k), Some(b'e' | b'E')) {
        let mut m = k + 1;
        if matches!(bytes.get(m), Some(b'+' | b'-')) {
            m += 1;
        }
        if bytes.get(m).is_some_and(u8::is_ascii_digit) {
            k = m;
            while bytes.get(k).is_some_and(u8::is_ascii_digit) {
                k += 1;
            }
        }
    }
    k
}

/// Coloring classes for the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Highlight {
    Keyword,
    Function,
    Type,
    Identifier,
    QuotedIdent,
    String,
    Number,
    Comment,
    Variable,
    Operator,
    Punctuation,
}

/// Classify every token for syntax coloring. Gaps (whitespace) are not listed.
pub fn highlight(src: &str, dialect: Dialect) -> Vec<(Range<usize>, Highlight)> {
    let toks = tokenize(src, dialect);
    let mut out = Vec::with_capacity(toks.len());
    for (k, t) in toks.iter().enumerate() {
        let h = match t.kind {
            TokenKind::Word => {
                let up = t.upper(src);
                let next_is_paren = toks.get(k + 1).is_some_and(|n| n.is_punct('(') && n.start == t.end);
                if next_is_paren && dialect.is_function(&up) {
                    Highlight::Function
                } else if dialect.is_keyword(&up) {
                    Highlight::Keyword
                } else if dialect.is_type(&up) {
                    Highlight::Type
                } else if next_is_paren {
                    Highlight::Function
                } else {
                    Highlight::Identifier
                }
            }
            TokenKind::QuotedIdent { .. } => Highlight::QuotedIdent,
            TokenKind::String { .. } => Highlight::String,
            TokenKind::Number => Highlight::Number,
            TokenKind::Variable => Highlight::Variable,
            TokenKind::LineComment | TokenKind::BlockComment { .. } => Highlight::Comment,
            TokenKind::Punct(c) => {
                if "=<>!+-*/%|&^~".contains(c) {
                    Highlight::Operator
                } else {
                    Highlight::Punctuation
                }
            }
        };
        out.push((t.range(), h));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str) -> Vec<(TokenKind, &str)> {
        tokenize(src, Dialect::MsSql)
            .iter()
            .map(|t| (t.kind, t.text(src)))
            .collect()
    }

    #[test]
    fn words_strings_numbers_punct() {
        let k = kinds("SELECT a, 'x''y', 1.5e3 FROM t;");
        assert_eq!(
            k,
            vec![
                (TokenKind::Word, "SELECT"),
                (TokenKind::Word, "a"),
                (TokenKind::Punct(','), ","),
                (TokenKind::String { open: false }, "'x''y'"),
                (TokenKind::Punct(','), ","),
                (TokenKind::Number, "1.5e3"),
                (TokenKind::Word, "FROM"),
                (TokenKind::Word, "t"),
                (TokenKind::Punct(';'), ";"),
            ]
        );
    }

    #[test]
    fn unicode_strings_quoted_names_variables() {
        let src = "select N'ünï', [My Col], @id, @@ROWCOUNT, #tmp, 0xFF";
        let k = kinds(src);
        assert!(k.contains(&(TokenKind::String { open: false }, "N'ünï'")));
        assert!(k.contains(&(TokenKind::QuotedIdent { open: false }, "[My Col]")));
        assert!(k.contains(&(TokenKind::Variable, "@id")));
        assert!(k.contains(&(TokenKind::Variable, "@@ROWCOUNT")));
        assert!(k.contains(&(TokenKind::Word, "#tmp")));
        assert!(k.contains(&(TokenKind::Number, "0xFF")));
        let toks = tokenize(src, Dialect::MsSql);
        let q = toks.iter().find(|t| matches!(t.kind, TokenKind::QuotedIdent { .. }));
        assert_eq!(q.and_then(|t| t.name(src)).as_deref(), Some("My Col"));
    }

    #[test]
    fn unterminated_tokens_are_open_and_run_to_end() {
        let src = "select 'abc";
        let t = tokenize(src, Dialect::Sqlite);
        assert_eq!(
            t.last().map(|t| (t.kind, t.end)),
            Some((TokenKind::String { open: true }, src.len()))
        );
        let src = "select [Order Li";
        let t = tokenize(src, Dialect::MsSql);
        assert_eq!(t.last().map(|t| t.kind), Some(TokenKind::QuotedIdent { open: true }));
        assert_eq!(t.last().and_then(|t| t.name(src)).as_deref(), Some("Order Li"));
    }

    #[test]
    fn comments_line_block_and_nested_tsql() {
        let src = "a -- c\n b /* x /* y */ z */ c";
        let ms: Vec<_> = tokenize(src, Dialect::MsSql)
            .iter()
            .map(|t| t.text(src).to_string())
            .collect();
        assert_eq!(ms, vec!["a", "-- c", "b", "/* x /* y */ z */", "c"]);
        // SQLite does not nest: the comment ends at the first */
        let lite: Vec<_> = tokenize(src, Dialect::Sqlite)
            .iter()
            .map(|t| t.text(src).to_string())
            .collect();
        assert_eq!(lite[3], "/* x /* y */");
    }

    #[test]
    fn highlight_distinguishes_functions_keywords_types() {
        let src = "SELECT GETDATE(), CAST(x AS nvarchar) FROM t";
        let h = highlight(src, Dialect::MsSql);
        let of = |w: &str| h.iter().find(|(r, _)| &src[r.clone()] == w).map(|(_, h)| *h);
        assert_eq!(of("SELECT"), Some(Highlight::Keyword));
        assert_eq!(of("GETDATE"), Some(Highlight::Function));
        assert_eq!(of("nvarchar"), Some(Highlight::Type));
        assert_eq!(of("x"), Some(Highlight::Identifier));
    }

    #[test]
    fn never_panics_on_odd_input() {
        for src in [
            "", "'", "[", "/*", "--", "@", "0x", ".", "N'", "é", "\"\"\"", "1e", "a.b.c.",
        ] {
            let _ = tokenize(src, Dialect::MsSql);
            let _ = highlight(src, Dialect::Sqlite);
        }
    }

    #[test]
    fn postgres_strings_casts_operators_and_arrays() {
        let kinds = |src: &str| -> Vec<(TokenKind, String)> {
            tokenize(src, Dialect::Postgres)
                .iter()
                .map(|t| (t.kind, t.text(src).to_string()))
                .collect()
        };
        let string = TokenKind::String { open: false };
        assert_eq!(kinds("$$ a; 'b $$"), vec![(string, "$$ a; 'b $$".into())]);
        assert_eq!(
            kinds("$fn$ select $$x$$; $fn$"),
            vec![(string, "$fn$ select $$x$$; $fn$".into())],
            "an inner $$ does not close $fn$"
        );
        assert_eq!(kinds("$$ open")[0].0, TokenKind::String { open: true });
        assert_eq!(kinds(r"E'it\'s; ok'"), vec![(string, r"E'it\'s; ok'".into())]);
        assert_eq!(
            kinds(r"'c:\'")[0],
            (string, r"'c:\'".into()),
            "no escapes in plain strings"
        );
        assert_eq!(kinds("$1")[0].0, TokenKind::Variable);
        let words = |src: &str| -> Vec<String> {
            kinds(src)
                .into_iter()
                .filter(|(k, _)| *k == TokenKind::Word)
                .map(|(_, t)| t)
                .collect()
        };
        assert_eq!(words("a::int"), vec!["a", "int"]);
        assert_eq!(words("tags@>x"), vec!["tags", "x"]);
        assert_eq!(words("doc#>>path"), vec!["doc", "path"]);
        assert_eq!(words("arr[i] ? k"), vec!["arr", "i", "k"]);
        // odd or unfinished text never panics
        for src in ["$", "$$", "$é$ x", "E'", r"e'\", "a$b$c", "$1$2", "::", "$a b$"] {
            for d in [Dialect::Postgres, Dialect::MsSql, Dialect::Sqlite] {
                let _ = highlight(src, d);
            }
        }
    }
}
