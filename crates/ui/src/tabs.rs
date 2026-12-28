//! Query tabs: each owns an editor, its own database session (connection + current
//! database), the running query and its results. Plus the tab bar and results pane UI.

use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Align2, Color32, CornerRadius, RichText, Sense, Stroke, Ui, pos2, vec2};
use uuid::Uuid;

use dblazar_core::Dialect;
use dblazar_db::{Message, MessageKind, QueryOutcome, Session};

use crate::editor::SqlEditor;
use crate::files::Encoding;
use crate::grid::GridView;
use crate::theme::{self, Theme};

pub fn text_hash(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConnStatus {
    Connecting,
    Ready,
    Failed(String),
}

pub struct ConnState {
    pub profile_id: Uuid,
    pub session: Session,
    pub status: ConnStatus,
    pub database: Option<String>,
    pub databases: Vec<String>,
    pub switchable: bool,
    pub server: String,
}

pub struct Running {
    pub id: u64,
    pub started: Instant,
    pub rows: usize,
    pub stopping: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultsTab {
    Set(usize),
    Messages,
}

pub struct Results {
    pub grids: Vec<GridView>,
    pub messages: Vec<Message>,
    pub error: Option<String>,
    pub summary: String,
    pub tab: ResultsTab,
    pub ok: bool,
}

impl Results {
    pub fn from_outcome(o: QueryOutcome, salt: (u64, u64)) -> Results {
        let total: usize = o.result_sets.iter().map(|s| s.row_count()).sum();
        let ms = o.elapsed.as_secs_f64() * 1000.0;
        let time = if ms < 1000.0 {
            format!("{ms:.0} ms")
        } else {
            format!("{:.2} s", ms / 1000.0)
        };
        let mut parts = Vec::new();
        if !o.result_sets.is_empty() {
            if o.result_sets.len() > 1 {
                parts.push(format!("{} result sets", o.result_sets.len()));
            }
            parts.push(format!("{} row{}", fmt_n(total), if total == 1 { "" } else { "s" }));
        }
        if let Some(n) = o.rows_affected {
            parts.push(format!(
                "{} row{} affected",
                fmt_n(n as usize),
                if n == 1 { "" } else { "s" }
            ));
        }
        if parts.is_empty() && o.error.is_none() && !o.canceled {
            parts.push("Commands completed successfully".into());
        }
        if o.truncated {
            parts.push("⚠ cut at max rows".into());
        }
        if o.canceled {
            parts.push("■ stopped".into());
        }
        if o.error.is_some() {
            parts.push("✗ error".into());
        }
        parts.push(time);
        let mut messages = o.messages;
        if messages.is_empty() && o.result_sets.is_empty() && o.error.is_none() {
            messages.push(Message {
                kind: MessageKind::Info,
                text: if o.canceled {
                    "Query stopped.".into()
                } else {
                    "Commands completed successfully.".into()
                },
            });
        }
        let grids: Vec<GridView> = o
            .result_sets
            .into_iter()
            .enumerate()
            .map(|(i, set)| GridView::new(Arc::new(set), egui::Id::unique(("dblazar-grid", salt.0, salt.1, i))))
            .collect();
        let tab = if grids.is_empty() || (o.error.is_some() && grids.is_empty()) {
            ResultsTab::Messages
        } else {
            ResultsTab::Set(0)
        };
        Results {
            grids,
            messages,
            ok: o.error.is_none(),
            error: o.error,
            summary: parts.join(" · "),
            tab,
        }
    }
}

pub fn fmt_n(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub struct QueryTab {
    pub uid: u64,
    /// Default name ("Query 3").
    pub title: String,
    /// Name the user gave the tab (right-click → Rename); wins over the file name.
    pub custom_title: Option<String>,
    pub path: Option<PathBuf>,
    pub encoding: Encoding,
    pub crlf: bool,
    pub saved_hash: u64,
    pub editor: SqlEditor,
    pub conn: Option<ConnState>,
    /// Profile/database to connect to on first use (restored sessions).
    pub wanted_profile: Option<Uuid>,
    pub wanted_database: Option<String>,
    pub running: Option<Running>,
    pub results: Option<Results>,
    /// Editor share of the vertical space.
    pub split: f32,
    /// Script to run once the connection is up.
    pub queued_sql: Option<String>,
    pub runs: u64,
}

impl QueryTab {
    pub fn new(uid: u64, title: String, text: String, dialect: Dialect) -> QueryTab {
        let saved_hash = text_hash(&text);
        QueryTab {
            uid,
            title,
            custom_title: None,
            path: None,
            encoding: Encoding::Utf8,
            crlf: cfg!(windows),
            saved_hash,
            editor: SqlEditor::new(text, dialect, egui::Id::unique(("dblazar-editor", uid))),
            conn: None,
            wanted_profile: None,
            wanted_database: None,
            running: None,
            results: None,
            split: 0.55,
            queued_sql: None,
            runs: 0,
        }
    }

    pub fn dirty(&self) -> bool {
        text_hash(&self.editor.text) != self.saved_hash
    }

    pub fn display_title(&self) -> String {
        if let Some(name) = &self.custom_title {
            return name.clone();
        }
        match &self.path {
            Some(p) => p
                .file_name()
                .map_or_else(|| self.title.clone(), |f| f.to_string_lossy().into_owned()),
            None => self.title.clone(),
        }
    }

    pub fn profile_id(&self) -> Option<Uuid> {
        self.conn.as_ref().map(|c| c.profile_id).or(self.wanted_profile)
    }

    pub fn database(&self) -> Option<String> {
        self.conn
            .as_ref()
            .and_then(|c| c.database.clone())
            .or_else(|| self.wanted_database.clone())
    }

    /// Where (re)connecting this tab leads: its connection and database.
    pub fn connect_target(&self) -> Option<(Uuid, Option<String>)> {
        self.profile_id().map(|p| (p, self.database()))
    }
}

/// What the user did in the tab bar.
pub enum TabBarAction {
    Select(usize),
    Close(usize),
    New,
    /// Inline rename finished. `name: None` = cancelled, `Some("")` = back to the default
    /// name. `refocus`: ended with Enter/Esc (not a click elsewhere), so the editor can take
    /// the keyboard back.
    Renamed {
        index: usize,
        name: Option<String>,
        refocus: bool,
    },
}

/// A tab title being edited in place (right-click → Rename, double-click, F2).
pub struct TabRename {
    pub uid: u64,
    pub text: String,
    /// Focus + select-all happen on the first frame only.
    pub started: bool,
}

impl TabRename {
    pub fn new(tab: &QueryTab) -> TabRename {
        TabRename {
            uid: tab.uid,
            text: tab.display_title(),
            started: false,
        }
    }
}

/// Applies a finished rename to `tab`: trimmed; empty (or the default name) = default name.
pub fn apply_rename(tab: &mut QueryTab, name: &str) {
    let name = name.trim();
    let default = match &tab.path {
        Some(p) => p.file_name().map(|f| f.to_string_lossy().into_owned()),
        None => Some(tab.title.clone()),
    };
    tab.custom_title = (!name.is_empty() && Some(name) != default.as_deref()).then(|| name.to_string());
}

/// Chamfered neon tabs. `tag(i)` gives a tab's connection colour.
pub fn tab_bar(
    ui: &mut Ui,
    tabs: &[QueryTab],
    active: usize,
    rename: &mut Option<TabRename>,
    tag: &dyn Fn(&QueryTab) -> Option<Color32>,
) -> Option<TabBarAction> {
    let t = Theme::current(ui.ctx());
    let mut action = None;
    let h = 30.0;
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    let p = ui.painter_at(bar);
    p.rect_filled(bar, CornerRadius::ZERO, t.bg);
    let font = theme::hud(12.5);
    let mut x = bar.left() + 6.0;
    for (i, tab) in tabs.iter().enumerate() {
        let title = tab.display_title();
        let dirty = tab.dirty();
        let label = if dirty { format!("{title} ●") } else { title.clone() };
        let renaming = rename.as_ref().is_some_and(|r| r.uid == tab.uid);
        let measured = match rename.as_ref() {
            Some(r) if renaming => format!("{}  ", r.text),
            _ => label.clone(),
        };
        let text_w = ui.fonts_mut(|f| f.layout_no_wrap(measured, font.clone(), t.text).size().x);
        let w = (text_w + 46.0).clamp(if renaming { 150.0 } else { 90.0 }, 260.0);
        if x + w > bar.right() - 36.0 {
            break;
        }
        let r = egui::Rect::from_min_size(pos2(x, bar.top() + 4.0), vec2(w, h - 4.0));
        let resp = ui.interact(r, ui.scope_id().with(("tab", tab.uid)), Sense::click());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Tab, true, &title));
        let is_active = i == active;
        let fill = if is_active {
            t.surface
        } else if resp.hovered() {
            t.raised
        } else {
            t.panel
        };
        let stroke = if is_active {
            Stroke::new(1.0, t.accent.gamma_multiply(0.8))
        } else {
            Stroke::new(1.0, t.border_soft)
        };
        theme::chamfer_rect(&p, r, 7.0, fill, stroke);
        if is_active {
            theme::neon_line(
                &p,
                &t,
                pos2(r.left() + 7.0, r.top()),
                pos2(r.right(), r.top()),
                t.accent,
                1.5,
            );
        }
        if let Some(c) = tag(tab) {
            p.line_segment(
                [
                    pos2(r.left() + 2.0, r.bottom() - 1.5),
                    pos2(r.right() - 9.0, r.bottom() - 1.5),
                ],
                Stroke::new(2.0, c),
            );
        }
        if tab.running.is_some() {
            let phase = (ui.input(|i| i.time) * 3.0).sin() as f32 * 0.5 + 0.5;
            p.circle_filled(
                pos2(r.left() + 14.0, r.center().y),
                3.5,
                t.ok.gamma_multiply(0.4 + 0.6 * phase),
            );
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }
        if let Some(st) = rename.as_mut().filter(|_| renaming) {
            let edit_id = ui.scope_id().with(("rename", tab.uid));
            let edit_rect = egui::Rect::from_min_max(
                pos2(r.left() + 18.0, r.top() + 3.0),
                pos2(r.right() - 24.0, r.bottom() - 3.0),
            );
            let edit = ui.put(
                edit_rect,
                egui::TextEdit::singleline(&mut st.text)
                    .id(edit_id)
                    .font(font.clone())
                    .margin(egui::Margin::symmetric(4, 2))
                    .desired_width(edit_rect.width()),
            );
            let _ = edit.clone().accessible_name("Tab name");
            if !st.started {
                st.started = true;
                edit.request_focus();
                let mut state = egui::TextEdit::load_state(ui.ctx(), edit_id).unwrap_or_default();
                let n = st.text.chars().count();
                state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(n),
                )));
                state.store(ui.ctx(), edit_id);
            } else if edit.lost_focus() || !edit.has_focus() {
                let (esc, enter) = ui.input(|i| (i.key_pressed(egui::Key::Escape), i.key_pressed(egui::Key::Enter)));
                action = Some(TabBarAction::Renamed {
                    index: i,
                    name: (!esc).then(|| st.text.clone()),
                    refocus: esc || enter,
                });
            }
        } else {
            let text_clip = p.with_clip_rect(egui::Rect::from_min_max(r.min, pos2(r.right() - 22.0, r.bottom())));
            text_clip.text(
                pos2(r.left() + 22.0, r.center().y),
                Align2::LEFT_CENTER,
                &label,
                font.clone(),
                if is_active { t.text } else { t.text_dim },
            );
        }
        let close = egui::Rect::from_center_size(pos2(r.right() - 13.0, r.center().y), vec2(16.0, 16.0));
        let close_resp = ui.interact(close, ui.scope_id().with(("close", tab.uid)), Sense::click());
        if is_active || resp.hovered() || close_resp.hovered() {
            let c = if close_resp.hovered() { t.danger } else { t.text_faint };
            p.text(close.center(), Align2::CENTER_CENTER, "✕", theme::mono(11.0), c);
        }
        if close_resp.clicked() || resp.middle_clicked() {
            action = Some(TabBarAction::Close(i));
        } else if resp.double_clicked() && !renaming {
            *rename = Some(TabRename::new(tab));
        } else if resp.clicked() && !renaming {
            action = Some(TabBarAction::Select(i));
        }
        let resp = resp.on_hover_text(
            tab.path
                .as_ref()
                .map_or_else(|| title.clone(), |p| p.display().to_string()),
        );
        resp.context_menu(|ui| {
            if ui.add(egui::Button::new("Rename tab…").shortcut_text("F2")).clicked() {
                *rename = Some(TabRename::new(tab));
                ui.close();
            }
            if tab.custom_title.is_some() && ui.button("Reset name").clicked() {
                action = Some(TabBarAction::Renamed {
                    index: i,
                    name: Some(String::new()),
                    refocus: false,
                });
                ui.close();
            }
            ui.separator();
            if ui.add(egui::Button::new("Close tab").shortcut_text("Ctrl+W")).clicked() {
                action = Some(TabBarAction::Close(i));
                ui.close();
            }
        });
        x += w + 3.0;
    }
    let plus = egui::Rect::from_min_size(pos2(x + 2.0, bar.top() + 6.0), vec2(26.0, h - 8.0));
    let plus_resp = ui.interact(plus, ui.scope_id().with("new-tab"), Sense::click());
    theme::chamfer_rect(
        &p,
        plus,
        5.0,
        if plus_resp.hovered() { t.raised } else { t.panel },
        Stroke::new(1.0, t.border),
    );
    p.text(
        plus.center(),
        Align2::CENTER_CENTER,
        "+",
        theme::hud(15.0),
        if plus_resp.hovered() { t.accent } else { t.text_dim },
    );
    if plus_resp.on_hover_text("New query (Ctrl+N)").clicked() {
        action = Some(TabBarAction::New);
    }
    theme::neon_line(
        &p,
        &t,
        pos2(bar.left(), bar.bottom() - 0.5),
        pos2(bar.right(), bar.bottom() - 0.5),
        t.border,
        1.0,
    );
    action
}

