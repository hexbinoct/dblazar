//! What each supported SQL dialect knows: keywords, built-in functions (with a short
//! signature shown in the completion list), data types, and how identifiers are quoted.

use std::collections::HashSet;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// The databases DBlazar speaks to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Dialect {
    Sqlite,
    MsSql,
    Postgres,
}

mod postgres;

/// A built-in function: name and a one-line signature.
#[derive(Clone, Copy, Debug)]
pub struct Builtin {
    pub name: &'static str,
    pub signature: &'static str,
}

const fn f(name: &'static str, signature: &'static str) -> Builtin {
    Builtin { name, signature }
}

const COMMON_KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "AND",
    "OR",
    "NOT",
    "IN",
    "IS",
    "NULL",
    "LIKE",
    "BETWEEN",
    "EXISTS",
    "JOIN",
    "INNER",
    "LEFT",
    "RIGHT",
    "FULL",
    "OUTER",
    "CROSS",
    "ON",
    "AS",
    "ORDER",
    "BY",
    "GROUP",
    "HAVING",
    "DISTINCT",
    "UNION",
    "ALL",
    "EXCEPT",
    "INTERSECT",
    "INSERT",
    "INTO",
    "VALUES",
    "UPDATE",
    "SET",
    "DELETE",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "CREATE",
    "ALTER",
    "DROP",
    "TABLE",
    "VIEW",
    "INDEX",
    "TRIGGER",
    "PRIMARY",
    "KEY",
    "FOREIGN",
    "REFERENCES",
    "CONSTRAINT",
    "UNIQUE",
    "CHECK",
    "DEFAULT",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "TRANSACTION",
    "ASC",
    "DESC",
    "WITH",
    "RECURSIVE",
    "OVER",
    "PARTITION",
    "ROWS",
    "RANGE",
    "UNBOUNDED",
    "PRECEDING",
    "FOLLOWING",
    "CURRENT",
    "ROW",
    "COLLATE",
    "ESCAPE",
    "CAST",
    "IF",
    "ADD",
    "COLUMN",
    "RENAME",
    "TO",
    "USING",
    "NATURAL",
    "OFFSET",
    "WINDOW",
    "FILTER",
    "RETURNING",
    "TEMPORARY",
    "TEMP",
    "VIEW",
];

const MSSQL_KEYWORDS: &[&str] = &[
    "TOP",
    "PERCENT",
    "TIES",
    "MERGE",
    "MATCHED",
    "SOURCE",
    "TARGET",
    "OUTPUT",
    "INSERTED",
    "DELETED",
    "APPLY",
    "PIVOT",
    "UNPIVOT",
    "FETCH",
    "NEXT",
    "ONLY",
    "FIRST",
    "PROCEDURE",
    "PROC",
    "FUNCTION",
    "RETURNS",
    "RETURN",
    "DECLARE",
    "EXEC",
    "EXECUTE",
    "PRINT",
    "RAISERROR",
    "THROW",
    "TRY",
    "CATCH",
    "WHILE",
    "BREAK",
    "CONTINUE",
    "GOTO",
    "WAITFOR",
    "DELAY",
    "USE",
    "GO",
    "TRAN",
    "SAVE",
    "IDENTITY",
    "CLUSTERED",
    "NONCLUSTERED",
    "NOLOCK",
    "READUNCOMMITTED",
    "UPDLOCK",
    "HOLDLOCK",
    "ROWLOCK",
    "TABLOCK",
    "NOCOUNT",
    "OFF",
    "OPTION",
    "RECOMPILE",
    "MAXDOP",
    "TRUNCATE",
    "GRANT",
    "REVOKE",
    "DENY",
    "CURSOR",
    "OPEN",
    "CLOSE",
    "DEALLOCATE",
    "FOR",
    "XML",
    "JSON",
    "PATH",
    "AUTO",
    "RAW",
    "ROOT",
    "TABLESAMPLE",
    "DATABASE",
    "SCHEMA",
    "SYNONYM",
    "SEQUENCE",
    "KILL",
    "ISOLATION",
    "LEVEL",
    "SNAPSHOT",
    "SERIALIZABLE",
    "COMMITTED",
    "UNCOMMITTED",
    "REPEATABLE",
    "READ",
    "XACT_ABORT",
    "ANSI_NULLS",
    "QUOTED_IDENTIFIER",
    "STATISTICS",
    "IO",
    "TIME",
    "SHOWPLAN_ALL",
    "OBJECT",
];

