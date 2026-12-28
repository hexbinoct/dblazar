//! The database objects the editor knows about, and a case-insensitive index over them.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TableKind {
    Table,
    View,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColumnInfo {
    pub name: String,
    /// Display type, e.g. `int`, `varchar(50)`, `INTEGER`.
    pub data_type: String,
    pub nullable: bool,
    pub pk: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TableInfo {
    /// `dbo`, `public`, `sales` … (`main` for SQLite).
    pub schema: Option<String>,
    pub name: String,
    pub kind: TableKind,
    pub columns: Vec<ColumnInfo>,
}

impl TableInfo {
    pub fn qualified(&self) -> String {
        match &self.schema {
            Some(s) => format!("{s}.{}", self.name),
            None => self.name.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RoutineKind {
    Procedure,
    Function,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoutineInfo {
    pub schema: Option<String>,
    pub name: String,
    pub kind: RoutineKind,
}

/// Everything loaded for one database.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SchemaSnapshot {
    pub tables: Vec<TableInfo>,
    pub routines: Vec<RoutineInfo>,
    /// Other databases on the server (SQL Server), for `USE` completion.
    pub databases: Vec<String>,
}

/// Case-insensitive lookups over a [`SchemaSnapshot`] (SQL Server and SQLite both compare
/// identifiers case-insensitively by default; PostgreSQL folds bare names to lower case).
#[derive(Clone, Debug, Default)]
pub struct SchemaIndex {
    pub snapshot: SchemaSnapshot,
    by_name: HashMap<String, Vec<usize>>,
    by_qualified: HashMap<String, usize>,
    schemas: HashMap<String, String>,
}

fn rank_schema(s: Option<&str>) -> u8 {
    match s {
        Some("dbo" | "main" | "public") | None => 0,
        _ => 1,
    }
}

impl SchemaIndex {
    pub fn new(snapshot: SchemaSnapshot) -> Self {
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_qualified = HashMap::new();
        let mut schemas = HashMap::new();
        for (i, t) in snapshot.tables.iter().enumerate() {
            let key = t.name.to_lowercase();
            by_name.entry(key.clone()).or_default().push(i);
            if let Some(s) = &t.schema {
                by_qualified.insert(format!("{}.{key}", s.to_lowercase()), i);
                schemas.insert(s.to_lowercase(), s.clone());
            }
        }
        for list in by_name.values_mut() {
            list.sort_by_key(|&i| rank_schema(snapshot.tables.get(i).and_then(|t| t.schema.as_deref())));
        }
        SchemaIndex {
            snapshot,
            by_name,
            by_qualified,
            schemas,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.snapshot.tables.is_empty() && self.snapshot.routines.is_empty() && self.snapshot.databases.is_empty()
    }

    pub fn tables(&self) -> &[TableInfo] {
        &self.snapshot.tables
    }

    /// Find a table by (optional schema, name), case-insensitively. Without a schema the
    /// default schema (`dbo`/`main`/`public`) wins when a name exists in several.
    pub fn lookup(&self, schema: Option<&str>, name: &str) -> Option<&TableInfo> {
        let idx = match schema {
            Some(s) => self
                .by_qualified
                .get(&format!("{}.{}", s.to_lowercase(), name.to_lowercase()))
                .copied(),
            None => self.by_name.get(&name.to_lowercase()).and_then(|v| v.first().copied()),
        }?;
        self.snapshot.tables.get(idx)
    }

    /// How many tables share this bare name (across schemas).
    pub fn name_count(&self, name: &str) -> usize {
        self.by_name.get(&name.to_lowercase()).map_or(0, Vec::len)
    }

    /// The schema's original spelling if `name` is a schema.
    pub fn schema_named(&self, name: &str) -> Option<&str> {
        self.schemas.get(&name.to_lowercase()).map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(schema: &str, name: &str) -> TableInfo {
        TableInfo {
            schema: Some(schema.into()),
            name: name.into(),
            kind: TableKind::Table,
            columns: vec![],
        }
    }

    #[test]
    fn case_insensitive_lookup_prefers_default_schema() {
        let idx = SchemaIndex::new(SchemaSnapshot {
            tables: vec![t("sales", "Orders"), t("dbo", "Orders"), t("dbo", "tblBuyer")],
            ..Default::default()
        });
        assert_eq!(idx.lookup(None, "TBLBUYER").map(|t| t.name.as_str()), Some("tblBuyer"));
        assert_eq!(
            idx.lookup(None, "orders").and_then(|t| t.schema.as_deref()),
            Some("dbo")
        );
        assert_eq!(
            idx.lookup(Some("SALES"), "orders").and_then(|t| t.schema.as_deref()),
            Some("sales")
        );
        assert_eq!(idx.name_count("ORDERS"), 2);
        assert_eq!(idx.schema_named("Sales"), Some("sales"));
        assert!(idx.lookup(None, "nope").is_none());
    }
}
