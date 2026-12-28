//! The connection manager (saved profiles: add / edit / duplicate / delete / test, with or
//! without a remembered password) and the password prompt shown when connecting to a
//! profile whose password is not saved.

use std::collections::HashMap;
use std::time::Instant;

use egui::{Color32, RichText, Ui};
use uuid::Uuid;

use dblazar_db::{
    ConnectTarget, ConnectionProfile, Encrypt, Event, MsSqlAuth, MsSqlSettings, Notify, PgSettings, PgSsl, ProfileKind,
    ProfileStore, Request, SecretStore, Session,
};

use crate::theme::{self, Theme};

/// Accent tags a profile can carry (shown on its tabs).
pub const TAG_COLORS: [[u8; 3]; 8] = [
    [0x00, 0xe5, 0xff],
    [0xff, 0x2b, 0xd6],
    [0x39, 0xff, 0x9c],
    [0xf5, 0xff, 0x3b],
    [0xff, 0x8a, 0x3d],
    [0xb1, 0x8c, 0xff],
    [0xff, 0x3b, 0x6b],
    [0xa0, 0xa8, 0xb8],
];

pub fn tag_color(p: &ConnectionProfile) -> Option<Color32> {
    p.color.map(|[r, g, b]| Color32::from_rgb(r, g, b))
}

/// What the app gives the manager to work with.
pub struct ConnCtx<'a> {
    pub profiles: &'a mut Vec<ConnectionProfile>,
    pub store: &'a ProfileStore,
    pub secrets: &'a dyn SecretStore,
    pub session_passwords: &'a mut HashMap<Uuid, String>,
    pub notify: Notify,
}

struct Draft {
    profile: ConnectionProfile,
    password: String,
    password_dirty: bool,
    is_new: bool,
    has_saved_secret: bool,
}

struct TestRun {
    session: Session,
    started: Instant,
}

#[derive(Default)]
pub struct ConnManager {
    pub open: bool,
    draft: Option<Draft>,
    test: Option<TestRun>,
    /// (ok, message)
    status: Option<(bool, String)>,
    test_databases: Vec<String>,
    confirm_delete: Option<Uuid>,
}

impl ConnManager {
    pub fn open_for(&mut self, profile: Option<&ConnectionProfile>, secrets: &dyn SecretStore) {
        self.open = true;
        if let Some(p) = profile {
            self.edit(p.clone(), secrets);
        }
    }

    fn edit(&mut self, p: ConnectionProfile, secrets: &dyn SecretStore) {
        let has_saved_secret = p.save_password && secrets.get(&p.id).ok().flatten().is_some();
        self.draft = Some(Draft {
            profile: p,
            password: String::new(),
            password_dirty: false,
            is_new: false,
            has_saved_secret,
        });
        self.status = None;
        self.test = None;
        self.test_databases.clear();
        self.confirm_delete = None;
    }

    fn new_draft(&mut self, p: ConnectionProfile) {
        self.draft = Some(Draft {
            profile: p,
            password: String::new(),
            password_dirty: false,
            is_new: true,
            has_saved_secret: false,
        });
        self.status = None;
        self.test = None;
        self.test_databases.clear();
    }

    /// Password to use for the draft: what was typed, else the saved/cached one.
    fn draft_password(d: &Draft, cx: &ConnCtx<'_>) -> Option<String> {
        if d.password_dirty || !d.password.is_empty() {
            return Some(d.password.clone());
        }
        if let Some(p) = cx.session_passwords.get(&d.profile.id) {
            return Some(p.clone());
        }
        if d.profile.save_password {
            return cx.secrets.get(&d.profile.id).ok().flatten();
        }
        None
    }