const SQLITE_KEYWORDS: &[&str] = &[
    "LIMIT",
    "PRAGMA",
    "ATTACH",
    "DETACH",
    "DATABASE",
    "VACUUM",
    "ANALYZE",
    "EXPLAIN",
    "QUERY",
    "PLAN",
    "AUTOINCREMENT",
    "WITHOUT",
    "ROWID",
    "STRICT",
    "GLOB",
    "REGEXP",
    "MATCH",
    "NOCASE",
    "RTRIM",
    "BINARY",
    "CONFLICT",
    "REPLACE",
    "IGNORE",
    "ABORT",
    "FAIL",
    "INSTEAD",
    "OF",
    "DO",
    "NOTHING",
    "VIRTUAL",
    "REINDEX",
    "INDEXED",
    "DEFERRABLE",
    "INITIALLY",
    "DEFERRED",
    "IMMEDIATE",
    "EXCLUSIVE",
    "GROUPS",
    "EXCLUDE",
    "OTHERS",
    "TIES",
    "NULLS",
    "FIRST",
    "LAST",
    "GENERATED",
    "ALWAYS",
    "STORED",
    "ISNULL",
    "NOTNULL",
    "UPSERT",
    "SAVEPOINT",
    "RELEASE",
    "BEFORE",
    "AFTER",
    "EACH",
    "FOR",
    "MATERIALIZED",
    "RAISE",
];

