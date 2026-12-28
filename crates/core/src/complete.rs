//! Scope-aware SQL autocomplete — pure, so it is unit-tested without a UI.
//!
//! What it offers depends on where the caret is (all name matching is case-insensitive):
//! - after `FROM` / `JOIN` / `UPDATE` / `INTO` (or a comma in a `FROM` list): tables and views;
//! - where a column can go (`SELECT` list, `WHERE`, `ON`, `AND`/`OR`, `ORDER`/`GROUP BY`,
//!   `SET`, operators, `(`, `,`): **only the columns of the tables in the current
//!   statement**, each tagged with its alias when several tables are joined; a column name
//!   shared by two tables is inserted as `alias.column`. Then built-in functions and keywords;
//! - after `alias.` / `table.` / `schema.table.`: that table's columns; after `schema.`: its tables;
//! - SQL Server: `@` → declared variables and `@@` globals, `USE` → databases,
//!   `EXEC` → stored procedures, `CAST(x AS` / `CONVERT(` / `DECLARE @v` → data types;
//! - SQLite: `PRAGMA` → pragma names, `CAST(x AS` → storage classes;
//! - at the start of a statement: statement keywords.
//!
//! The list opens by itself after `SELECT `, `WHERE `, `FROM `, `JOIN `, `ON ` … even with
//! nothing typed; anywhere else it needs a typed character or an explicit request
//! (Ctrl+Space). The "current statement" is the `;`/`GO`-delimited statement around the caret,
//! narrowed to its blank-line paragraph when that paragraph has its own `FROM`.

use std::ops::Range;

use crate::dialect::{Dialect, STATEMENT_STARTERS, is_reserved};
use crate::lexer::{Token, TokenKind, tokenize};
use crate::schema::{ColumnInfo, RoutineKind, SchemaIndex, TableInfo, TableKind};
use crate::split::is_break;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ItemKind {
    Column,
    Table,
    View,
    Alias,
    Schema,
    Database,
    Procedure,
    Function,
    Keyword,
    Type,
    Variable,
    Pragma,
}

/// One completion candidate.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// What the list shows.
    pub label: String,
    pub kind: ItemKind,
    /// Grey text beside the label: data type, alias, signature …
    pub detail: String,
    /// What replaces the typed word.
    pub insert: String,
    /// Tie-breaker between equally good matches (higher first).
    pub boost: i32,
}

/// The candidates, already filtered and ranked for the typed word, and the byte range of
/// the source they replace.
#[derive(Clone, Debug, PartialEq)]
pub struct Completions {
    pub replace: Range<usize>,
    pub items: Vec<Item>,
}

/// Where and how completion was requested.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    pub text: &'a str,
    /// Caret byte offset.
    pub caret: usize,
    /// Ctrl+Space (true) or typing (false).
    pub explicit: bool,
    pub dialect: Dialect,
}