    fn save(&mut self, cx: &mut ConnCtx<'_>) -> Result<Uuid, String> {
        let Some(d) = self.draft.as_mut() else {
            return Err("nothing to save".into());
        };
        d.profile.name = d.profile.name.trim().to_string();
        let errs = d.profile.validate();
        if !errs.is_empty() {
            return Err(errs.join(" · "));
        }
        let id = d.profile.id;
        if d.profile.needs_password() {
            if d.profile.save_password {
                if d.password_dirty || (!d.has_saved_secret && !d.password.is_empty()) {
                    cx.secrets
                        .set(&id, &d.password)
                        .map_err(|e| format!("Could not store the password in the credential store: {e}"))?;
                    d.has_saved_secret = true;
                }
            } else {
                let _ = cx.secrets.delete(&id);
                d.has_saved_secret = false;
            }
            if !d.password.is_empty() {
                cx.session_passwords.insert(id, d.password.clone());
            }
        } else {
            let _ = cx.secrets.delete(&id);
        }
        match cx.profiles.iter_mut().find(|p| p.id == id) {
            Some(existing) => *existing = d.profile.clone(),
            None => cx.profiles.push(d.profile.clone()),
        }
        cx.store.save(cx.profiles).map_err(|e| e.to_string())?;
        d.is_new = false;
        d.password_dirty = false;
        Ok(id)
    }