const MSSQL_FUNCTIONS: &[Builtin] = &[
    f("GETDATE", "GETDATE() → datetime"),
    f("SYSDATETIME", "SYSDATETIME() → datetime2"),
    f("GETUTCDATE", "GETUTCDATE() → datetime"),
    f("SYSDATETIMEOFFSET", "SYSDATETIMEOFFSET() → datetimeoffset"),
    f("DATEADD", "DATEADD(datepart, number, date)"),
    f("DATEDIFF", "DATEDIFF(datepart, startdate, enddate)"),
    f("DATEDIFF_BIG", "DATEDIFF_BIG(datepart, startdate, enddate)"),
    f("DATEPART", "DATEPART(datepart, date)"),
    f("DATENAME", "DATENAME(datepart, date)"),
    f("DATEFROMPARTS", "DATEFROMPARTS(year, month, day)"),
    f("EOMONTH", "EOMONTH(date [, months])"),
    f("YEAR", "YEAR(date)"),
    f("MONTH", "MONTH(date)"),
    f("DAY", "DAY(date)"),
    f("ISDATE", "ISDATE(expression)"),
    f("FORMAT", "FORMAT(value, format [, culture])"),
    f("CONVERT", "CONVERT(data_type, expression [, style])"),
    f("CAST", "CAST(expression AS data_type)"),
    f("TRY_CAST", "TRY_CAST(expression AS data_type)"),
    f("TRY_CONVERT", "TRY_CONVERT(data_type, expression [, style])"),
    f("PARSE", "PARSE(string AS data_type [USING culture])"),
    f("ISNULL", "ISNULL(check_expression, replacement)"),
    f("COALESCE", "COALESCE(expr1, expr2, …)"),
    f("NULLIF", "NULLIF(expr1, expr2)"),
    f("IIF", "IIF(condition, true_value, false_value)"),
    f("CHOOSE", "CHOOSE(index, val1, val2, …)"),
    f("LEN", "LEN(string)"),
    f("DATALENGTH", "DATALENGTH(expression)"),
    f("LEFT", "LEFT(string, count)"),
    f("RIGHT", "RIGHT(string, count)"),
    f("SUBSTRING", "SUBSTRING(string, start, length)"),
    f("CHARINDEX", "CHARINDEX(find, string [, start])"),
    f("PATINDEX", "PATINDEX('%pattern%', string)"),
    f("REPLACE", "REPLACE(string, find, replacement)"),
    f("REPLICATE", "REPLICATE(string, count)"),
    f("LTRIM", "LTRIM(string)"),
    f("RTRIM", "RTRIM(string)"),
    f("TRIM", "TRIM([chars FROM] string)"),
    f("UPPER", "UPPER(string)"),
    f("LOWER", "LOWER(string)"),
    f("CONCAT", "CONCAT(value1, value2, …)"),
    f("CONCAT_WS", "CONCAT_WS(separator, value1, value2, …)"),
    f(
        "STRING_AGG",
        "STRING_AGG(expression, separator) [WITHIN GROUP (ORDER BY …)]",
    ),
    f("STRING_SPLIT", "STRING_SPLIT(string, separator)"),
    f("STUFF", "STUFF(string, start, length, insert)"),
    f("REVERSE", "REVERSE(string)"),
    f("QUOTENAME", "QUOTENAME(string [, quote_char])"),
    f("SPACE", "SPACE(count)"),
    f("STR", "STR(float [, length [, decimals]])"),
    f("NEWID", "NEWID() → uniqueidentifier"),
    f("ROUND", "ROUND(number, length [, function])"),
    f("ABS", "ABS(number)"),
    f("CEILING", "CEILING(number)"),
    f("FLOOR", "FLOOR(number)"),
    f("POWER", "POWER(number, power)"),
    f("SQRT", "SQRT(number)"),
    f("RAND", "RAND([seed])"),
    f("SIGN", "SIGN(number)"),
    f("COUNT", "COUNT(* | expression)"),
    f("COUNT_BIG", "COUNT_BIG(* | expression)"),
    f("SUM", "SUM(expression)"),
    f("AVG", "AVG(expression)"),
    f("MIN", "MIN(expression)"),
    f("MAX", "MAX(expression)"),
    f("STDEV", "STDEV(expression)"),
    f("ROW_NUMBER", "ROW_NUMBER() OVER (…)"),
    f("RANK", "RANK() OVER (…)"),
    f("DENSE_RANK", "DENSE_RANK() OVER (…)"),
    f("NTILE", "NTILE(n) OVER (…)"),
    f("LAG", "LAG(expr [, offset [, default]]) OVER (…)"),
    f("LEAD", "LEAD(expr [, offset [, default]]) OVER (…)"),
    f("FIRST_VALUE", "FIRST_VALUE(expr) OVER (…)"),
    f("LAST_VALUE", "LAST_VALUE(expr) OVER (…)"),
    f("OBJECT_ID", "OBJECT_ID('schema.object' [, 'type'])"),
    f("OBJECT_NAME", "OBJECT_NAME(object_id)"),
    f("DB_NAME", "DB_NAME([database_id])"),
    f("DB_ID", "DB_ID(['name'])"),
    f("SCHEMA_NAME", "SCHEMA_NAME([schema_id])"),
    f("SUSER_SNAME", "SUSER_SNAME()"),
    f("SCOPE_IDENTITY", "SCOPE_IDENTITY()"),
    f("IDENT_CURRENT", "IDENT_CURRENT('table')"),
    f("JSON_VALUE", "JSON_VALUE(json, path)"),
    f("JSON_QUERY", "JSON_QUERY(json [, path])"),
    f("JSON_MODIFY", "JSON_MODIFY(json, path, value)"),
    f("ISJSON", "ISJSON(expression)"),
    f("OPENJSON", "OPENJSON(json [, path]) [WITH (…)]"),
    f("SERVERPROPERTY", "SERVERPROPERTY('property')"),
    f("HASHBYTES", "HASHBYTES('SHA2_256', input)"),
    f("ISNUMERIC", "ISNUMERIC(expression)"),
    f("ERROR_MESSAGE", "ERROR_MESSAGE()"),
    f("ERROR_NUMBER", "ERROR_NUMBER()"),
    f("ERROR_LINE", "ERROR_LINE()"),
    f("GREATEST", "GREATEST(expr1, expr2, …)"),
    f("LEAST", "LEAST(expr1, expr2, …)"),
];

const MSSQL_GLOBALS: &[Builtin] = &[
    f("@@ROWCOUNT", "rows affected by the last statement"),
    f("@@IDENTITY", "last identity value inserted"),
    f("@@SPID", "session id"),
    f("@@VERSION", "server version"),
    f("@@ERROR", "error number of the last statement"),
    f("@@TRANCOUNT", "open transaction count"),
    f("@@SERVERNAME", "server name"),
    f("@@FETCH_STATUS", "last FETCH status"),
];

