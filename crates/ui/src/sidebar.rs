//! Schema sidebar: tables and views (expand to columns with types and PK marks), stored
//! procedures, a filter box. Double-click inserts a name; right-click a table for
//! "Select top 100".

use std::collections::HashSet;
use std::sync::Arc;

use egui::{RichText, Ui};

use dblazar_core::Dialect;
use dblazar_core::schema::{SchemaIndex, TableInfo, TableKind};

use crate::theme::{self, Theme};

/// Schema load state for one (connection, database).
pub enum SchemaEntry {
    Loading,
    Ready(Arc<SchemaIndex>),
    Failed(String),
}

#[derive(Default)]
pub struct SidebarState {
    pub filter: String,
    pub expanded: HashSet<String>,
}

pub enum SidebarAction {
    Insert(String),
    SelectTop(String),
    Refresh,
}

/// `SELECT TOP 100 * FROM [dbo].[t]` / `SELECT * FROM "t" LIMIT 100`.
pub fn select_top_sql(t: &TableInfo, dialect: Dialect) -> String {
    let name = qualified_name(t, dialect);
    match dialect {
        Dialect::MsSql => format!("SELECT TOP 100 *\nFROM {name};\n"),
        Dialect::Sqlite | Dialect::Postgres => format!("SELECT *\nFROM {name}\nLIMIT 100;\n"),
    }
}

/// Name to insert for a table: schema-qualified except the default schema.
pub fn qualified_name(t: &TableInfo, dialect: Dialect) -> String {
    let n = dialect.quote_ident(&t.name);
    match t.schema.as_deref() {
        Some("main") | None => n,
        Some(s) => format!("{}.{n}", dialect.quote_ident(s)),
    }
}