    fn poll_test(&mut self, ctx: &egui::Context) {
        let Some(test) = &self.test else { return };
        while let Some(ev) = test.session.try_recv() {
            match ev {
                Event::Connected { database, server } => {
                    self.status = Some((
                        true,
                        format!(
                            "Connected in {:.0} ms · {server}{}",
                            test.started.elapsed().as_secs_f64() * 1000.0,
                            database.map(|d| format!(" · db {d}")).unwrap_or_default()
                        ),
                    ));
                    test.session.send(Request::ListDatabases);
                }
                Event::Databases { list, .. } => {
                    self.test_databases = list;
                    self.test = None;
                    return;
                }
                Event::ConnectFailed(e) => {
                    self.status = Some((false, e));
                    self.test = None;
                    return;
                }
                Event::Error(e) => {
                    self.status = Some((false, e));
                    self.test = None;
                    return;
                }
                _ => {}
            }
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }

    /// Show the manager. Returns a profile id when the user asked to connect with it.
    pub fn show(&mut self, ctx: &egui::Context, cx: &mut ConnCtx<'_>) -> Option<Uuid> {
        if !self.open {
            return None;
        }
        self.poll_test(ctx);
        let t = Theme::current(ctx);
        let mut connect = None;
        let mut open = self.open;
        egui::Window::new("CONNECTIONS")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size(egui::vec2(820.0, 520.0))
            .min_width(640.0)
            .show(ctx, |ui| {
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(240.0);
                        self.list(ui, &t, cx, &mut connect);
                    });
                    ui.separator();
                    ui.vertical(|ui| {
                        ui.set_min_width(360.0);
                        self.form(ui, &t, cx, &mut connect);
                    });
                });
            });
        self.open = open;
        if !self.open {
            self.test = None;
        }
        connect
    }

    fn list(&mut self, ui: &mut Ui, t: &Theme, cx: &mut ConnCtx<'_>, connect: &mut Option<Uuid>) {
        theme::hud_label(ui, t, "Saved connections");
        ui.add_space(2.0);
        egui::ScrollArea::vertical()
            .max_height(360.0)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if cx.profiles.is_empty() {
                    ui.label(RichText::new("None yet — add one below.").color(t.text_faint));
                }
                let selected = self.draft.as_ref().map(|d| d.profile.id);
                let mut pick = None;
                for p in cx.profiles.iter() {
                    let is_sel = selected == Some(p.id);
                    let resp = ui
                        .horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(egui::vec2(4.0, 30.0), egui::Sense::hover());
                            ui.painter()
                                .rect_filled(r, egui::CornerRadius::ZERO, tag_color(p).unwrap_or(t.border));
                            ui.vertical(|ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&p.name)
                                            .color(if is_sel { t.accent } else { t.text })
                                            .strong(),
                                    )
                                    .truncate()
                                    .selectable(false),
                                );
                                let kind = p.dialect().tag();
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!("{kind} · {}", p.target_label()))
                                            .small()
                                            .color(t.text_faint),
                                    )
                                    .truncate()
                                    .selectable(false),
                                );
                            });
                        })
                        .response
                        .interact(egui::Sense::click());
                    if is_sel {
                        ui.painter().rect_stroke(
                            resp.rect.expand(1.0),
                            egui::CornerRadius::same(2),
                            egui::Stroke::new(1.0, t.accent.gamma_multiply(0.6)),
                            egui::StrokeKind::Inside,
                        );
                    }
                    if resp.clicked() {
                        pick = Some(p.clone());
                    }
                    if resp.double_clicked() {
                        *connect = Some(p.id);
                    }
                }
                if let Some(p) = pick {
                    self.edit(p, cx.secrets);
                }
            });
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            if ui.button("+ SQL Server").clicked() {
                let mut p = ConnectionProfile::new_mssql("New SQL Server", "localhost", "sa");
                p.color = Some(TAG_COLORS[cx.profiles.len() % TAG_COLORS.len()]);
                self.new_draft(p);
            }
            if ui.button("+ PostgreSQL").clicked() {
                let mut p = ConnectionProfile::new_postgres("New PostgreSQL", "localhost", "postgres");
                p.color = Some(TAG_COLORS[cx.profiles.len() % TAG_COLORS.len()]);
                self.new_draft(p);
            }
            if ui.button("+ SQLite").clicked() {
                let mut p = ConnectionProfile::new_sqlite("New SQLite", "");
                p.color = Some(TAG_COLORS[cx.profiles.len() % TAG_COLORS.len()]);
                self.new_draft(p);
            }
        });
        ui.horizontal_wrapped(|ui| {
            let has = self.draft.as_ref().is_some_and(|d| !d.is_new);
            if ui.add_enabled(has, egui::Button::new("Duplicate")).clicked()
                && let Some(d) = &self.draft
            {
                let mut p = d.profile.clone();
                p.id = Uuid::new_v4();
                p.name = format!("{} (copy)", p.name);
                p.save_password = false;
                self.new_draft(p);
            }
            let del_id = self.draft.as_ref().filter(|d| !d.is_new).map(|d| d.profile.id);
            let confirming = del_id.is_some() && self.confirm_delete == del_id;
            let label = if confirming { "Click again to delete" } else { "Delete" };
            if ui
                .add_enabled(
                    del_id.is_some(),
                    egui::Button::new(RichText::new(label).color(if confirming { t.danger } else { t.text })),
                )
                .clicked()
                && let Some(id) = del_id
            {
                if confirming {
                    cx.profiles.retain(|p| p.id != id);
                    let _ = cx.secrets.delete(&id);
                    cx.session_passwords.remove(&id);
                    match cx.store.save(cx.profiles) {
                        Ok(()) => self.status = Some((true, "Deleted.".into())),
                        Err(e) => self.status = Some((false, e.to_string())),
                    }
                    self.draft = None;
                    self.confirm_delete = None;
                } else {
                    self.confirm_delete = Some(id);
                }
            }
        });
    }

    fn form(&mut self, ui: &mut Ui, t: &Theme, cx: &mut ConnCtx<'_>, connect: &mut Option<Uuid>) {
        let Some(d) = self.draft.as_mut() else {
            ui.add_space(40.0);
            ui.label(RichText::new("Select a connection to edit it, or add a new one.").color(t.text_dim));
            return;
        };
        theme::hud_label(ui, t, if d.is_new { "New connection" } else { "Edit connection" });
        let mut test_now = false;
        egui::Grid::new("conn-form")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .min_col_width(110.0)
            .show(ui, |ui| {
                ui.label("Name");
                ui.add(egui::TextEdit::singleline(&mut d.profile.name).desired_width(300.0));
                ui.end_row();

                ui.label("Tag colour");
                ui.horizontal(|ui| {
                    for c in TAG_COLORS {
                        let col = Color32::from_rgb(c[0], c[1], c[2]);
                        let (r, resp) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
                        ui.painter()
                            .rect_filled(r.shrink(2.0), egui::CornerRadius::same(2), col);
                        if d.profile.color == Some(c) {
                            ui.painter().rect_stroke(
                                r,
                                egui::CornerRadius::same(2),
                                egui::Stroke::new(1.5, t.text),
                                egui::StrokeKind::Inside,
                            );
                        }
                        if resp.clicked() {
                            d.profile.color = Some(c);
                        }
                    }
                });
                ui.end_row();

                match &mut d.profile.kind {
                    ProfileKind::Sqlite { path, create } => {
                        ui.label("Database file");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(path)
                                    .desired_width(220.0)
                                    .hint_text(if cfg!(windows) {
                                        "C:\\data\\app.db  or  :memory:"
                                    } else {
                                        "/home/me/app.db  or  :memory:"
                                    }),
                            );
                            if ui.button("Browse…").clicked()
                                && let Some(f) = rfd::FileDialog::new()
                                    .add_filter("SQLite", &["db", "sqlite", "sqlite3", "db3"])
                                    .add_filter("All files", &["*"])
                                    .pick_file()
                            {
                                *path = f.to_string_lossy().into_owned();
                            }
                            if ui.button("New…").clicked()
                                && let Some(f) = rfd::FileDialog::new()
                                    .add_filter("SQLite", &["db", "sqlite"])
                                    .set_file_name("new.db")
                                    .save_file()
                            {
                                *path = f.to_string_lossy().into_owned();
                                *create = true;
                            }
                        });
                        ui.end_row();
                        ui.label("");
                        ui.checkbox(create, "Create the file if it does not exist");
                        ui.end_row();
                    }
                    ProfileKind::MsSql(s) => {
                        mssql_fields(
                            ui,
                            t,
                            s,
                            &mut d.password,
                            &mut d.password_dirty,
                            d.has_saved_secret,
                            &mut d.profile.save_password,
                            cx.secrets.saved_in(),
                            &self.test_databases,
                        );
                    }
                    ProfileKind::Postgres(s) => {
                        postgres_fields(
                            ui,
                            t,
                            s,
                            &mut d.password,
                            &mut d.password_dirty,
                            d.has_saved_secret,
                            &mut d.profile.save_password,
                            cx.secrets.saved_in(),
                            &self.test_databases,
                        );
                    }
                }
            });
        if let ProfileKind::MsSql(_) = d.profile.kind {
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Server: host\\instance (needs the SQL Browser service) or host,port. Don't use the admin (DAC) port — it accepts one connection only.",
                )
                .small()
                .color(t.text_faint),
            );
        }
        let errs = d.profile.validate();
        if !errs.is_empty() {
            ui.label(RichText::new(errs.join(" · ")).small().color(t.warn));
        }
        ui.add_space(8.0);
        let mut save_clicked = false;
        let mut save_connect = false;
        ui.horizontal(|ui| {
            let testing = self.test.is_some();
            if ui
                .add_enabled(
                    !testing && errs.is_empty(),
                    egui::Button::new(if testing { "Testing…" } else { "Test" }),
                )
                .clicked()
            {
                test_now = true;
            }
            if ui.add_enabled(errs.is_empty(), egui::Button::new("Save")).clicked() {
                save_clicked = true;
            }
            let primary = egui::Button::new(RichText::new("Save & Connect").color(t.on_accent)).fill(t.accent);
            if ui.add_enabled(errs.is_empty(), primary).clicked() {
                save_connect = true;
            }
        });
        if let Some((ok, msg)) = &self.status {
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!("{} {msg}", if *ok { "✓" } else { "✗" })).color(if *ok {
                    t.ok
                } else {
                    t.danger
                }),
            );
        }

        if test_now && let Some(d) = &self.draft {
            let password = Self::draft_password(d, cx);
            if d.profile.needs_password() && password.is_none() {
                self.status = Some((false, "Enter the password to test.".into()));
            } else {
                self.status = Some((true, "Connecting…".into()));
                let session = Session::open(
                    ConnectTarget {
                        profile: d.profile.clone(),
                        password,
                        database: None,
                    },
                    cx.notify.clone(),
                );
                self.test = Some(TestRun {
                    session,
                    started: Instant::now(),
                });
            }
        }
        if save_clicked || save_connect {
            match self.save(cx) {
                Ok(id) => {
                    self.status = Some((true, "Saved.".into()));
                    if save_connect {
                        *connect = Some(id);
                        self.open = false;
                    }
                }
                Err(e) => self.status = Some((false, e)),
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn mssql_fields(
    ui: &mut Ui,
    t: &Theme,
    s: &mut MsSqlSettings,
    password: &mut String,
    password_dirty: &mut bool,
    has_saved_secret: bool,
    save_password: &mut bool,
    saved_in: Option<&str>,
    databases: &[String],
) {
    ui.label("Server");
    ui.add(
        egui::TextEdit::singleline(&mut s.server)
            .desired_width(300.0)
            .hint_text("localhost\\SQLEXPRESS  or  db.host,1433"),
    );
    ui.end_row();

    ui.label("Port");
    ui.horizontal(|ui| {
        let mut port = s.port.map(|p| p.to_string()).unwrap_or_default();
        if ui
            .add(
                egui::TextEdit::singleline(&mut port)
                    .desired_width(70.0)
                    .hint_text("auto"),
            )
            .changed()
        {
            s.port = port.trim().parse().ok();
        }
        ui.label(
            RichText::new("blank = default / instance lookup")
                .small()
                .color(t.text_faint),
        );
    });
    ui.end_row();

    ui.label("Authentication");
    ui.horizontal(|ui| {
        let is_sql = matches!(s.auth, MsSqlAuth::SqlLogin { .. });
        if ui.radio(is_sql, "SQL Server login").clicked() && !is_sql {
            s.auth = MsSqlAuth::SqlLogin { user: "sa".into() };
        }
        // Integrated login needs Windows; still shown for a profile that already uses it.
        if (cfg!(windows) || !is_sql) && ui.radio(!is_sql, "Windows").clicked() {
            s.auth = MsSqlAuth::Windows;
        }
    });
    ui.end_row();

    if let MsSqlAuth::SqlLogin { user } = &mut s.auth {
        login_fields(
            ui,
            t,
            user,
            password,
            password_dirty,
            has_saved_secret,
            save_password,
            saved_in,
        );
    }

    database_field(ui, &mut s.database, "login default", databases);

    ui.label("Encryption");
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt("encrypt")
            .selected_text(s.encrypt.label())
            .width(130.0)
            .show_ui(ui, |ui| {
                for e in Encrypt::ALL {
                    ui.selectable_value(&mut s.encrypt, e, e.label());
                }
            });
        ui.checkbox(&mut s.trust_cert, "Trust server certificate");
    });
    ui.end_row();
}

