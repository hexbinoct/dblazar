//! Built-in type ids → names and how their text form is shown.

/// How a value's text form goes into the grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Show {
    AsIs,
    /// `t` / `f` → `true` / `false`.
    Bool,
    /// `\x0aff…`, shortened when long.
    Bytes,
}

/// Name of a built-in type (None = ask the server), as `CREATE TABLE` accepts it.
pub(super) fn name(oid: u32) -> Option<&'static str> {
    Some(match oid {
        16 => "boolean",
        17 => "bytea",
        18 => "\"char\"",
        19 => "name",
        20 => "bigint",
        21 => "smallint",
        23 => "integer",
        25 => "text",
        26 => "oid",
        114 => "json",
        142 => "xml",
        700 => "real",
        701 => "double precision",
        790 => "money",
        869 => "inet",
        650 => "cidr",
        1000 => "boolean[]",
        1007 => "integer[]",
        1009 => "text[]",
        1015 => "varchar[]",
        1016 => "bigint[]",
        1042 => "char",
        1043 => "varchar",
        1082 => "date",
        1083 => "time",
        1114 => "timestamp",
        1184 => "timestamptz",
        1186 => "interval",
        1231 => "numeric[]",
        1266 => "timetz",
        1700 => "numeric",
        2205 => "regclass",
        2249 => "record",
        2278 => "void",
        2950 => "uuid",
        2951 => "uuid[]",
        3802 => "jsonb",
        3807 => "jsonb[]",
        _ => return None,
    })
}

/// Right-align and sort by value?
pub(super) fn is_numeric(oid: u32) -> bool {
    matches!(oid, 20 | 21 | 23 | 26 | 700 | 701 | 1700)
}

pub(super) fn show(oid: u32) -> Show {
    match oid {
        16 => Show::Bool,
        17 => Show::Bytes,
        _ => Show::AsIs,
    }
}

/// First 64 bytes of `\x…` text, then the total size (as for SQL Server and SQLite).
pub(super) fn bytes_preview(text: &str) -> String {
    const MAX: usize = 64;
    match text.strip_prefix("\\x") {
        Some(hex) if hex.len() > MAX * 2 => {
            format!("\\x{}… ({} bytes)", hex.get(..MAX * 2).unwrap_or(hex), hex.len() / 2)
        }
        _ => text.to_string(),
    }
}

/// `character varying(50)` → `varchar(50)`, `timestamp with time zone` → `timestamptz`:
/// the short names people type, which also fit the sidebar.
pub(super) fn shorten(t: &str) -> String {
    if let Some(rest) = t.strip_prefix("character varying") {
        return format!("varchar{rest}");
    }
    if let Some(rest) = t
        .strip_prefix("character")
        .filter(|r| r.is_empty() || r.starts_with(['(', '[']))
    {
        return format!("char{rest}");
    }
    for (long, short) in [("timestamp", "timestamptz"), ("time", "timetz")] {
        let Some(rest) = t.strip_prefix(long).filter(|r| r.starts_with(['(', ' '])) else {
            continue;
        };
        if rest.contains(" with time zone") {
            return format!("{short}{}", rest.replace(" with time zone", ""));
        }
        return format!("{long}{}", rest.replace(" without time zone", ""));
    }
    t.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_type_names() {
        for (long, short) in [
            ("character varying(50)", "varchar(50)"),
            ("character varying[]", "varchar[]"),
            ("character(3)", "char(3)"),
            ("timestamp with time zone", "timestamptz"),
            ("timestamp(3) without time zone", "timestamp(3)"),
            ("timestamp with time zone[]", "timestamptz[]"),
            ("time without time zone", "time"),
            ("time(0) with time zone", "timetz(0)"),
            ("timetable", "timetable"),
            ("characteristic", "characteristic"),
            ("numeric(10,2)", "numeric(10,2)"),
        ] {
            assert_eq!(shorten(long), short);
        }
    }

    #[test]
    fn bytea_is_shortened() {
        assert_eq!(bytes_preview("\\x0aff"), "\\x0aff");
        let long = format!("\\x{}", "ab".repeat(100));
        assert!(bytes_preview(&long).ends_with("… (100 bytes)"));
        assert_eq!(bytes_preview("abc\\000"), "abc\\000", "bytea_output = escape");
    }
}