/// What the results pane asked the app to do.
pub enum ResultsAction {
    Toast(String),
    ExportCsv(usize),
}

/// The results pane below the editor.
pub fn results_ui(ui: &mut Ui, tab: &mut QueryTab, grid_size: f32) -> Option<ResultsAction> {
    let t = Theme::current(ui.ctx());
    let mut action = None;
    // header strip
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        if let Some(r) = tab.results.as_mut() {
            let n = r.grids.len();
            for i in 0..n {
                let rows = r.grids.get(i).map_or(0, |g| g.set.row_count());
                let label = if n == 1 {
                    format!("RESULT · {}", fmt_n(rows))
                } else {
                    format!("RESULT {} · {}", i + 1, fmt_n(rows))
                };
                if chip(ui, &t, &label, r.tab == ResultsTab::Set(i), t.accent).clicked() {
                    r.tab = ResultsTab::Set(i);
                }
            }
            let errs = r.messages.iter().filter(|m| m.kind == MessageKind::Error).count();
            let color = if errs > 0 { t.danger } else { t.accent2 };
            if chip(
                ui,
                &t,
                &format!("MESSAGES · {}", r.messages.len()),
                r.tab == ResultsTab::Messages,
                color,
            )
            .clicked()
            {
                r.tab = ResultsTab::Messages;
            }
            ui.add_space(8.0);
            let col = if r.ok { t.text_dim } else { t.danger };
            ui.label(RichText::new(&r.summary).color(col).small());
        } else if tab.running.is_none() {
            ui.label(
                RichText::new("No results yet — Ctrl+Enter runs the statement at the caret, F5 runs everything.")
                    .color(t.text_faint)
                    .small(),
            );
        }
        if let Some(run) = &tab.running {
            let secs = run.started.elapsed().as_secs_f64();
            let txt = if run.stopping {
                "Stopping…".to_string()
            } else {
                format!("Running · {:.1} s · {} rows", secs, fmt_n(run.rows))
            };
            ui.label(RichText::new(txt).color(t.ok).small());
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if let Some(r) = &tab.results
                && let ResultsTab::Set(i) = r.tab
                && let Some(g) = r.grids.get(i)
            {
                if ui
                    .small_button("Export CSV")
                    .on_hover_text("Save this result set as a .csv file")
                    .clicked()
                {
                    action = Some(ResultsAction::ExportCsv(i));
                }
                if ui
                    .small_button("Copy all")
                    .on_hover_text("Copy the whole result set (tab-separated, with headers)")
                    .clicked()
                {
                    let text = g.set.to_delimited(None, '\t', true);
                    ui.ctx().copy_text(text);
                    action = Some(ResultsAction::Toast(format!(
                        "Copied {} rows",
                        fmt_n(g.set.row_count())
                    )));
                }
            }
        });
    });
    // running bar
    if tab.running.is_some() {
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 2.0), Sense::hover());
        let phase = (ui.input(|i| i.time) * 0.8).fract() as f32;
        let w = r.width() * 0.25;
        let x = r.left() + (r.width() + w) * phase - w;
        ui.painter().rect_filled(
            egui::Rect::from_min_max(pos2(x.max(r.left()), r.top()), pos2((x + w).min(r.right()), r.bottom())),
            CornerRadius::ZERO,
            t.accent,
        );
    } else {
        ui.add_space(2.0);
    }

    let Some(r) = tab.results.as_mut() else {
        return action;
    };
    match r.tab {
        ResultsTab::Set(i) => {
            if let Some(g) = r.grids.get_mut(i) {
                let out = g.show(ui, grid_size);
                if let Some(n) = out.copied {
                    action = Some(ResultsAction::Toast(format!(
                        "Copied {} cell{}",
                        fmt_n(n),
                        if n == 1 { "" } else { "s" }
                    )));
                }
            }
        }
        ResultsTab::Messages => {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.add_space(4.0);
                for m in &r.messages {
                    let (color, prefix) = match m.kind {
                        MessageKind::Error => (t.danger, "✗ "),
                        MessageKind::RowsAffected => (t.text_dim, ""),
                        MessageKind::Info => (t.text, "› "),
                    };
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("{prefix}{}", m.text))
                                .font(theme::mono(grid_size))
                                .color(color),
                        )
                        .selectable(true),
                    );
                    ui.add_space(2.0);
                }
            });
        }
    }
    action
}