const SQLITE_FUNCTIONS: &[Builtin] = &[
    f("abs", "abs(X)"),
    f("changes", "changes()"),
    f("char", "char(X1, X2, …)"),
    f("coalesce", "coalesce(X, Y, …)"),
    f("concat", "concat(X, …)"),
    f("concat_ws", "concat_ws(SEP, X, …)"),
    f("format", "format(FORMAT, …)"),
    f("glob", "glob(X, Y)"),
    f("hex", "hex(X)"),
    f("ifnull", "ifnull(X, Y)"),
    f("iif", "iif(X, Y, Z)"),
    f("instr", "instr(X, Y)"),
    f("last_insert_rowid", "last_insert_rowid()"),
    f("length", "length(X)"),
    f("like", "like(X, Y [, Z])"),
    f("lower", "lower(X)"),
    f("ltrim", "ltrim(X [, Y])"),
    f("max", "max(X, …)"),
    f("min", "min(X, …)"),
    f("nullif", "nullif(X, Y)"),
    f("printf", "printf(FORMAT, …)"),
    f("quote", "quote(X)"),
    f("random", "random()"),
    f("randomblob", "randomblob(N)"),
    f("replace", "replace(X, Y, Z)"),
    f("round", "round(X [, Y])"),
    f("rtrim", "rtrim(X [, Y])"),
    f("sign", "sign(X)"),
    f("substr", "substr(X, Y [, Z])"),
    f("substring", "substring(X, Y [, Z])"),
    f("trim", "trim(X [, Y])"),
    f("typeof", "typeof(X)"),
    f("unicode", "unicode(X)"),
    f("unixepoch", "unixepoch(time-value, modifier, …)"),
    f("upper", "upper(X)"),
    f("zeroblob", "zeroblob(N)"),
    f("date", "date(time-value, modifier, …)"),
    f("time", "time(time-value, modifier, …)"),
    f("datetime", "datetime(time-value, modifier, …)"),
    f("julianday", "julianday(time-value, modifier, …)"),
    f("strftime", "strftime(format, time-value, modifier, …)"),
    f("timediff", "timediff(time-value, time-value)"),
    f("avg", "avg(X)"),
    f("count", "count(X | *)"),
    f("group_concat", "group_concat(X [, SEP])"),
    f("string_agg", "string_agg(X, SEP)"),
    f("sum", "sum(X)"),
    f("total", "total(X)"),
    f("row_number", "row_number() OVER (…)"),
    f("rank", "rank() OVER (…)"),
    f("dense_rank", "dense_rank() OVER (…)"),
    f("ntile", "ntile(N) OVER (…)"),
    f("lag", "lag(expr [, offset [, default]]) OVER (…)"),
    f("lead", "lead(expr [, offset [, default]]) OVER (…)"),
    f("first_value", "first_value(expr) OVER (…)"),
    f("last_value", "last_value(expr) OVER (…)"),
    f("nth_value", "nth_value(expr, N) OVER (…)"),
    f("json", "json(X)"),
    f("json_extract", "json_extract(X, P1, …)"),
    f("json_object", "json_object(label, value, …)"),
    f("json_array", "json_array(value, …)"),
    f("json_each", "json_each(X [, P])"),
    f("json_tree", "json_tree(X [, P])"),
    f("json_group_array", "json_group_array(X)"),
    f("json_group_object", "json_group_object(NAME, VALUE)"),
    f("json_valid", "json_valid(X)"),
    f("sqlite_version", "sqlite_version()"),
    f("total_changes", "total_changes()"),
    f("likely", "likely(X)"),
    f("unlikely", "unlikely(X)"),
    f("octet_length", "octet_length(X)"),
    f("cast", "CAST(expr AS type)"),
];

const MSSQL_TYPES: &[&str] = &[
    "int",
    "bigint",
    "smallint",
    "tinyint",
    "bit",
    "decimal",
    "numeric",
    "money",
    "smallmoney",
    "float",
    "real",
    "date",
    "datetime",
    "datetime2",
    "smalldatetime",
    "time",
    "datetimeoffset",
    "char",
    "varchar",
    "nchar",
    "nvarchar",
    "text",
    "ntext",
    "binary",
    "varbinary",
    "image",
    "uniqueidentifier",
    "xml",
    "sql_variant",
    "rowversion",
    "hierarchyid",
    "geography",
    "geometry",
];