#[allow(clippy::too_many_arguments)]
fn postgres_fields(
    ui: &mut Ui,
    t: &Theme,
    s: &mut PgSettings,
    password: &mut String,
    password_dirty: &mut bool,
    has_saved_secret: bool,
    save_password: &mut bool,
    saved_in: Option<&str>,
    databases: &[String],
) {
    ui.label("Host");
    let host = ui.add(
        egui::TextEdit::singleline(&mut s.host)
            .desired_width(300.0)
            .hint_text("localhost  or  paste a postgres:// URL"),
    );
    if host.changed()
        && let Some((from_url, pw)) = PgSettings::from_url(&s.host)
    {
        *s = from_url;
        if let Some(pw) = pw {
            *password = pw;
            *password_dirty = true;
        }
    }
    ui.end_row();

    ui.label("Port");
    let mut port = s.port.map(|p| p.to_string()).unwrap_or_default();
    let edit = egui::TextEdit::singleline(&mut port)
        .desired_width(70.0)
        .hint_text(dblazar_db::profile::PG_DEFAULT_PORT.to_string());
    if ui.add(edit).changed() {
        s.port = port.trim().parse().ok();
    }
    ui.end_row();

    login_fields(
        ui,
        t,
        &mut s.user,
        password,
        password_dirty,
        has_saved_secret,
        save_password,
        saved_in,
    );
    database_field(ui, &mut s.database, "same as user", databases);

    ui.label("SSL");
    egui::ComboBox::from_id_salt("pg-ssl")
        .selected_text(s.ssl.label())
        .width(200.0)
        .show_ui(ui, |ui| {
            for m in PgSsl::ALL {
                ui.selectable_value(&mut s.ssl, m, m.label());
            }
        });
    ui.end_row();
}

