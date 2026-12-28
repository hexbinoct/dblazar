use super::*;
use crate::schema::{ColumnInfo, RoutineInfo, RoutineKind, SchemaSnapshot, TableInfo, TableKind};

fn col(name: &str, ty: &str) -> ColumnInfo {
    ColumnInfo {
        name: name.into(),
        data_type: ty.into(),
        nullable: true,
        pk: false,
    }
}
fn pk(name: &str, ty: &str) -> ColumnInfo {
    ColumnInfo {
        name: name.into(),
        data_type: ty.into(),
        nullable: false,
        pk: true,
    }
}
fn table(schema: &str, name: &str, kind: TableKind, columns: Vec<ColumnInfo>) -> TableInfo {
    TableInfo {
        schema: Some(schema.into()),
        name: name.into(),
        kind,
        columns,
    }
}

fn index() -> SchemaIndex {
    SchemaIndex::new(SchemaSnapshot {
        tables: vec![
            table(
                "dbo",
                "tblBuyer",
                TableKind::Table,
                vec![
                    pk("intBuyerID", "int"),
                    col("strName", "varchar(50)"),
                    col("intTypeID", "int"),
                ],
            ),
            table(
                "dbo",
                "tblBuyerType",
                TableKind::Table,
                vec![pk("intTypeID", "int"), col("strTypeName", "varchar(30)")],
            ),
            table(
                "dbo",
                "tblReceipt",
                TableKind::Table,
                vec![
                    pk("intReceiptID", "int"),
                    col("intBuyerID", "int"),
                    col("dblAmount", "float"),
                ],
            ),
            table("sales", "Order Lines", TableKind::View, vec![col("Line No", "int")]),
        ],
        routines: vec![RoutineInfo {
            schema: Some("dbo".into()),
            name: "usp_GetBuyer".into(),
            kind: RoutineKind::Procedure,
        }],
        databases: vec!["archive".into(), "shop".into(), "master".into()],
    })
}

/// Complete with the caret at `|`.
fn complete_at(src: &str, dialect: Dialect, explicit: bool) -> Option<Completions> {
    let caret = src.find('|')?;
    let text = src.replacen('|', "", 1);
    complete(
        &index(),
        &Request {
            text: &text,
            caret,
            explicit,
            dialect,
        },
    )
}
fn ms(src: &str) -> Option<Completions> {
    complete_at(src, Dialect::MsSql, false)
}
fn labels(c: &Option<Completions>) -> Vec<String> {
    c.as_ref()
        .map(|c| c.items.iter().map(|i| i.label.clone()).collect())
        .unwrap_or_default()
}
fn of_kind(c: &Option<Completions>, k: ItemKind) -> Vec<String> {
    c.as_ref()
        .map(|c| {
            c.items
                .iter()
                .filter(|i| i.kind == k)
                .map(|i| i.label.clone())
                .collect()
        })
        .unwrap_or_default()
}
fn item<'a>(c: &'a Option<Completions>, label: &str) -> Option<&'a Item> {
    c.as_ref()?.items.iter().find(|i| i.label == label)
}
fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

#[test]
fn reported_case_columns_of_tblbuyer_after_where_lowercase() {
    let c = ms("select * from tblbuyer where |");
    assert_eq!(
        sorted(of_kind(&c, ItemKind::Column)),
        sorted(vec!["intBuyerID".into(), "strName".into(), "intTypeID".into()])
    );
    assert!(
        !labels(&c).contains(&"dblAmount".to_string()),
        "only tblBuyer's columns"
    );
    assert_eq!(item(&c, "intBuyerID").map(|i| i.detail.as_str()), Some("pk · int"));
    assert_eq!(c.as_ref().map(|c| c.replace.clone()), Some(29..29));
}

#[test]
fn typing_part_of_a_column_ranks_it_first() {
    let c = ms("select * from tblbuyer where intb|");
    assert_eq!(labels(&c).first().map(String::as_str), Some("intBuyerID"));
    assert_eq!(c.as_ref().map(|c| c.replace.clone()), Some(29..33));
    // word-part match: "name" finds strName
    let c = ms("select * from tblbuyer where name|");
    assert_eq!(labels(&c).first().map(String::as_str), Some("strName"));
}

#[test]
fn select_list_sees_tables_after_the_caret() {
    let c = ms("select i| from tblBuyer");
    assert!(of_kind(&c, ItemKind::Column).contains(&"intBuyerID".to_string()));
}