pub fn sidebar_ui(
    ui: &mut Ui,
    state: &mut SidebarState,
    title: Option<(&str, Option<&str>)>,
    entry: Option<&SchemaEntry>,
    dialect: Dialect,
) -> Option<SidebarAction> {
    let t = Theme::current(ui.ctx());
    let mut action = None;
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        theme::hud_label(ui, &t, "Schema");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("⟳").on_hover_text("Reload schema").clicked() {
                action = Some(SidebarAction::Refresh);
            }
        });
    });
    match title {
        Some((conn, db)) => {
            ui.label(RichText::new(conn).color(t.accent).strong());
            if let Some(db) = db {
                ui.label(RichText::new(format!("◆ {db}")).color(t.text_dim).small());
            }
        }
        None => {
            ui.label(RichText::new("No connection").color(t.text_faint));
            ui.label(
                RichText::new("Pick one in the tab toolbar.")
                    .color(t.text_faint)
                    .small(),
            );
        }
    }
    ui.add_space(4.0);
    ui.add(
        egui::TextEdit::singleline(&mut state.filter)
            .hint_text("filter tables…")
            .desired_width(f32::INFINITY),
    );
    ui.add_space(2.0);

    let idx = match entry {
        Some(SchemaEntry::Ready(idx)) => idx.clone(),
        Some(SchemaEntry::Loading) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Loading schema…").color(t.text_dim));
            });
            return action;
        }
        Some(SchemaEntry::Failed(e)) => {
            ui.label(RichText::new(e).color(t.danger).small());
            return action;
        }
        None => return action,
    };
    let filter = state.filter.to_lowercase();
    let matches = |s: &str| filter.is_empty() || s.to_lowercase().contains(&filter);
    let tables: Vec<&TableInfo> = idx.tables().iter().filter(|t| matches(&t.name)).collect();
    let (n_tables, n_views) = tables.iter().fold((0, 0), |(a, b), t| {
        if t.kind == TableKind::View {
            (a, b + 1)
        } else {
            (a + 1, b)
        }
    });
    ui.label(
        RichText::new(format!("{n_tables} tables · {n_views} views"))
            .color(t.text_faint)
            .small(),
    );
    ui.separator();

    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        for table in tables {
            let key = table.qualified();
            let open = state.expanded.contains(&key);
            let icon = if table.kind == TableKind::View { "◇" } else { "▦" };
            let schema = table.schema.as_deref().filter(|s| *s != dialect.default_schema());
            let label = match schema {
                Some(s) => format!("{} {icon} {s}.{}", if open { "▾" } else { "▸" }, table.name),
                None => format!("{} {icon} {}", if open { "▾" } else { "▸" }, table.name),
            };
            let resp = ui.add(
                egui::Label::new(RichText::new(label).color(if open { t.accent } else { t.text }))
                    .selectable(false)
                    .truncate()
                    .sense(egui::Sense::click()),
            );
            if resp.clicked() {
                if open {
                    state.expanded.remove(&key);
                } else {
                    state.expanded.insert(key.clone());
                }
            }
            if resp.double_clicked() {
                action = Some(SidebarAction::Insert(qualified_name(table, dialect)));
            }
            resp.context_menu(|ui| {
                if ui.button("Select top 100 rows").clicked() {
                    action = Some(SidebarAction::SelectTop(select_top_sql(table, dialect)));
                    ui.close();
                }
                if ui.button("Insert name").clicked() {
                    action = Some(SidebarAction::Insert(qualified_name(table, dialect)));
                    ui.close();
                }
                if ui.button("Insert column list").clicked() {
                    let cols: Vec<String> = table.columns.iter().map(|c| dialect.quote_ident(&c.name)).collect();
                    action = Some(SidebarAction::Insert(cols.join(", ")));
                    ui.close();
                }
            });
            if open {
                for c in &table.columns {
                    ui.horizontal(|ui| {
                        ui.add_space(18.0);
                        if c.pk {
                            ui.label(RichText::new("PK").color(t.warn).small().strong());
                        }
                        let r = ui.add(
                            egui::Label::new(RichText::new(&c.name).color(if c.pk { t.warn } else { t.text_dim }))
                                .selectable(false)
                                .sense(egui::Sense::click()),
                        );
                        if r.double_clicked() {
                            action = Some(SidebarAction::Insert(dialect.quote_ident(&c.name)));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let ty = if c.nullable {
                                c.data_type.clone()
                            } else {
                                format!("{} ·nn", c.data_type)
                            };
                            ui.label(RichText::new(ty).color(t.text_faint).small());
                        });
                    });
                }
            }
        }
        let procs: Vec<_> = idx.snapshot.routines.iter().filter(|r| matches(&r.name)).collect();
        if !procs.is_empty() {
            ui.add_space(6.0);
            theme::hud_label(ui, &t, &format!("Routines · {}", procs.len()));
            for r in procs {
                let resp = ui.add(
                    egui::Label::new(RichText::new(format!("ƒ {}", r.name)).color(t.text_dim))
                        .selectable(false)
                        .truncate()
                        .sense(egui::Sense::click()),
                );
                if resp.double_clicked() {
                    action = Some(SidebarAction::Insert(dialect.quote_ident(&r.name)));
                }
            }
        }
    });
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(schema: &str, name: &str) -> TableInfo {
        TableInfo {
            schema: Some(schema.into()),
            name: name.into(),
            kind: TableKind::Table,
            columns: vec![],
        }
    }

    #[test]
    fn select_top_per_dialect() {
        assert_eq!(
            select_top_sql(&table("dbo", "tblBuyer"), Dialect::MsSql),
            "SELECT TOP 100 *\nFROM [dbo].tblBuyer;\n".replace("[dbo]", "dbo")
        );
        assert_eq!(
            select_top_sql(&table("main", "order items"), Dialect::Sqlite),
            "SELECT *\nFROM \"order items\"\nLIMIT 100;\n"
        );
        assert_eq!(
            qualified_name(&table("sales", "Order Lines"), Dialect::MsSql),
            "sales.[Order Lines]"
        );
        assert_eq!(
            select_top_sql(&table("public", "OrderLines"), Dialect::Postgres),
            "SELECT *\nFROM public.\"OrderLines\"\nLIMIT 100;\n"
        );
    }
}