/// User, password and "Save password" rows.
#[allow(clippy::too_many_arguments)]
fn login_fields(
    ui: &mut Ui,
    t: &Theme,
    user: &mut String,
    password: &mut String,
    password_dirty: &mut bool,
    has_saved_secret: bool,
    save_password: &mut bool,
    saved_in: Option<&str>,
) {
    ui.label("User");
    ui.add(egui::TextEdit::singleline(user).desired_width(200.0));
    ui.end_row();

    ui.label("Password");
    let hint = if has_saved_secret {
        "saved — leave blank to keep"
    } else {
        ""
    };
    if ui
        .add(
            egui::TextEdit::singleline(password)
                .password(true)
                .desired_width(200.0)
                .hint_text(hint),
        )
        .changed()
    {
        *password_dirty = true;
    }
    ui.end_row();

    ui.label("");
    ui.vertical(|ui| {
        ui.checkbox(save_password, "Save password");
        ui.label(
            RichText::new(match (*save_password, saved_in) {
                (true, Some(place)) => format!("Stored in {place}, not in DBlazar's files."),
                (true, None) => "No system keyring found: remembered only until DBlazar closes.".into(),
                (false, _) => "Asked once per run, kept in memory only.".into(),
            })
            .small()
            .color(t.text_faint),
        );
    });
    ui.end_row();
}