#[test]
fn join_alias_dot_lists_only_that_alias() {
    let c = ms("select * from tblBuyer p join tblBuyerType t on t.|");
    assert_eq!(
        sorted(labels(&c)),
        sorted(vec!["intTypeID".into(), "strTypeName".into()])
    );
    let c = ms("select p.| from tblBuyer p inner join tblReceipt i on i.intBuyerID = p.intBuyerID");
    assert_eq!(
        sorted(labels(&c)),
        sorted(vec!["intBuyerID".into(), "strName".into(), "intTypeID".into()])
    );
}

#[test]
fn alias_and_table_matching_is_case_insensitive() {
    assert_eq!(labels(&ms("select * from TBLBUYER AS P where p.|")).len(), 3);
    assert_eq!(labels(&ms("select * from tblbuyer where TBLBUYER.|")).len(), 3);
}

#[test]
fn several_tables_tag_owner_and_prefix_shared_names() {
    let c = ms("select * from tblBuyer p left join tblReceipt i on |");
    let shared: Vec<&Item> = c
        .as_ref()
        .map(|c| c.items.iter().filter(|i| i.label == "intBuyerID").collect())
        .unwrap_or_default();
    assert_eq!(shared.len(), 2);
    assert_eq!(
        sorted(shared.iter().map(|i| i.insert.clone()).collect()),
        vec!["i.intBuyerID".to_string(), "p.intBuyerID".into()]
    );
    assert!(item(&c, "dblAmount").is_some_and(|i| i.detail.ends_with("· i") && i.insert == "dblAmount"));
    assert!(of_kind(&c, ItemKind::Alias).contains(&"p".to_string()));
}

#[test]
fn comma_from_lists_and_bracketed_schema_names_resolve() {
    let c = ms("select * from dbo.tblBuyer a, [dbo].[tblReceipt] b where b.|");
    assert_eq!(
        sorted(labels(&c)),
        sorted(vec!["intReceiptID".into(), "intBuyerID".into(), "dblAmount".into()])
    );
}

#[test]
fn table_positions_offer_tables_and_schemas() {
    let c = ms("select * from |");
    assert!(labels(&c).contains(&"tblBuyer".to_string()));
    assert!(of_kind(&c, ItemKind::Schema).contains(&"sales".to_string()));
    assert!(labels(&ms("select * from tblBuyer p join tblP|")).contains(&"tblBuyerType".to_string()));
    assert!(labels(&ms("select * from tblBuyer a, tblI|")).contains(&"tblReceipt".to_string()));
    let c = ms("select * from sales.|");
    assert_eq!(labels(&c), vec!["Order Lines".to_string()]);
    assert_eq!(
        item(&c, "Order Lines").map(|i| i.insert.as_str()),
        Some("[Order Lines]")
    );
}

#[test]
fn select_list_comma_is_a_column_position() {
    let c = ms("select strName, i| from tblBuyer");
    assert!(of_kind(&c, ItemKind::Column).contains(&"intBuyerID".to_string()));
    assert!(of_kind(&c, ItemKind::Table).is_empty());
}

#[test]
fn update_set_and_insert_column_list() {
    assert!(labels(&ms("update tblBuyer set |")).contains(&"strName".to_string()));
    assert!(labels(&ms("insert into tblReceipt (d|")).contains(&"dblAmount".to_string()));
}

#[test]
fn quiet_where_a_suggestion_would_be_wrong() {
    assert!(
        ms("select * from tblBuyer where strName = 'ab|").is_none(),
        "inside a string"
    );
    assert!(ms("select * from tblBuyer -- where |").is_none(), "inside a comment");
    assert!(ms("select * from tblBuyer p|").is_none(), "typing a one-letter alias");
    assert!(
        ms("select * from tblBuyer where strName =|").is_none(),
        "no auto-open without a word"
    );
    assert!(
        ms("select strName,|\nfrom tblBuyer").is_none(),
        "no auto-open after a comma"
    );
    assert!(
        ms("select * from nosuchtable where |").is_none(),
        "unknown table, nothing typed"
    );
}

#[test]
fn after_a_table_keywords_need_two_letters_and_match_by_prefix() {
    let c = ms("select * from tblBuyer wh|");
    assert_eq!(labels(&c).first().map(String::as_str), Some("WHERE"));
    // "or" is offered as a keyword, but only by prefix (no fuzzy 'ORDER' for "od")
    assert!(ms("select * from tblBuyer od|").is_none());
}

#[test]
fn explicit_request_opens_columns_with_nothing_typed() {
    let c = complete_at("select * from tblBuyer where strName =|", Dialect::MsSql, true);
    assert!(of_kind(&c, ItemKind::Column).contains(&"intBuyerID".to_string()));
}