/// Keywords followed by a table name.
const TABLE_KEYWORDS: &[&str] = &["FROM", "JOIN", "UPDATE", "INTO", "TABLE"];
/// Keywords after which an expression (column) is expected.
const COLUMN_KEYWORDS: &[&str] = &[
    "SELECT",
    "WHERE",
    "AND",
    "OR",
    "NOT",
    "ON",
    "BY",
    "SET",
    "HAVING",
    "DISTINCT",
    "WHEN",
    "THEN",
    "ELSE",
    "CASE",
    "BETWEEN",
    "LIKE",
    "IN",
    "ALL",
    "RETURN",
    "OVER",
    "PRINT",
    "IF",
    "WHILE",
    "ILIKE",
    "RETURNING",
];
/// After these (plus a space) the list opens without typing a letter.
const AUTO_OPEN: &[&str] = &[
    "SELECT", "WHERE", "AND", "OR", "ON", "BY", "SET", "HAVING", "FROM", "JOIN", "UPDATE", "INTO", "USE", "EXEC",
    "EXECUTE", "PRAGMA", "CALL",
];
/// Clause keywords used to tell a FROM-list comma from a SELECT-list comma.
const CLAUSE_KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "GROUP",
    "ORDER",
    "HAVING",
    "ON",
    "SET",
    "JOIN",
    "VALUES",
    "UNION",
    "INTO",
    "UPDATE",
    "BY",
    "LIMIT",
    "EXCEPT",
    "INTERSECT",
];
const COLUMN_PUNCT: &[char] = &[',', '(', '=', '<', '>', '!', '+', '-', '*', '/', '%', '|', '&', '^'];
/// Keywords that sensibly follow a finished expression or table reference.
const AFTER_EXPR_KEYWORDS: &[&str] = &[
    "WHERE",
    "JOIN",
    "INNER",
    "LEFT",
    "RIGHT",
    "FULL",
    "CROSS",
    "OUTER",
    "ON",
    "AS",
    "ORDER",
    "GROUP",
    "HAVING",
    "UNION",
    "EXCEPT",
    "INTERSECT",
    "LIMIT",
    "OFFSET",
    "AND",
    "OR",
    "NOT",
    "IN",
    "IS",
    "LIKE",
    "BETWEEN",
    "ASC",
    "DESC",
    "THEN",
    "ELSE",
    "END",
    "WHEN",
    "SET",
    "VALUES",
    "FROM",
    "INTO",
    "APPLY",
    "OUTPUT",
    "OPTION",
    "WITH",
    "COLLATE",
    "ESCAPE",
    "OVER",
    "FETCH",
    "NULLS",
    "GLOB",
    "REGEXP",
    "MATCH",
    "RETURNING",
    "FOR",
    "PIVOT",
    "UNPIVOT",
    "WINDOW",
    "USING",
    "NATURAL",
    "SELECT",
];

const MAX_ITEMS: usize = 300;

/// A table reference in a statement: `[schema.]table [AS] alias`, or a derived table
/// (`(SELECT …) alias`) with `table == None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableRef {
    pub schema: Option<String>,
    pub table: Option<String>,
    pub alias: Option<String>,
}

fn is_kw(t: Option<&Token>, src: &str, set: &[&str]) -> bool {
    t.is_some_and(|t| t.kind == TokenKind::Word && set.contains(&t.upper(src).as_str()))
}

fn is_name(t: Option<&Token>, src: &str) -> bool {
    t.is_some_and(|t| match t.kind {
        TokenKind::QuotedIdent { .. } => true,
        TokenKind::Word => !is_reserved(&t.upper(src)),
        _ => false,
    })
}

fn skip_parens(toks: &[&Token], mut j: usize) -> usize {
    let mut depth = 0usize;
    while let Some(t) = toks.get(j) {
        if t.is_punct('(') {
            depth += 1;
        } else if t.is_punct(')') {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return j + 1;
            }
        }
        j += 1;
    }
    j
}

fn read_alias(toks: &[&Token], src: &str, j: usize) -> (Option<String>, usize) {
    if is_kw(toks.get(j).copied(), src, &["AS"]) && is_name(toks.get(j + 1).copied(), src) {
        return (toks.get(j + 1).and_then(|t| t.name(src)), j + 2);
    }
    if is_name(toks.get(j).copied(), src) {
        return (toks.get(j).and_then(|t| t.name(src)), j + 1);
    }
    (None, j)
}