const SQLITE_TYPES: &[&str] = &["INTEGER", "REAL", "TEXT", "BLOB", "NUMERIC", "ANY"];

const SQLITE_PRAGMAS: &[&str] = &[
    "table_info",
    "table_xinfo",
    "table_list",
    "index_list",
    "index_info",
    "index_xinfo",
    "foreign_key_list",
    "foreign_keys",
    "foreign_key_check",
    "journal_mode",
    "synchronous",
    "cache_size",
    "page_size",
    "page_count",
    "user_version",
    "application_id",
    "integrity_check",
    "quick_check",
    "database_list",
    "compile_options",
    "busy_timeout",
    "optimize",
    "wal_checkpoint",
    "temp_store",
    "mmap_size",
    "auto_vacuum",
    "encoding",
    "function_list",
    "pragma_list",
    "collation_list",
    "freelist_count",
    "locking_mode",
    "recursive_triggers",
    "case_sensitive_like",
    "defer_foreign_keys",
    "analysis_limit",
];

/// Keywords that start a statement (offered at the start of a statement).
pub const STATEMENT_STARTERS: &[&str] = &[
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "WITH",
    "CREATE",
    "ALTER",
    "DROP",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "DECLARE",
    "EXEC",
    "EXECUTE",
    "USE",
    "SET",
    "PRINT",
    "IF",
    "WHILE",
    "TRUNCATE",
    "MERGE",
    "PRAGMA",
    "ATTACH",
    "DETACH",
    "VACUUM",
    "ANALYZE",
    "EXPLAIN",
    "REPLACE",
    "GO",
    "CALL",
    "COPY",
    "DO",
    "GRANT",
    "REVOKE",
    "SHOW",
    "REFRESH",
    "REINDEX",
    "LOCK",
    "SAVEPOINT",
    "RELEASE",
    "LISTEN",
    "NOTIFY",
];