#[test]
fn inside_brackets_inserts_bare_names() {
    let c = ms("select * from tblBuyer where [str|");
    assert_eq!(c.as_ref().map(|c| c.replace.clone()), Some(30..33));
    assert_eq!(item(&c, "strName").map(|i| i.insert.as_str()), Some("strName"));
}

#[test]
fn scope_is_the_current_statement() {
    let want = sorted(vec!["intBuyerID".into(), "strName".into(), "intTypeID".into()]);
    assert_eq!(
        sorted(of_kind(
            &ms("select * from tblReceipt; select * from tblBuyer where |"),
            ItemKind::Column
        )),
        want
    );
    assert_eq!(
        sorted(of_kind(
            &ms("select * from tblReceipt\nGO\nselect * from tblBuyer where |"),
            ItemKind::Column
        )),
        want
    );
    assert_eq!(
        sorted(of_kind(
            &ms("select * from tblReceipt\n\nselect * from tblBuyer where |"),
            ItemKind::Column
        )),
        want
    );
}

#[test]
fn tsql_specials_variables_use_exec_types() {
    let c = ms("declare @buyerId int; select * from tblBuyer where intBuyerID = @b|");
    assert_eq!(labels(&c).first().map(String::as_str), Some("@buyerId"));
    let c = ms("select @@ro|");
    assert_eq!(labels(&c).first().map(String::as_str), Some("@@ROWCOUNT"));
    assert_eq!(
        sorted(labels(&ms("use |"))),
        sorted(vec!["archive".into(), "master".into(), "shop".into()])
    );
    assert_eq!(labels(&ms("exec |")), vec!["usp_GetBuyer".to_string()]);
    assert!(labels(&ms("select cast(x as nv|")).contains(&"nvarchar".to_string()));
    assert!(labels(&ms("select convert(da|")).contains(&"datetime".to_string()));
    assert!(labels(&ms("declare @d dat|")).contains(&"datetime2".to_string()));
}

#[test]
fn functions_and_keywords_are_dialect_specific() {
    let c = ms("select getd|");
    assert_eq!(item(&c, "GETDATE").map(|i| i.insert.as_str()), Some("GETDATE("));
    let lite = complete_at("select strf|", Dialect::Sqlite, false);
    assert!(labels(&lite).contains(&"strftime".to_string()));
    assert!(!labels(&complete_at("select getd|", Dialect::Sqlite, false)).contains(&"GETDATE".to_string()));
    let lite = complete_at("pragma |", Dialect::Sqlite, false);
    assert!(labels(&lite).contains(&"table_info".to_string()));
    assert!(ms("pragma |").is_none(), "PRAGMA is SQLite-only");
    // T-SQL TOP vs SQLite LIMIT
    assert!(labels(&ms("select to|")).contains(&"TOP".to_string()));
    let lite = complete_at("select * from tblBuyer li|", Dialect::Sqlite, false);
    assert!(labels(&lite).contains(&"LIMIT".to_string()));
}

#[test]
fn statement_start_offers_statement_keywords_matching_case() {
    let c = ms("sel|");
    assert_eq!(item(&c, "SELECT").map(|i| i.insert.as_str()), Some("select"));
    let c = ms("SEL|");
    assert_eq!(item(&c, "SELECT").map(|i| i.insert.as_str()), Some("SELECT"));
    let c = ms("select 1;\nup|");
    assert_eq!(labels(&c).first().map(String::as_str), Some("UPDATE"));
}

#[test]
fn function_insert_skips_paren_when_one_follows() {
    let c = ms("select getd|()");
    assert_eq!(item(&c, "GETDATE").map(|i| i.insert.as_str()), Some("GETDATE"));
}

#[test]
fn sqlite_quotes_with_double_quotes() {
    let idx = SchemaIndex::new(SchemaSnapshot {
        tables: vec![TableInfo {
            schema: Some("main".into()),
            name: "order items".into(),
            kind: TableKind::Table,
            columns: vec![col("unit price", "REAL")],
        }],
        ..Default::default()
    });
    let text = "select * from \"order items\" where ";
    let c = complete(
        &idx,
        &Request {
            text,
            caret: text.len(),
            explicit: false,
            dialect: Dialect::Sqlite,
        },
    );
    assert_eq!(
        item(&c, "unit price").map(|i| i.insert.as_str()),
        Some("\"unit price\"")
    );
}