fn read_ref(toks: &[&Token], src: &str, j: usize) -> Option<(Option<TableRef>, usize)> {
    // PostgreSQL: `JOIN LATERAL (…) x`, `FROM ONLY parent p`.
    let modifier = is_kw(toks.get(j).copied(), src, &["LATERAL", "ONLY"])
        && toks
            .get(j + 1)
            .is_some_and(|n| n.is_punct('(') || is_name(Some(n), src));
    let j = if modifier { j + 1 } else { j };
    let t = toks.get(j)?;
    if t.is_punct('(') {
        let (alias, next) = read_alias(toks, src, skip_parens(toks, j));
        let r = alias.map(|a| TableRef {
            schema: None,
            table: None,
            alias: Some(a),
        });
        return Some((r, next));
    }
    if !is_name(Some(t), src) {
        return None;
    }
    let mut parts = vec![t.name(src)?];
    let mut j = j + 1;
    while let (Some(dot), Some(next)) = (toks.get(j), toks.get(j + 1)) {
        let adjacent = toks.get(j - 1).is_some_and(|p| p.end == dot.start);
        if dot.is_punct('.') && adjacent && next.is_name_like() {
            parts.push(next.name(src)?);
            j += 2;
        } else {
            break;
        }
    }
    if toks.get(j).is_some_and(|t| t.is_punct('(')) {
        j = skip_parens(toks, j); // table-valued function args or an INSERT column list
    }
    let (alias, next) = read_alias(toks, src, j);
    let table = parts.pop();
    let schema = parts.pop();
    Some((Some(TableRef { schema, table, alias }), next))
}

/// Tables referenced by a statement's tokens: FROM (incl. comma lists), JOIN, UPDATE,
/// INSERT INTO.
pub fn find_table_refs(src: &str, toks: &[&Token]) -> Vec<TableRef> {
    let mut refs = Vec::new();
    for i in 0..toks.len() {
        if !is_kw(toks.get(i).copied(), src, TABLE_KEYWORDS) {
            continue;
        }
        let from = is_kw(toks.get(i).copied(), src, &["FROM"]);
        let mut j = i + 1;
        while let Some((r, next)) = read_ref(toks, src, j) {
            refs.extend(r);
            j = next;
            if from && toks.get(j).is_some_and(|t| t.is_punct(',')) {
                j += 1;
                continue;
            }
            break;
        }
    }
    refs
}

/// Code tokens of the statement around `caret`, and of its blank-line paragraph.
fn statement_around<'t>(
    src: &str,
    toks: &'t [Token],
    caret: usize,
    dialect: Dialect,
) -> (Vec<&'t Token>, Vec<&'t Token>) {
    let mut a = 0;
    let mut b = toks.len();
    for k in 0..toks.len() {
        if !is_break(src, toks, k, dialect) {
            continue;
        }
        if toks[k].end <= caret {
            a = k + 1;
        } else {
            b = k;
            break;
        }
    }
    let stmt: Vec<&Token> = toks[a..b].iter().filter(|t| !t.is_comment()).collect();
    let mut p0 = 0;
    let mut p1 = stmt.len();
    for k in 1..stmt.len() {
        let gap = src.get(stmt[k - 1].end..stmt[k].start).unwrap_or("");
        if gap.matches('\n').count() < 2 || !gap.trim().is_empty() {
            continue;
        }
        if stmt[k].start <= caret {
            p0 = k;
        } else {
            p1 = k;
            break;
        }
    }
    let para = stmt[p0..p1].to_vec();
    (stmt, para)
}

fn scope_refs(src: &str, toks: &[Token], caret: usize, dialect: Dialect) -> Vec<TableRef> {
    let (stmt, para) = statement_around(src, toks, caret, dialect);
    let own = find_table_refs(src, &para);
    if own.is_empty() {
        find_table_refs(src, &stmt)
    } else {
        own
    }
}

/// The nearest clause keyword before the caret at the same paren depth.
fn clause_before(src: &str, before: &[&Token]) -> Option<String> {
    let mut depth = 0usize;
    for t in before.iter().rev() {
        if t.is_punct(')') {
            depth += 1;
        } else if t.is_punct('(') {
            if depth == 0 {
                return Some("(".into());
            }
            depth -= 1;
        } else if depth == 0 && is_kw(Some(t), src, CLAUSE_KEYWORDS) {
            return Some(t.upper(src));
        }
    }
    None
}