impl Dialect {
    /// Human name for UI labels.
    pub fn label(self) -> &'static str {
        match self {
            Dialect::Sqlite => "SQLite",
            Dialect::MsSql => "SQL Server",
            Dialect::Postgres => "PostgreSQL",
        }
    }

    /// Short tag for lists of connections.
    pub fn tag(self) -> &'static str {
        match self {
            Dialect::Sqlite => "SQLITE",
            Dialect::MsSql => "MSSQL",
            Dialect::Postgres => "POSTGRES",
        }
    }

    /// The schema unqualified names normally resolve to.
    pub fn default_schema(self) -> &'static str {
        match self {
            Dialect::Sqlite => "main",
            Dialect::MsSql => "dbo",
            Dialect::Postgres => "public",
        }
    }

    /// All keywords of the dialect (upper case, de-duplicated, sorted).
    pub fn keywords(self) -> &'static [&'static str] {
        static SQLITE: OnceLock<Vec<&'static str>> = OnceLock::new();
        static MSSQL: OnceLock<Vec<&'static str>> = OnceLock::new();
        static POSTGRES: OnceLock<Vec<&'static str>> = OnceLock::new();
        let (cell, extra) = match self {
            Dialect::Sqlite => (&SQLITE, SQLITE_KEYWORDS),
            Dialect::MsSql => (&MSSQL, MSSQL_KEYWORDS),
            Dialect::Postgres => (&POSTGRES, postgres::KEYWORDS),
        };
        cell.get_or_init(|| {
            let mut v: Vec<&'static str> = COMMON_KEYWORDS.iter().chain(extra.iter()).copied().collect();
            v.sort_unstable();
            v.dedup();
            v
        })
    }

    /// Is `upper` (an upper-cased word) a keyword of this dialect?
    pub fn is_keyword(self, upper: &str) -> bool {
        static SQLITE: OnceLock<HashSet<&'static str>> = OnceLock::new();
        static MSSQL: OnceLock<HashSet<&'static str>> = OnceLock::new();
        static POSTGRES: OnceLock<HashSet<&'static str>> = OnceLock::new();
        let cell = match self {
            Dialect::Sqlite => &SQLITE,
            Dialect::MsSql => &MSSQL,
            Dialect::Postgres => &POSTGRES,
        };
        cell.get_or_init(|| self.keywords().iter().copied().collect())
            .contains(upper)
    }

    pub fn functions(self) -> &'static [Builtin] {
        match self {
            Dialect::Sqlite => SQLITE_FUNCTIONS,
            Dialect::MsSql => MSSQL_FUNCTIONS,
            Dialect::Postgres => postgres::FUNCTIONS,
        }
    }

    /// Is `word` (any case) a built-in function name?
    pub fn is_function(self, word: &str) -> bool {
        self.functions().iter().any(|b| b.name.eq_ignore_ascii_case(word))
    }

    /// `@@` globals (SQL Server only).
    pub fn globals(self) -> &'static [Builtin] {
        match self {
            Dialect::Sqlite | Dialect::Postgres => &[],
            Dialect::MsSql => MSSQL_GLOBALS,
        }
    }

    pub fn types(self) -> &'static [&'static str] {
        match self {
            Dialect::Sqlite => SQLITE_TYPES,
            Dialect::MsSql => MSSQL_TYPES,
            Dialect::Postgres => postgres::TYPES,
        }
    }

    pub fn is_type(self, word: &str) -> bool {
        self.types().iter().any(|t| t.eq_ignore_ascii_case(word))
    }

    /// `PRAGMA` names (SQLite only).
    pub fn pragmas(self) -> &'static [&'static str] {
        match self {
            Dialect::Sqlite => SQLITE_PRAGMAS,
            Dialect::MsSql | Dialect::Postgres => &[],
        }
    }

    /// Quote an identifier only when it needs it: `[My Table]` / `"My Table"`.
    pub fn quote_ident(self, name: &str) -> String {
        let upper = name.to_ascii_uppercase();
        let plain = match self {
            // PostgreSQL folds bare names to lower case, so `Orders` needs its quotes.
            Dialect::Postgres => {
                name.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '$'))
                    && !name.starts_with(|c: char| c.is_ascii_digit() || c == '$')
                    && !name.is_empty()
                    && !postgres::RESERVED.contains(&upper.as_str())
            }
            _ => is_plain_ident(name),
        };
        if plain && !is_reserved(&upper) {
            return name.to_string();
        }
        match self {
            Dialect::MsSql => format!("[{}]", name.replace(']', "]]")),
            Dialect::Sqlite | Dialect::Postgres => format!("\"{}\"", name.replace('"', "\"\"")),
        }
    }

    /// Does `GO` on its own line separate batches? (SQL Server tools convention.)
    pub fn has_go_batches(self) -> bool {
        matches!(self, Dialect::MsSql)
    }
}

/// Words that can never be a bare identifier (table alias, column name) — they end a
/// table reference and must be quoted when used as names.
const RESERVED: &[&str] = &[
    "ADD",
    "ALL",
    "ALTER",
    "AND",
    "ANY",
    "APPLY",
    "AS",
    "ASC",
    "BEGIN",
    "BETWEEN",
    "BREAK",
    "BY",
    "CASE",
    "CHECK",
    "CLOSE",
    "COLLATE",
    "COLUMN",
    "COMMIT",
    "CONSTRAINT",
    "CONTINUE",
    "CREATE",
    "CROSS",
    "CURSOR",
    "DECLARE",
    "DEFAULT",
    "DELETE",
    "DESC",
    "DISTINCT",
    "DROP",
    "ELSE",
    "END",
    "ESCAPE",
    "EXCEPT",
    "EXEC",
    "EXECUTE",
    "EXISTS",
    "FETCH",
    "FOR",
    "FOREIGN",
    "FROM",
    "FULL",
    "FUNCTION",
    "GLOB",
    "GO",
    "GOTO",
    "GRANT",
    "GROUP",
    "HAVING",
    "IF",
    "IN",
    "INDEX",
    "INNER",
    "INSERT",
    "INTERSECT",
    "INTO",
    "IS",
    "ISNULL",
    "JOIN",
    "KEY",
    "LEFT",
    "LIKE",
    "LIMIT",
    "MERGE",
    "NATURAL",
    "NOT",
    "NOTNULL",
    "NULL",
    "OFFSET",
    "ON",
    "OPTION",
    "OR",
    "ORDER",
    "OUTER",
    "OUTPUT",
    "OVER",
    "PIVOT",
    "PRAGMA",
    "PRIMARY",
    "PROCEDURE",
    "REFERENCES",
    "REGEXP",
    "RETURN",
    "RETURNING",
    "RIGHT",
    "ROLLBACK",
    "SELECT",
    "SET",
    "TABLE",
    "TABLESAMPLE",
    "THEN",
    "TO",
    "TOP",
    "TRAN",
    "TRANSACTION",
    "TRUNCATE",
    "UNION",
    "UNIQUE",
    "UNPIVOT",
    "UPDATE",
    "USE",
    "USING",
    "VALUES",
    "VIEW",
    "WHEN",
    "WHERE",
    "WHILE",
    "WINDOW",
    "WITH",
];