#[test]
fn find_table_refs_reads_aliases_subqueries_hints() {
    let src =
        "select * from dbo.tblBuyer p with (nolock) join (select 1 x) d on 1=1 left join tblReceipt as i where 1=1";
    let toks = tokenize(src, Dialect::MsSql);
    let code: Vec<&Token> = toks.iter().collect();
    let refs = find_table_refs(src, &code);
    assert_eq!(
        refs,
        vec![
            TableRef {
                schema: Some("dbo".into()),
                table: Some("tblBuyer".into()),
                alias: Some("p".into())
            },
            TableRef {
                schema: None,
                table: None,
                alias: Some("d".into())
            },
            TableRef {
                schema: None,
                table: Some("tblReceipt".into()),
                alias: Some("i".into())
            },
        ]
    );
}

#[test]
fn match_score_orders_exact_prefix_part_contains_fuzzy() {
    assert_eq!(match_score("intBuyerID", "intbuyerid", false), Some(100));
    assert_eq!(match_score("intBuyerID", "intb", false), Some(80));
    assert_eq!(match_score("intBuyerID", "buyer", false), Some(60));
    assert_eq!(match_score("intBuyerID", "yer", false), Some(40));
    assert_eq!(match_score("intBuyerID", "ibd", false), Some(20));
    assert_eq!(match_score("intBuyerID", "xyz", false), None);
    assert_eq!(match_score("ORDER", "od", true), None);
}

#[test]
fn never_panics_anywhere_in_odd_text() {
    let idx = index();
    let samples = [
        "",
        "select",
        "select * from [",
        "a.b.c.d.",
        "'",
        "@",
        "@@",
        "é.ñ",
        "select (((",
        "x.[y",
        "--",
        "/*",
    ];
    for s in samples {
        for caret in 0..=s.len() {
            if s.is_char_boundary(caret) {
                for d in [Dialect::MsSql, Dialect::Sqlite, Dialect::Postgres] {
                    let _ = complete(
                        &idx,
                        &Request {
                            text: s,
                            caret,
                            explicit: true,
                            dialect: d,
                        },
                    );
                    let _ = complete(
                        &idx,
                        &Request {
                            text: s,
                            caret,
                            explicit: false,
                            dialect: d,
                        },
                    );
                }
            }
        }
    }
}

#[test]
fn postgres_completion() {
    let idx = SchemaIndex::new(SchemaSnapshot {
        tables: vec![
            table(
                "public",
                "orders",
                TableKind::Table,
                vec![
                    pk("id", "bigint"),
                    col("placedAt", "timestamptz"),
                    col("tags", "text[]"),
                ],
            ),
            table(
                "crm",
                "contacts",
                TableKind::Table,
                vec![pk("id", "uuid"), col("email", "text")],
            ),
        ],
        routines: vec![RoutineInfo {
            schema: Some("public".into()),
            name: "archive_orders".into(),
            kind: RoutineKind::Procedure,
        }],
        databases: vec![],
    });
    let pg = |src: &str| {
        let caret = src.find('|').unwrap_or(src.len());
        let text = src.replacen('|', "", 1);
        complete(
            &idx,
            &Request {
                text: &text,
                caret,
                explicit: false,
                dialect: Dialect::Postgres,
            },
        )
    };
    let insert = |c: &Option<Completions>, l: &str| item(c, l).map(|i| i.insert.clone());

    let c = pg("select * from |");
    assert_eq!(insert(&c, "orders").as_deref(), Some("orders"));
    assert_eq!(
        insert(&c, "contacts").as_deref(),
        Some("crm.contacts"),
        "outside public: schema-qualified"
    );
    assert_eq!(insert(&c, "crm").as_deref(), Some("crm."));

    let c = pg("select * from orders o join crm.contacts c on o.|");
    assert_eq!(labels(&c), vec!["id", "tags", "placedAt"]);
    assert_eq!(
        insert(&c, "placedAt").as_deref(),
        Some("\"placedAt\""),
        "mixed case is quoted"
    );

    let c = pg("select tags::te|");
    assert_eq!(labels(&c).first().map(String::as_str), Some("text"));
    assert!(labels(&pg("select * from orders where date_t|")).contains(&"date_trunc".to_string()));
    assert_eq!(labels(&pg("call |")), vec!["archive_orders"]);
    assert_eq!(
        labels(&pg("select * from only orders o where o.|")),
        vec!["id", "tags", "placedAt"]
    );
    // inside a dollar-quoted body: it's a string, no suggestions
    assert!(pg("do $$ begin sel|").is_none());
}