/// The word before the unmatched `(` that encloses the caret, e.g. `CAST` in `CAST(x AS |`.
fn enclosing_call(src: &str, before: &[&Token]) -> Option<String> {
    let mut depth = 0usize;
    for (k, t) in before.iter().enumerate().rev() {
        if t.is_punct(')') {
            depth += 1;
        } else if t.is_punct('(') {
            if depth == 0 {
                return k.checked_sub(1).and_then(|p| before.get(p)).map(|w| w.upper(src));
            }
            depth -= 1;
        }
    }
    None
}

// ------------------------------------------------------------------ ranking

/// Split `intBuyerID` / `unit_price` into word parts for boundary matching.
fn word_parts(label: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in label.chars() {
        if c == '_' || c == ' ' || c == '.' {
            if !cur.is_empty() {
                parts.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if c.is_uppercase() && prev_lower && !cur.is_empty() {
            parts.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
        cur.extend(c.to_lowercase());
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

fn is_subsequence(needle: &str, hay: &str) -> bool {
    let mut h = hay.chars();
    needle.chars().all(|n| h.any(|c| c == n))
}

/// How well `label` matches the typed `word` (None = filtered out).
pub fn match_score(label: &str, word: &str, prefix_only: bool) -> Option<i32> {
    if word.is_empty() {
        return Some(0);
    }
    let l = label.to_lowercase();
    let w = word.to_lowercase();
    if l == w {
        return Some(100);
    }
    if l.starts_with(&w) {
        return Some(80);
    }
    if prefix_only {
        return None;
    }
    if word_parts(label).iter().any(|p| p.starts_with(&w)) {
        return Some(60);
    }
    if l.contains(&w) {
        return Some(40);
    }
    if w.chars().count() >= 2 && is_subsequence(&w, &l) {
        return Some(20);
    }
    None
}

fn kind_rank(k: ItemKind) -> u8 {
    match k {
        ItemKind::Column => 0,
        ItemKind::Variable => 1,
        ItemKind::Table | ItemKind::View => 2,
        ItemKind::Alias => 3,
        ItemKind::Database | ItemKind::Schema | ItemKind::Procedure | ItemKind::Pragma => 4,
        ItemKind::Type => 5,
        ItemKind::Function => 6,
        ItemKind::Keyword => 7,
    }
}

fn rank(items: Vec<Item>, word: &str, keyword_prefix_only: bool) -> Vec<Item> {
    let mut scored: Vec<(i32, Item)> = items
        .into_iter()
        .filter_map(|it| {
            let prefix_only = keyword_prefix_only && it.kind == ItemKind::Keyword;
            match_score(&it.label, word, prefix_only).map(|s| (s, it))
        })
        .collect();
    scored.sort_by(|(sa, a), (sb, b)| {
        sb.cmp(sa)
            .then(b.boost.cmp(&a.boost))
            .then(kind_rank(a.kind).cmp(&kind_rank(b.kind)))
            .then(a.label.len().cmp(&b.label.len()))
            .then(a.label.to_lowercase().cmp(&b.label.to_lowercase()))
    });
    // Same label + same insert twice (e.g. a keyword that is also a function) → keep the best.
    let mut seen = std::collections::HashSet::new();
    scored
        .into_iter()
        .map(|(_, it)| it)
        .filter(|it| seen.insert((it.label.to_lowercase(), it.insert.clone())))
        .take(MAX_ITEMS)
        .collect()
}

// ------------------------------------------------------------------ item builders

struct Ctx<'a> {
    dialect: Dialect,
    /// Typing inside `[` / `"`: insert bare names (the quote is already there).
    in_quote: bool,
    /// The user types keywords in lower case → insert them in lower case.
    lower_keywords: bool,
    /// `(` already follows the caret → don't add another one after a function name.
    paren_follows: bool,
    index: &'a SchemaIndex,
}

impl Ctx<'_> {
    fn name(&self, n: &str) -> String {
        if self.in_quote {
            n.to_string()
        } else {
            self.dialect.quote_ident(n)
        }
    }

    fn keyword(&self, k: &str) -> Item {
        let insert = if self.lower_keywords {
            k.to_lowercase()
        } else {
            k.to_uppercase()
        };
        Item {
            label: k.to_uppercase(),
            kind: ItemKind::Keyword,
            detail: "keyword".into(),
            insert,
            boost: 0,
        }
    }

    fn keywords(&self, list: &[&str]) -> Vec<Item> {
        list.iter()
            .filter(|k| self.dialect.is_keyword(k))
            .map(|k| self.keyword(k))
            .collect()
    }

    fn functions(&self) -> Vec<Item> {
        self.dialect
            .functions()
            .iter()
            .map(|b| {
                let insert = if self.paren_follows {
                    b.name.to_string()
                } else {
                    format!("{}(", b.name)
                };
                Item {
                    label: b.name.to_string(),
                    kind: ItemKind::Function,
                    detail: b.signature.into(),
                    insert,
                    boost: 0,
                }
            })
            .collect()
    }

    fn types(&self) -> Vec<Item> {
        self.dialect
            .types()
            .iter()
            .map(|t| Item {
                label: t.to_string(),
                kind: ItemKind::Type,
                detail: "type".into(),
                insert: t.to_string(),
                boost: 1,
            })
            .collect()
    }

    fn table_item(&self, t: &TableInfo, schema_prefix: bool) -> Item {
        let show_schema = t.schema.as_deref().is_some_and(|s| s != "main");
        let mut detail = Vec::new();
        if show_schema {
            detail.push(t.schema.clone().unwrap_or_default());
        }
        if t.kind == TableKind::View {
            detail.push("view".into());
        }
        let name = self.name(&t.name);
        // A bare name that exists in several schemas is inserted schema-qualified.
        // PostgreSQL finds only `public` (the usual search_path) without a schema.
        let needs_schema = self.index.name_count(&t.name) > 1
            || (self.dialect == Dialect::Postgres
                && t.schema.as_deref().is_some_and(|s| s != self.dialect.default_schema()));
        let insert = match (
            &t.schema,
            schema_prefix && needs_schema && show_schema && !self.in_quote,
        ) {
            (Some(s), true) => format!("{}.{name}", self.dialect.quote_ident(s)),
            _ => name,
        };
        Item {
            label: t.name.clone(),
            kind: if t.kind == TableKind::View {
                ItemKind::View
            } else {
                ItemKind::Table
            },
            detail: if detail.is_empty() {
                "table".into()
            } else {
                detail.join(" · ")
            },
            insert,
            boost: 2,
        }
    }

    fn column_item(&self, c: &ColumnInfo, owner: Option<&str>, prefix: Option<&str>) -> Item {
        let mut detail = c.data_type.clone();
        if c.pk {
            detail = format!("pk · {detail}");
        } else if !c.nullable {
            detail = format!("{detail} · not null");
        }
        if let Some(o) = owner {
            detail = format!("{detail} · {o}");
        }
        let insert = match prefix {
            Some(p) => format!("{}.{}", self.dialect.quote_ident(p), self.dialect.quote_ident(&c.name)),
            None => self.name(&c.name),
        };
        Item {
            label: c.name.clone(),
            kind: ItemKind::Column,
            detail,
            insert,
            boost: if c.pk { 6 } else { 5 },
        }
    }

    fn columns_of(&self, t: &TableInfo) -> Vec<Item> {
        t.columns.iter().map(|c| self.column_item(c, None, None)).collect()
    }

    /// Columns of every table in scope; names shared by several get an `alias.` prefix.
    fn scoped_columns(&self, refs: &[TableRef]) -> Vec<Item> {
        let resolved: Vec<(&TableRef, &TableInfo)> = refs
            .iter()
            .filter_map(|r| {
                let t = r.table.as_deref()?;
                self.index.lookup(r.schema.as_deref(), t).map(|ti| (r, ti))
            })
            .collect();
        let multi = resolved.len() > 1;
        let mut counts = std::collections::HashMap::<String, usize>::new();
        for (_, t) in &resolved {
            for c in &t.columns {
                *counts.entry(c.name.to_lowercase()).or_default() += 1;
            }
        }
        let mut out = Vec::new();
        for (r, t) in &resolved {
            let owner = r.alias.clone().unwrap_or_else(|| t.name.clone());
            for c in &t.columns {
                let shared = multi && !self.in_quote && counts.get(&c.name.to_lowercase()).copied().unwrap_or(0) > 1;
                out.push(self.column_item(c, multi.then_some(owner.as_str()), shared.then_some(owner.as_str())));
            }
            if !self.in_quote {
                out.push(Item {
                    label: owner.clone(),
                    kind: ItemKind::Alias,
                    detail: if r.alias.is_some() {
                        format!("alias · {}", t.name)
                    } else {
                        "table".into()
                    },
                    insert: self.dialect.quote_ident(&owner),
                    boost: 1,
                });
            }
        }
        out
    }
}

// ------------------------------------------------------------------ entry point

/// Is the caret inside a string literal or a comment?
fn in_string_or_comment(toks: &[Token], caret: usize) -> bool {
    toks.iter().take_while(|t| t.start < caret).any(|t| match t.kind {
        TokenKind::String { open } => caret < t.end || open,
        TokenKind::LineComment => caret <= t.end,
        TokenKind::BlockComment { open } => caret < t.end || open,
        _ => false,
    })
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$' | '#' | '@')
}

/// Compute completions at the caret.
pub fn complete(index: &SchemaIndex, req: &Request<'_>) -> Option<Completions> {
    let src = req.text;
    let caret = req.caret.min(src.len());
    if !src.is_char_boundary(caret) {
        return None;
    }
    let toks = tokenize(src, req.dialect);
    if in_string_or_comment(&toks, caret) {
        return None;
    }

    // The word being typed — either inside an open [quoted / "quoted name, or bare.
    let quoted = toks
        .iter()
        .find(|t| matches!(t.kind, TokenKind::QuotedIdent { open } if t.start < caret && (open || caret < t.end)));
    let (word_start, anchor) = match quoted {
        Some(q) => (q.start + 1, q.start),
        None => {
            let ws = src[..caret]
                .char_indices()
                .rev()
                .take_while(|&(_, c)| word_char(c))
                .last()
                .map_or(caret, |(i, _)| i);
            (ws, ws)
        }
    };
    let word = &src[word_start..caret];
    if word.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let replace = word_start..caret;

    let code: Vec<&Token> = toks.iter().filter(|t| !t.is_comment()).collect();
    // Qualifier chain right before the anchor: a.b.<caret>
    let mut parts: Vec<String> = Vec::new();
    let mut chain_start = anchor;
    let mut k = code.iter().rposition(|t| t.end <= anchor);
    while let Some(dot_i) = k {
        let dot = code[dot_i];
        if !(dot.is_punct('.') && dot.end == chain_start) {
            break;
        }
        let Some(name_tok) = dot_i.checked_sub(1).and_then(|n| code.get(n)) else {
            break;
        };
        if !(name_tok.is_name_like() && name_tok.end == dot.start) {
            break;
        }
        parts.insert(0, name_tok.name(src).unwrap_or_default());
        chain_start = name_tok.start;
        k = dot_i.checked_sub(2);
        if parts.len() >= 3 {
            break;
        }
    }

    let first_word_lower = word.chars().next().is_some_and(char::is_lowercase)
        || (word.is_empty()
            && code
                .iter()
                .rev()
                .find(|t| t.end <= chain_start && t.kind == TokenKind::Word)
                .is_some_and(|t| t.text(src).chars().all(|c| !c.is_uppercase())));
    let ctx = Ctx {
        dialect: req.dialect,
        in_quote: quoted.is_some(),
        lower_keywords: first_word_lower,
        paren_follows: src[caret..].starts_with('('),
        index,
    };

    // ---- qualified: alias. / table. / schema. / schema.table.
    if !parts.is_empty() {
        let q = parts.last().cloned().unwrap_or_default();
        let q_schema = parts.len().checked_sub(2).and_then(|i| parts.get(i)).cloned();
        let refs = scope_refs(src, &toks, caret, req.dialect);
        let ql = q.to_lowercase();
        let mut table = None;
        if q_schema.is_none() {
            let r = refs
                .iter()
                .find(|r| r.alias.as_deref().is_some_and(|a| a.to_lowercase() == ql))
                .or_else(|| {
                    refs.iter()
                        .find(|r| r.alias.is_none() && r.table.as_deref().is_some_and(|t| t.to_lowercase() == ql))
                });
            if let Some(r) = r {
                table = r.table.as_deref().and_then(|t| index.lookup(r.schema.as_deref(), t));
            }
        }
        // Lenient: a table that is not (yet) in the FROM clause.
        let table = table.or_else(|| index.lookup(q_schema.as_deref(), &q));
        if let Some(t) = table {
            return finish(replace, rank(ctx.columns_of(t), word, false));
        }
        if q_schema.is_none()
            && let Some(schema) = index.schema_named(&q)
        {
            let items = index
                .tables()
                .iter()
                .filter(|t| t.schema.as_deref() == Some(schema))
                .map(|t| ctx.table_item(t, false))
                .collect();
            return finish(replace, rank(items, word, false));
        }
        return None;
    }

    // ---- variables (@name, @@GLOBAL)
    if word.starts_with('@') {
        let mut items: Vec<Item> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for t in &code {
            if t.kind == TokenKind::Variable && !(t.start <= caret && caret <= t.end) && !t.text(src).starts_with("@@")
            {
                let v = t.text(src).to_string();
                if seen.insert(v.to_lowercase()) {
                    items.push(Item {
                        label: v.clone(),
                        kind: ItemKind::Variable,
                        detail: "variable".into(),
                        insert: v,
                        boost: 3,
                    });
                }
            }
        }
        for g in req.dialect.globals() {
            items.push(Item {
                label: g.name.into(),
                kind: ItemKind::Variable,
                detail: g.signature.into(),
                insert: g.name.into(),
                boost: 0,
            });
        }
        return finish(replace, rank(items, word, false));
    }

    let before: Vec<&Token> = code.iter().copied().filter(|t| t.end <= chain_start).collect();
    let prev = before.last().copied();
    let prev_upper = prev.map(|t| t.upper(src)).unwrap_or_default();

    if word.is_empty() && !req.explicit {
        let after_space = src[..chain_start].chars().next_back().is_some_and(char::is_whitespace);
        if quoted.is_some() || !after_space || !is_kw(prev, src, AUTO_OPEN) {
            return None;
        }
    }

    let at_statement_start = match prev {
        None => true,
        Some(p) => {
            let idx = toks.iter().position(|t| t == p);
            p.is_punct(';')
                || idx.is_some_and(|i| is_break(src, &toks, i, req.dialect))
                || matches!(prev_upper.as_str(), "BEGIN" | "GO")
        }
    };

    // ---- decide the context from the token before the word
    let d = req.dialect;
    let items: Vec<Item>;
    let mut keyword_prefix_only = false;
    if is_kw(prev, src, TABLE_KEYWORDS)
        || (prev.is_some_and(|p| p.is_punct(',')) && clause_before(src, &before).as_deref() == Some("FROM"))
    {
        let mut v: Vec<Item> = index.tables().iter().map(|t| ctx.table_item(t, true)).collect();
        if d != Dialect::Sqlite {
            let mut schemas: Vec<&str> = index.tables().iter().filter_map(|t| t.schema.as_deref()).collect();
            schemas.sort_unstable();
            schemas.dedup();
            v.extend(schemas.into_iter().map(|s| Item {
                label: s.into(),
                kind: ItemKind::Schema,
                detail: "schema".into(),
                insert: format!("{}.", ctx.name(s)),
                boost: 0,
            }));
        }
        items = v;
    } else if (d == Dialect::MsSql && matches!(prev_upper.as_str(), "EXEC" | "EXECUTE"))
        || (d == Dialect::Postgres && prev_upper == "CALL")
    {
        items = index
            .snapshot
            .routines
            .iter()
            .filter(|r| r.kind == RoutineKind::Procedure)
            .map(|r| Item {
                label: r.name.clone(),
                kind: ItemKind::Procedure,
                detail: r.schema.clone().unwrap_or_else(|| "procedure".into()),
                insert: ctx.name(&r.name),
                boost: 1,
            })
            .collect();
    } else if d == Dialect::MsSql && prev_upper == "USE" {
        items = index
            .snapshot
            .databases
            .iter()
            .map(|db| Item {
                label: db.clone(),
                kind: ItemKind::Database,
                detail: "database".into(),
                insert: ctx.name(db),
                boost: 1,
            })
            .collect();
    } else if d == Dialect::Sqlite && prev_upper == "PRAGMA" {
        items = d
            .pragmas()
            .iter()
            .map(|p| Item {
                label: p.to_string(),
                kind: ItemKind::Pragma,
                detail: "pragma".into(),
                insert: p.to_string(),
                boost: 1,
            })
            .collect();
    } else if (d == Dialect::Postgres && src[..chain_start].ends_with("::"))
        || (prev_upper == "AS" && matches!(enclosing_call(src, &before).as_deref(), Some("CAST" | "TRY_CAST")))
        || (prev.is_some_and(|p| p.is_punct('('))
            && matches!(enclosing_call(src, &before).as_deref(), Some("CONVERT" | "TRY_CONVERT")))
        || (prev.is_some_and(|p| p.kind == TokenKind::Variable)
            && before.len() >= 2
            && is_kw(before.get(before.len() - 2).copied(), src, &["DECLARE"]))
    {
        items = ctx.types();
    } else if is_kw(prev, src, COLUMN_KEYWORDS)
        || prev.is_some_and(|p| matches!(p.kind, TokenKind::Punct(c) if COLUMN_PUNCT.contains(&c)))
        || (prev.is_some_and(|p| p.kind == TokenKind::Number)
            && before.len() >= 2
            && is_kw(before.get(before.len() - 2).copied(), src, &["TOP"]))
        || (req.explicit && !at_statement_start)
    {
        let refs = scope_refs(src, &toks, caret, d);
        let mut v = ctx.scoped_columns(&refs);
        if !word.is_empty() || req.explicit {
            v.extend(ctx.functions());
            v.extend(ctx.keywords(d.keywords()));
            for it in v.iter_mut().filter(|i| i.kind == ItemKind::Keyword) {
                it.boost = -1;
            }
        }
        items = v;
    } else if at_statement_start {
        items = ctx.keywords(STATEMENT_STARTERS);
    } else if prev.is_some_and(|p| p.kind == TokenKind::Word && d.is_keyword(&p.upper(src))) {
        // After a keyword that has no special meaning here (ORDER → BY, LEFT → JOIN …).
        items = ctx.keywords(d.keywords());
    } else {
        // After a finished name/value/`)`: the user may be typing an alias, so only
        // keywords, matched by prefix, and only after two letters.
        if word.chars().count() < 2 && !req.explicit {
            return None;
        }
        keyword_prefix_only = true;
        // The list is in rough order of likelihood: WHERE before WHEN after a table.
        let mut v = ctx.keywords(AFTER_EXPR_KEYWORDS);
        for (i, it) in v.iter_mut().enumerate() {
            it.boost = -i32::try_from(i).unwrap_or(i32::MAX);
        }
        items = v;
    }
    finish(replace, rank(items, word, keyword_prefix_only))
}

fn finish(replace: Range<usize>, items: Vec<Item>) -> Option<Completions> {
    if items.is_empty() {
        None
    } else {
        Some(Completions { replace, items })
    }
}

#[cfg(test)]
mod tests;