/// Is `upper` (an upper-cased word) reserved — unusable as a bare alias or name?
pub fn is_reserved(upper: &str) -> bool {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| RESERVED.iter().copied().collect()).contains(upper)
}

/// `[A-Za-z_][A-Za-z0-9_$#@]*` (plus non-ASCII letters) — usable without quotes.
pub fn is_plain_ident(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '#' | '@'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keywords_are_sorted_unique_and_dialect_specific() {
        let k = Dialect::MsSql.keywords();
        assert!(k.windows(2).all(|w| w[0] < w[1]));
        assert!(Dialect::MsSql.is_keyword("TOP"));
        assert!(!Dialect::Sqlite.is_keyword("TOP"));
        assert!(Dialect::Sqlite.is_keyword("PRAGMA"));
        assert!(!Dialect::MsSql.is_keyword("PRAGMA"));
        assert!(Dialect::Sqlite.is_keyword("SELECT") && Dialect::MsSql.is_keyword("SELECT"));
    }

    #[test]
    fn quoting_only_when_needed() {
        assert_eq!(Dialect::MsSql.quote_ident("tblBuyer"), "tblBuyer");
        assert_eq!(Dialect::MsSql.quote_ident("Order Lines"), "[Order Lines]");
        assert_eq!(Dialect::MsSql.quote_ident("a]b"), "[a]]b]");
        assert_eq!(
            Dialect::MsSql.quote_ident("order"),
            "[order]",
            "reserved words are quoted"
        );
        assert_eq!(
            Dialect::MsSql.quote_ident("time"),
            "time",
            "non-reserved keywords are not"
        );
        assert_eq!(Dialect::Sqlite.quote_ident("unit price"), "\"unit price\"");
        assert_eq!(Dialect::Sqlite.quote_ident("qty"), "qty");
    }

    #[test]
    fn functions_types_pragmas_per_dialect() {
        assert!(Dialect::MsSql.is_function("getdate"));
        assert!(!Dialect::Sqlite.is_function("getdate"));
        assert!(Dialect::Sqlite.is_function("strftime"));
        assert!(Dialect::MsSql.is_type("NVARCHAR"));
        assert!(Dialect::Sqlite.pragmas().contains(&"table_info"));
        assert!(Dialect::MsSql.pragmas().is_empty());
        assert!(!Dialect::MsSql.globals().is_empty());
    }

    #[test]
    fn postgres_words_and_quoting() {
        let pg = Dialect::Postgres;
        assert!(pg.is_keyword("ILIKE") && !pg.is_keyword("TOP") && !pg.is_keyword("PRAGMA"));
        assert!(pg.is_function("date_trunc") && pg.is_type("jsonb"));
        assert_eq!(pg.quote_ident("order_items"), "order_items");
        assert_eq!(
            pg.quote_ident("OrderItems"),
            "\"OrderItems\"",
            "upper case needs quotes: bare names are folded"
        );
        assert_eq!(pg.quote_ident("user"), "\"user\"");
        assert_eq!(pg.quote_ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(pg.quote_ident("2fa"), "\"2fa\"");
        assert_eq!(pg.quote_ident(""), "\"\"");
        let sigs_name_their_function = pg.functions().iter().all(|b| b.signature.starts_with(b.name));
        assert!(sigs_name_their_function);
    }
}