/// Initial database, with a picker once "Test" has listed them.
fn database_field(ui: &mut Ui, database: &mut String, hint: &str, databases: &[String]) {
    ui.label("Database");
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(database)
                .desired_width(160.0)
                .hint_text(hint),
        );
        if !databases.is_empty() {
            egui::ComboBox::from_id_salt("db-pick")
                .selected_text("pick")
                .width(90.0)
                .show_ui(ui, |ui| {
                    for db in databases {
                        if ui.selectable_label(database == db, db).clicked() {
                            *database = db.clone();
                        }
                    }
                });
        }
    });
    ui.end_row();
}

/// Modal asking for a password when connecting.
pub struct PasswordPrompt {
    pub profile_id: Uuid,
    pub label: String,
    password: String,
    remember: bool,
    /// Where a remembered password goes; None offers no "Save password".
    saved_in: Option<&'static str>,
    focus: bool,
}

pub enum PromptOutcome {
    Pending,
    Cancel,
    Ok { password: String, remember: bool },
}

impl PasswordPrompt {
    pub fn new(p: &ConnectionProfile, saved_in: Option<&'static str>) -> Self {
        let user = p.login_user().unwrap_or("");
        PasswordPrompt {
            profile_id: p.id,
            label: format!("{user}@{}", p.target_label()),
            password: String::new(),
            remember: false,
            saved_in,
            focus: true,
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> PromptOutcome {
        let t = Theme::current(ctx);
        let mut outcome = PromptOutcome::Pending;
        let modal = egui::Modal::new(egui::Id::unique("dblazar-password")).show(ctx, |ui| {
            ui.set_width(340.0);
            theme::hud_label(ui, &t, "Password required");
            ui.label(RichText::new(&self.label).color(t.text_dim));
            ui.add_space(6.0);
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.password)
                    .password(true)
                    .desired_width(f32::INFINITY),
            );
            if self.focus {
                r.request_focus();
                self.focus = false;
            }
            if let Some(place) = self.saved_in {
                ui.checkbox(&mut self.remember, format!("Save password ({place})"));
            }
            ui.add_space(6.0);
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.horizontal(|ui| {
                let ok = ui
                    .add(egui::Button::new(RichText::new("Connect").color(t.on_accent)).fill(t.accent))
                    .clicked();
                if ok || enter {
                    outcome = PromptOutcome::Ok {
                        password: std::mem::take(&mut self.password),
                        remember: self.remember,
                    };
                }
                if ui.button("Cancel").clicked() {
                    outcome = PromptOutcome::Cancel;
                }
            });
        });
        if modal.should_close() && matches!(outcome, PromptOutcome::Pending) {
            outcome = PromptOutcome::Cancel;
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dblazar_db::MemorySecrets;

    fn ctx_parts() -> (
        Vec<ConnectionProfile>,
        ProfileStore,
        MemorySecrets,
        HashMap<Uuid, String>,
        std::path::PathBuf,
    ) {
        let dir = std::env::temp_dir().join(format!("dblazar-conn-{}", Uuid::new_v4()));
        (
            Vec::new(),
            ProfileStore::new(dir.join("connections.json")),
            MemorySecrets::default(),
            HashMap::new(),
            dir,
        )
    }

    #[test]
    fn save_with_and_without_password() {
        let (mut profiles, store, secrets, mut pw, dir) = ctx_parts();
        let mut m = ConnManager::default();
        let mut p = ConnectionProfile::new_mssql("dev", "localhost\\SQLDEV", "sa");
        p.save_password = true;
        m.new_draft(p.clone());
        if let Some(d) = m.draft.as_mut() {
            d.password = "s3cret".into();
            d.password_dirty = true;
        }
        let mut cx = ConnCtx {
            profiles: &mut profiles,
            store: &store,
            secrets: &secrets,
            session_passwords: &mut pw,
            notify: std::sync::Arc::new(|| {}),
        };
        assert!(m.save(&mut cx).is_ok());
        assert_eq!(
            secrets.get(&p.id),
            Ok(Some("s3cret".into())),
            "saved to the credential store"
        );
        assert_eq!(store.load().map(|v| v.len()).ok(), Some(1));

        // Untick "save password": the stored secret is removed, the session copy stays.
        if let Some(d) = m.draft.as_mut() {
            d.profile.save_password = false;
        }
        assert!(m.save(&mut cx).is_ok());
        assert_eq!(secrets.get(&p.id), Ok(None));
        assert_eq!(cx.session_passwords.get(&p.id).map(String::as_str), Some("s3cret"));

        // Editing an existing profile updates it in place.
        if let Some(d) = m.draft.as_mut() {
            d.profile.name = "dev renamed".into();
        }
        assert!(m.save(&mut cx).is_ok());
        assert_eq!(
            store
                .load()
                .ok()
                .map(|v| v.iter().map(|p| p.name.clone()).collect::<Vec<_>>()),
            Some(vec!["dev renamed".into()])
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_profiles_are_not_saved() {
        let (mut profiles, store, secrets, mut pw, dir) = ctx_parts();
        let mut m = ConnManager::default();
        m.new_draft(ConnectionProfile::new_sqlite("x", ""));
        let mut cx = ConnCtx {
            profiles: &mut profiles,
            store: &store,
            secrets: &secrets,
            session_passwords: &mut pw,
            notify: std::sync::Arc::new(|| {}),
        };
        assert!(m.save(&mut cx).is_err_and(|e| e.contains("database file")));
        assert!(cx.profiles.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