/// A small chamfered toggle chip for the results header.
fn chip(ui: &mut Ui, t: &Theme, label: &str, active: bool, color: Color32) -> egui::Response {
    let font = theme::hud(11.0);
    let w = ui.fonts_mut(|f| f.layout_no_wrap(label.to_string(), font.clone(), t.text).size().x) + 18.0;
    let (r, resp) = ui.allocate_exact_size(vec2(w, 20.0), Sense::click());
    let fill = if active {
        color.gamma_multiply(0.18)
    } else if resp.hovered() {
        t.raised
    } else {
        t.panel
    };
    let stroke = Stroke::new(1.0, if active { color } else { t.border });
    theme::chamfer_rect(ui.painter(), r, 5.0, fill, stroke);
    ui.painter().text(
        r.center(),
        Align2::CENTER_CENTER,
        label,
        font,
        if active { color } else { t.text_dim },
    );
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use dblazar_core::result::{ColumnMeta, ResultSetBuilder};

    #[test]
    fn number_formatting() {
        assert_eq!(fmt_n(0), "0");
        assert_eq!(fmt_n(999), "999");
        assert_eq!(fmt_n(1000), "1,000");
        assert_eq!(fmt_n(1234567), "1,234,567");
    }

    #[test]
    fn summaries_describe_the_outcome() {
        let mut b = ResultSetBuilder::new(vec![ColumnMeta {
            name: "a".into(),
            type_name: String::new(),
            numeric: true,
        }]);
        b.push_display(1).ok();
        let o = QueryOutcome {
            result_sets: vec![b.finish(false)],
            elapsed: Duration::from_millis(12),
            ..Default::default()
        };
        let r = Results::from_outcome(o, (1, 1));
        assert_eq!(r.summary, "1 row · 12 ms");
        assert_eq!(r.tab, ResultsTab::Set(0));

        let o = QueryOutcome {
            rows_affected: Some(3),
            elapsed: Duration::from_millis(2),
            ..Default::default()
        };
        let r = Results::from_outcome(o, (1, 2));
        assert_eq!(r.summary, "3 rows affected · 2 ms");
        assert_eq!(r.tab, ResultsTab::Messages);

        let o = QueryOutcome {
            elapsed: Duration::from_millis(1),
            ..Default::default()
        };
        let r = Results::from_outcome(o, (1, 3));
        assert!(r.summary.starts_with("Commands completed successfully"));
        assert_eq!(r.messages.len(), 1);

        let o = QueryOutcome {
            error: Some("boom".into()),
            elapsed: Duration::from_millis(1),
            ..Default::default()
        };
        let r = Results::from_outcome(o, (1, 4));
        assert!(!r.ok && r.summary.contains("✗ error"));
    }

    #[test]
    fn dirty_tracking() {
        let mut tab = QueryTab::new(1, "Query 1".into(), "select 1".into(), Dialect::Sqlite);
        assert!(!tab.dirty());
        tab.editor.text.push_str(" -- x");
        assert!(tab.dirty());
        tab.saved_hash = text_hash(&tab.editor.text);
        assert!(!tab.dirty());
    }
}
