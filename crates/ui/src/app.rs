//! The application: wires profiles, sessions, tabs, the sidebar, dialogs and persistence
//! together and lays out the window.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Align2, CornerRadius, Key, KeyboardShortcut, Modifiers, RichText, Stroke, Ui, UiBuilder, pos2, vec2};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use dblazar_core::Dialect;
use dblazar_core::schema::SchemaIndex;
use dblazar_db::{ConnectTarget, ConnectionProfile, Event, Notify, ProfileStore, Request, SecretStore, Session};

use crate::backup::{BackupDialog, Mode, Outcome};
use crate::connections::{ConnCtx, ConnManager, PasswordPrompt, PromptOutcome, tag_color};
use crate::editor::RunRequest;
use crate::files::{self, Encoding};
use crate::settings::{self, Settings};
use crate::sidebar::{SchemaEntry, SidebarAction, SidebarState, sidebar_ui};
use crate::tabs::{
    self, ConnState, ConnStatus, QueryTab, Results, ResultsAction, Running, TabBarAction, TabRename, text_hash,
};
use crate::theme::{self, Theme};

/// Where DBlazar keeps its files.
#[derive(Clone, Debug)]
pub struct AppPaths {
    pub data_dir: PathBuf,
}

impl AppPaths {
    pub fn connections(&self) -> PathBuf {
        self.data_dir.join("connections.json")
    }
    pub fn settings(&self) -> PathBuf {
        self.data_dir.join("settings.json")
    }
    pub fn session(&self) -> PathBuf {
        self.data_dir.join("session.json")
    }
}

#[derive(Serialize, Deserialize, Default, PartialEq)]
struct SavedTab {
    title: String,
    /// Name given with "Rename tab".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    custom_title: Option<String>,
    path: Option<PathBuf>,
    /// Kept when the tab has unsaved changes (or no file).
    text: Option<String>,
    profile: Option<Uuid>,
    database: Option<String>,
    #[serde(default)]
    encoding: Encoding,
    #[serde(default)]
    crlf: bool,
}

#[derive(Serialize, Deserialize, Default, PartialEq)]
struct SavedSession {
    tabs: Vec<SavedTab>,
    active: usize,
}

struct MetaConn {
    session: Session,
    ready: bool,
    pending: Vec<String>,
}

struct PendingConnect {
    tab_uid: u64,
    profile: Uuid,
    database: Option<String>,
}

struct Toast {
    text: String,
    error: bool,
    until: f64,
}

enum PasswordLookup {
    NotNeeded,
    Have(String),
    Ask,
}

pub struct DBlazarApp {
    paths: AppPaths,
    settings: Settings,
    applied: Option<(String, u32)>,
    profiles: Vec<ConnectionProfile>,
    store: ProfileStore,
    secrets: Box<dyn SecretStore>,
    session_passwords: HashMap<Uuid, String>,
    tabs: Vec<QueryTab>,
    active: usize,
    next_uid: u64,
    query_counter: u64,
    schemas: HashMap<(Uuid, String), SchemaEntry>,
    meta: HashMap<Uuid, MetaConn>,
    sidebar: SidebarState,
    conn_mgr: ConnManager,
    backup: Option<BackupDialog>,
    prompt: Option<(PasswordPrompt, PendingConnect)>,
    confirm_close: Option<u64>,
    /// Tab title being edited in the tab bar.
    tab_rename: Option<TabRename>,
    settings_open: bool,
    shortcuts_open: bool,
    toasts: Vec<Toast>,
    notify: Notify,
    last_session_save: Instant,
    last_session: Option<SavedSession>,
    title: String,
    /// Fonts installed in `new` take effect from the next frame; draw nothing until then.
    fonts_ready: bool,
}

impl DBlazarApp {
    pub fn new(ctx: &egui::Context, paths: AppPaths, secrets: Box<dyn SecretStore>) -> Self {
        crate::fonts::install(ctx);
        let settings = Settings::load(&paths.settings());
        let store = ProfileStore::new(paths.connections());
        let mut startup_errors = Vec::new();
        let profiles = store.load().unwrap_or_else(|e| {
            startup_errors.push(format!("Could not read saved connections: {e}"));
            Vec::new()
        });
        let ctx2 = ctx.clone();
        let notify: Notify = Arc::new(move || ctx2.request_repaint());
        let mut app = DBlazarApp {
            paths,
            settings,
            applied: None,
            profiles,
            store,
            secrets,
            session_passwords: HashMap::new(),
            tabs: Vec::new(),
            active: 0,
            next_uid: 1,
            query_counter: 0,
            schemas: HashMap::new(),
            meta: HashMap::new(),
            sidebar: SidebarState::default(),
            conn_mgr: ConnManager::default(),
            backup: None,
            prompt: None,
            confirm_close: None,
            tab_rename: None,
            settings_open: false,
            shortcuts_open: false,
            toasts: Vec::new(),
            notify,
            last_session_save: Instant::now(),
            last_session: None,
            title: String::new(),
            fonts_ready: false,
        };
        if app.settings.restore_session {
            app.restore_session();
        }
        if app.tabs.is_empty() {
            app.new_tab(None, welcome_text(app.profiles.is_empty()));
        }
        for e in startup_errors {
            app.toast(e, true);
        }
        if app.profiles.is_empty() {
            app.conn_mgr.open = true;
        }
        app
    }

    // ------------------------------------------------------------ helpers

    fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.toasts.push(Toast {
            text: text.into(),
            error,
            until: f64::NAN,
        });
    }

    fn profile(&self, id: Uuid) -> Option<&ConnectionProfile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    fn tab_index(&self, uid: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.uid == uid)
    }

    fn new_tab(&mut self, path: Option<PathBuf>, text: String) -> usize {
        self.query_counter += 1;
        let uid = self.next_uid;
        self.next_uid += 1;
        let dialect = self.tabs.get(self.active).map_or(Dialect::MsSql, |t| t.editor.dialect);
        let mut tab = QueryTab::new(uid, format!("Query {}", self.query_counter), text, dialect);
        tab.path = path;
        // A new query uses the current tab's connection and database (like SSMS).
        if let Some(cur) = self.tabs.get(self.active) {
            tab.wanted_profile = cur.profile_id();
            tab.wanted_database = cur.database();
        }
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        if let Some(t) = self.tabs.last_mut() {
            t.editor.request_focus();
        }
        self.ensure_connected(self.active);
        self.active
    }

    // ------------------------------------------------------------ connections

    fn password_for(&mut self, p: &ConnectionProfile) -> PasswordLookup {
        if !p.needs_password() {
            return PasswordLookup::NotNeeded;
        }
        if let Some(pw) = self.session_passwords.get(&p.id) {
            return PasswordLookup::Have(pw.clone());
        }
        if p.save_password
            && let Ok(Some(pw)) = self.secrets.get(&p.id)
        {
            self.session_passwords.insert(p.id, pw.clone());
            return PasswordLookup::Have(pw);
        }
        PasswordLookup::Ask
    }

    /// Connect tab `idx` to a profile (asking for the password if needed).
    fn connect_tab(&mut self, idx: usize, profile_id: Uuid, database: Option<String>) {
        let Some(p) = self.profile(profile_id).cloned() else {
            self.toast("That connection no longer exists", true);
            return;
        };
        let Some(uid) = self.tabs.get(idx).map(|t| t.uid) else {
            return;
        };
        let password = match self.password_for(&p) {
            PasswordLookup::NotNeeded => None,
            PasswordLookup::Have(pw) => Some(pw),
            PasswordLookup::Ask => {
                self.prompt = Some((
                    PasswordPrompt::new(&p, self.secrets.saved_in()),
                    PendingConnect {
                        tab_uid: uid,
                        profile: profile_id,
                        database,
                    },
                ));
                return;
            }
        };
        self.open_session(idx, &p, password, database);
    }

    fn open_session(&mut self, idx: usize, p: &ConnectionProfile, password: Option<String>, database: Option<String>) {
        let notify = self.notify.clone();
        let Some(tab) = self.tabs.get_mut(idx) else { return };
        let session = Session::open(
            ConnectTarget {
                profile: p.clone(),
                password: password.clone(),
                database: database.clone(),
            },
            notify,
        );
        tab.editor.dialect = p.dialect();
        tab.conn = Some(ConnState {
            profile_id: p.id,
            session,
            status: ConnStatus::Connecting,
            database,
            databases: Vec::new(),
            switchable: false,
            server: String::new(),
        });
        tab.wanted_profile = None;
        tab.wanted_database = None;
        self.start_meta(p, password);
    }

    /// Open the connection that loads schemas for this profile, unless there is one.
    fn start_meta(&mut self, p: &ConnectionProfile, password: Option<String>) {
        let notify = self.notify.clone();
        self.meta.entry(p.id).or_insert_with(|| {
            let session = Session::open(
                ConnectTarget {
                    profile: p.clone(),
                    password,
                    database: None,
                },
                notify,
            );
            MetaConn {
                session,
                ready: false,
                pending: Vec::new(),
            }
        });
    }

    /// Connect a tab that has a remembered profile but no live session yet.
    fn ensure_connected(&mut self, idx: usize) {
        let Some(tab) = self.tabs.get(idx) else { return };
        if tab.conn.is_some() {
            return;
        }
        if let Some(pid) = tab.wanted_profile {
            let db = tab.wanted_database.clone();
            if let Some(p) = self.profile(pid).cloned() {
                // Only connect silently when no password prompt is needed.
                if !matches!(self.password_for(&p), PasswordLookup::Ask) {
                    self.connect_tab(idx, pid, db);
                }
            }
        }
    }

    /// Load a schema unless it is loaded or loading. A failed one is tried again.
    fn ensure_schema(&mut self, profile: Uuid, db: &str) {
        let key = (profile, db.to_string());
        if matches!(
            self.schemas.get(&key),
            Some(SchemaEntry::Loading | SchemaEntry::Ready(_))
        ) {
            return;
        }
        // The schema connection is dropped when it cannot connect; without a new one the
        // sidebar would say "Loading schema…" for ever.
        if !self.meta.contains_key(&profile) {
            let Some(p) = self.profile(profile).cloned() else {
                return;
            };
            let password = match self.password_for(&p) {
                PasswordLookup::NotNeeded => None,
                PasswordLookup::Have(pw) => Some(pw),
                PasswordLookup::Ask => {
                    let e = "Password needed: reconnect this tab to load the schema.";
                    self.schemas.insert(key, SchemaEntry::Failed(e.into()));
                    return;
                }
            };
            self.start_meta(&p, password);
        }
        if let Some(m) = self.meta.get_mut(&profile) {
            if m.ready {
                m.session.send(Request::LoadSchema {
                    database: Some(db.to_string()),
                });
            } else {
                m.pending.push(db.to_string());
            }
        }
        self.schemas.insert(key, SchemaEntry::Loading);
    }

    /// Reload the active tab's schema; a tab that is not connected is connected first.
    fn refresh_schema(&mut self) {
        let idx = self.active;
        let Some(tab) = self.tabs.get(idx) else { return };
        let status = tab.conn.as_ref().map(|c| c.status.clone());
        let Some((profile, db)) = tab.connect_target() else {
            self.toast("Choose a connection for this tab first (toolbar, left)", true);
            return;
        };
        self.schemas
            .remove(&(profile, db.clone().unwrap_or_else(|| "main".into())));
        match status {
            Some(ConnStatus::Ready) => self.ensure_schema(profile, db.as_deref().unwrap_or("main")),
            Some(ConnStatus::Connecting) => {} // loads once connected
            Some(ConnStatus::Failed(_)) | None => {
                if let Some(tab) = self.tabs.get_mut(idx) {
                    tab.conn = None;
                }
                self.connect_tab(idx, profile, db);
            }
        }
    }

    /// Open the backup or restore dialog for the active tab's connection.
    fn open_backup(&mut self, mode: Mode) {
        // One at a time: show the running one instead.
        if let Some(b) = self.backup.as_mut().filter(|b| b.is_running()) {
            b.open = true;
            return;
        }
        let Some((pid, database)) = self.tabs.get(self.active).and_then(QueryTab::connect_target) else {
            self.toast("Choose a connection for this tab first (toolbar, left)", true);
            return;
        };
        let Some(profile) = self.profile(pid).cloned() else {
            return;
        };
        let password = match self.password_for(&profile) {
            PasswordLookup::NotNeeded => None,
            PasswordLookup::Have(pw) => Some(pw),
            PasswordLookup::Ask => {
                self.toast("Connect this tab first; that asks for the password", true);
                return;
            }
        };
        // Databases created since the tab connected
        if let Some(c) = self.tabs.get(self.active).and_then(|t| t.conn.as_ref()) {
            c.session.send(Request::ListDatabases);
        }
        let target = ConnectTarget {
            profile,
            password,
            database,
        };
        self.backup = Some(BackupDialog::new(mode, target, self.notify.clone()));
    }

    fn backup_dialog(&mut self, ctx: &egui::Context) {
        let Some(b) = self.backup.as_mut() else { return };
        let outcome = b.poll();
        let databases = b.databases_of(&self.tabs);
        b.show(ctx, databases);
        match outcome {
            Some(Outcome::Restored { profile, database }) => {
                let note = (!b.open).then(|| b.message().map(str::to_string)).flatten();
                if let Some(n) = note {
                    self.toast(n, false);
                }
                self.after_restore(profile, &database);
            }
            Some(Outcome::Toast { text, error }) => self.toast(text, error),
            None => {}
        }
    }

    /// `database` was created or replaced: its connections are gone and its schema is another.
    fn after_restore(&mut self, profile: Uuid, database: &str) {
        self.schemas.retain(|(p, _), _| *p != profile);
        self.meta.remove(&profile);
        for tab in &mut self.tabs {
            let Some(c) = tab.conn.as_ref().filter(|c| c.profile_id == profile) else {
                continue;
            };
            let dialect = c.session.dialect();
            if dialect == Dialect::Sqlite {
                continue; // same file, same connection
            }
            let here = c.database.as_deref().is_some_and(|d| match dialect {
                Dialect::MsSql => d.eq_ignore_ascii_case(database),
                _ => d == database,
            });
            if here {
                tab.wanted_profile = Some(profile);
                tab.wanted_database = c.database.clone();
                tab.conn = None;
                tab.running = None;
            } else {
                c.session.send(Request::ListDatabases);
            }
        }
        self.ensure_connected(self.active);
        let connected = self.tabs.get(self.active).and_then(|t| t.conn.as_ref());
        if let Some(c) = connected.filter(|c| c.profile_id == profile && c.status == ConnStatus::Ready) {
            let db = c.database.clone().unwrap_or_else(|| "main".into());
            self.ensure_schema(profile, &db);
        }
    }

    fn poll_sessions(&mut self) {
        // schema connections
        let mut meta_events = Vec::new();
        for (pid, m) in &self.meta {
            while let Some(e) = m.session.try_recv() {
                meta_events.push((*pid, e));
            }
        }
        for (pid, e) in meta_events {
            match e {
                Event::Connected { .. } => {
                    if let Some(m) = self.meta.get_mut(&pid) {
                        m.ready = true;
                        for db in m.pending.drain(..) {
                            m.session.send(Request::LoadSchema { database: Some(db) });
                        }
                    }
                }
                Event::Schema { database, snapshot } => {
                    // Databases created or dropped since show up in the switcher too.
                    for c in self.tabs.iter_mut().filter_map(|t| t.conn.as_mut()) {
                        if c.profile_id == pid && c.switchable {
                            c.databases = snapshot.databases.clone();
                        }
                    }
                    let db = database.unwrap_or_else(|| "main".into());
                    self.schemas
                        .insert((pid, db), SchemaEntry::Ready(Arc::new(SchemaIndex::new(snapshot))));
                }
                Event::ConnectFailed(err) | Event::Error(err) => {
                    for ((p, _), entry) in self.schemas.iter_mut() {
                        if *p == pid && matches!(entry, SchemaEntry::Loading) {
                            *entry = SchemaEntry::Failed(err.clone());
                        }
                    }
                    if self.meta.get(&pid).is_some_and(|m| !m.ready) {
                        self.meta.remove(&pid);
                    }
                }
                Event::Closed => {
                    self.meta.remove(&pid);
                }
                _ => {}
            }
        }

        // tab sessions
        let mut wanted_schemas = Vec::new();
        let mut toasts = Vec::new();
        let mut forget_password = Vec::new();
        let max_rows = self.settings.max_rows;
        for tab in &mut self.tabs {
            let Some(conn) = tab.conn.as_mut() else { continue };
            while let Some(e) = conn.session.try_recv() {
                match e {
                    Event::Connected { database, server } => {
                        conn.status = ConnStatus::Ready;
                        conn.server = server;
                        let wanted = conn.database.clone();
                        conn.database = database.clone();
                        if conn.session.dialect() != Dialect::Sqlite {
                            conn.session.send(Request::ListDatabases);
                        }
                        if let Some(w) = wanted
                            && Some(&w) != database.as_ref()
                        {
                            conn.session.send(Request::UseDatabase(w));
                        }
                        wanted_schemas.push((conn.profile_id, database.unwrap_or_else(|| "main".into())));
                        if let Some(sql) = tab.queued_sql.take()
                            && let Some(id) = conn.session.execute(sql, max_rows)
                        {
                            tab.running = Some(Running {
                                id,
                                started: Instant::now(),
                                rows: 0,
                                stopping: false,
                            });
                            tab.runs += 1;
                        }
                    }
                    Event::ConnectFailed(err) => {
                        // SQL Server's message number, PostgreSQL's SQLSTATE (28P01, 28000)
                        let refused = err.contains("18456")
                            || err.contains("SQLSTATE 28")
                            || err.to_lowercase().contains("login failed");
                        if refused {
                            forget_password.push(conn.profile_id);
                        }
                        toasts.push((
                            format!("Connection failed: {}", err.lines().next().unwrap_or(&err)),
                            true,
                        ));
                        conn.status = ConnStatus::Failed(err);
                        tab.queued_sql = None;
                    }
                    Event::Databases {
                        current,
                        list,
                        switchable,
                    } => {
                        conn.databases = list;
                        conn.switchable = switchable;
                        if conn.database.is_none() {
                            conn.database = current;
                        }
                    }
                    Event::DatabaseChanged(db) => {
                        conn.database = Some(db.clone());
                        wanted_schemas.push((conn.profile_id, db));
                    }
                    Event::Progress { id, rows } => {
                        if let Some(r) = tab.running.as_mut().filter(|r| r.id == id) {
                            r.rows = rows;
                        }
                    }
                    Event::QueryDone { id, outcome } => {
                        if tab.running.as_ref().is_some_and(|r| r.id == id) {
                            tab.running = None;
                        }
                        if let Some(db) = outcome.database.clone()
                            && conn.database.as_ref() != Some(&db)
                        {
                            conn.database = Some(db.clone());
                            wanted_schemas.push((conn.profile_id, db));
                        }
                        tab.results = Some(Results::from_outcome(outcome, (tab.uid, tab.runs)));
                    }
                    Event::Error(err) => toasts.push((err, true)),
                    Event::Schema { .. } => {}
                    Event::Closed => {
                        if conn.status == ConnStatus::Ready {
                            conn.status = ConnStatus::Failed("Connection closed".into());
                        }
                        tab.running = None;
                    }
                }
            }
        }
        for (p, db) in wanted_schemas {
            self.ensure_schema(p, &db);
        }
        for (t, e) in toasts {
            self.toast(t, e);
        }
        for p in forget_password {
            self.session_passwords.remove(&p);
        }
    }

    // ------------------------------------------------------------ running

    fn run(&mut self, idx: usize, req: RunRequest) {
        let Some(tab) = self.tabs.get(idx) else { return };
        let sql = match &req {
            RunRequest::All => tab.editor.text.clone(),
            RunRequest::Range(r) => tab.editor.text.get(r.clone()).unwrap_or("").to_string(),
        };
        if sql.trim().is_empty() {
            self.toast("Nothing to run", false);
            return;
        }
        if tab.running.is_some() {
            self.toast("A query is already running in this tab — stop it first", true);
            return;
        }
        let max_rows = self.settings.max_rows;
        let status = tab.conn.as_ref().map(|c| c.status.clone());
        match status {
            Some(ConnStatus::Ready) => {
                if let Some(tab) = self.tabs.get_mut(idx)
                    && let Some(conn) = &tab.conn
                    && let Some(id) = conn.session.execute(sql, max_rows)
                {
                    tab.running = Some(Running {
                        id,
                        started: Instant::now(),
                        rows: 0,
                        stopping: false,
                    });
                    tab.runs += 1;
                }
            }
            Some(ConnStatus::Connecting) => {
                if let Some(tab) = self.tabs.get_mut(idx) {
                    tab.queued_sql = Some(sql);
                }
            }
            Some(ConnStatus::Failed(_)) | None => match tab.connect_target() {
                Some((pid, db)) => {
                    if let Some(tab) = self.tabs.get_mut(idx) {
                        tab.queued_sql = Some(sql);
                        tab.conn = None;
                    }
                    self.connect_tab(idx, pid, db);
                }
                None => {
                    self.toast("Choose a connection for this tab first (toolbar, left)", true);
                }
            },
        }
    }

    fn stop(&mut self, idx: usize) {
        if let Some(tab) = self.tabs.get_mut(idx)
            && let (Some(r), Some(c)) = (tab.running.as_mut(), tab.conn.as_ref())
        {
            r.stopping = true;
            c.session.cancel(r.id);
        }
    }

    // ------------------------------------------------------------ files

    fn open_dialog(&mut self) {
        if let Some(paths) = rfd::FileDialog::new()
            .add_filter("SQL", &["sql"])
            .add_filter("All files", &["*"])
            .pick_files()
        {
            self.open_files(&paths);
        }
    }

    pub fn open_files(&mut self, paths: &[PathBuf]) {
        for p in paths {
            if let Some(i) = self.tabs.iter().position(|t| t.path.as_deref() == Some(p.as_path())) {
                self.active = i;
                continue;
            }
            match files::read_sql(p) {
                Ok((text, enc, crlf)) => {
                    // Reuse a pristine empty tab.
                    let reuse = self
                        .tabs
                        .get(self.active)
                        .is_some_and(|t| t.path.is_none() && !t.dirty() && t.editor.text.trim().is_empty());
                    let idx = if reuse {
                        if let Some(t) = self.tabs.get_mut(self.active) {
                            t.editor.text = text;
                            t.path = Some(p.clone());
                        }
                        self.active
                    } else {
                        self.new_tab(Some(p.clone()), text)
                    };
                    if let Some(t) = self.tabs.get_mut(idx) {
                        t.encoding = enc;
                        t.crlf = crlf;
                        t.saved_hash = text_hash(&t.editor.text);
                    }
                    self.settings.push_recent(p);
                    let _ = self.settings.save(&self.paths.settings());
                }
                Err(e) => self.toast(e, true),
            }
        }
    }

    /// Save tab `idx`; `as_new` forces the Save As dialog. Returns true if saved.
    fn save_tab(&mut self, idx: usize, as_new: bool) -> bool {
        let Some(tab) = self.tabs.get(idx) else { return false };
        let path = match (&tab.path, as_new) {
            (Some(p), false) => Some(p.clone()),
            _ => {
                let name = format!("{}.sql", tab.display_title().trim_end_matches(".sql"));
                rfd::FileDialog::new()
                    .add_filter("SQL", &["sql"])
                    .set_file_name(name)
                    .save_file()
            }
        };
        let Some(path) = path else { return false };
        let res = files::write_sql(&path, &tab.editor.text, tab.encoding, tab.crlf);
        match res {
            Ok(()) => {
                if let Some(t) = self.tabs.get_mut(idx) {
                    t.saved_hash = text_hash(&t.editor.text);
                    t.path = Some(path.clone());
                }
                self.settings.push_recent(&path);
                let _ = self.settings.save(&self.paths.settings());
                self.toast(format!("Saved {}", path.display()), false);
                true
            }
            Err(e) => {
                self.toast(e, true);
                false
            }
        }
    }

    fn close_tab(&mut self, idx: usize, force: bool) {
        let Some(tab) = self.tabs.get(idx) else { return };
        if !force && tab.dirty() && !(tab.path.is_none() && tab.editor.text.trim().is_empty()) {
            self.confirm_close = Some(tab.uid);
            return;
        }
        self.tabs.remove(idx);
        if self.tabs.is_empty() {
            self.new_tab(None, String::new());
        }
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
    }

    /// Starts editing tab `i`'s title in place (F2, right-click → Rename, double-click).
    fn start_rename(&mut self, i: usize) {
        if let Some(tab) = self.tabs.get(i) {
            self.tab_rename = Some(TabRename::new(tab));
        }
    }

    // ------------------------------------------------------------ session restore

    fn snapshot_session(&self) -> SavedSession {
        SavedSession {
            tabs: self
                .tabs
                .iter()
                .map(|t| SavedTab {
                    title: t.title.clone(),
                    custom_title: t.custom_title.clone(),
                    path: t.path.clone(),
                    text: (t.path.is_none() || t.dirty()).then(|| t.editor.text.clone()),
                    profile: t.profile_id(),
                    database: t.database(),
                    encoding: t.encoding,
                    crlf: t.crlf,
                })
                .collect(),
            active: self.active,
        }
    }

    fn save_session(&mut self, force: bool) {
        if !self.settings.restore_session {
            return;
        }
        if !force && self.last_session_save.elapsed() < Duration::from_secs(3) {
            return;
        }
        self.last_session_save = Instant::now();
        let snap = self.snapshot_session();
        if !force && self.last_session.as_ref() == Some(&snap) {
            return;
        }
        if let Ok(text) = serde_json::to_string(&snap) {
            let _ = dblazar_db::profile::write_atomic(&self.paths.session(), text.as_bytes());
        }
        self.last_session = Some(snap);
    }

    fn restore_session(&mut self) {
        let Ok(text) = std::fs::read_to_string(self.paths.session()) else {
            return;
        };
        let Ok(saved) = serde_json::from_str::<SavedSession>(&text) else {
            return;
        };
        for st in saved.tabs {
            let (text, from_file) = match (&st.text, &st.path) {
                (Some(t), _) => (t.clone(), false),
                (None, Some(p)) => match files::read_sql(p) {
                    Ok((t, _, _)) => (t, true),
                    Err(_) => continue,
                },
                (None, None) => (String::new(), false),
            };
            self.query_counter += 1;
            let uid = self.next_uid;
            self.next_uid += 1;
            let dialect = st
                .profile
                .and_then(|p| self.profile(p))
                .map_or(Dialect::MsSql, ConnectionProfile::dialect);
            let mut tab = QueryTab::new(uid, st.title.clone(), text, dialect);
            tab.path = st.path.clone();
            tab.custom_title = st.custom_title.clone();
            tab.encoding = st.encoding;
            tab.crlf = st.crlf;
            tab.wanted_profile = st.profile.filter(|p| self.profiles.iter().any(|x| x.id == *p));
            tab.wanted_database = st.database;
            // Text restored from the session (not the file) counts as unsaved when the tab has a file.
            if st.path.is_some() && !from_file {
                tab.saved_hash = st
                    .path
                    .as_deref()
                    .and_then(|p| files::read_sql(p).ok())
                    .map_or(0, |(t, _, _)| text_hash(&t));
            }
            self.tabs.push(tab);
        }
        self.active = saved.active.min(self.tabs.len().saturating_sub(1));
        let n = self
            .tabs
            .iter()
            .filter_map(|t| t.title.strip_prefix("Query ").and_then(|n| n.parse::<u64>().ok()))
            .max()
            .unwrap_or(0);
        self.query_counter = self.query_counter.max(n);
        if !self.tabs.is_empty() {
            self.ensure_connected(self.active);
        }
    }

    pub fn on_exit(&mut self) {
        self.save_session(true);
        let _ = self.settings.save(&self.paths.settings());
    }

    // ------------------------------------------------------------ frame

    fn apply_theme(&mut self, ctx: &egui::Context) {
        let key = (self.settings.theme.clone(), self.settings.ui_size.to_bits());
        if self.applied.as_ref() != Some(&key) {
            theme::apply(ctx, Theme::by_id(&self.settings.theme), self.settings.ui_size);
            self.applied = Some(key);
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let sc = |m: Modifiers, k: Key| KeyboardShortcut::new(m, k);
        let fire = |s: KeyboardShortcut| ctx.input_mut(|i| i.consume_shortcut(&s));
        if fire(sc(Modifiers::COMMAND | Modifiers::SHIFT, Key::S)) {
            self.save_tab(self.active, true);
        }
        if fire(sc(Modifiers::COMMAND, Key::S)) {
            self.save_tab(self.active, false);
        }
        if fire(sc(Modifiers::COMMAND, Key::N)) {
            self.new_tab(None, String::new());
        }
        if fire(sc(Modifiers::COMMAND, Key::O)) {
            self.open_dialog();
        }
        if fire(sc(Modifiers::COMMAND, Key::W)) {
            self.close_tab(self.active, false);
        }
        if fire(sc(Modifiers::COMMAND | Modifiers::SHIFT, Key::Tab)) && !self.tabs.is_empty() {
            self.active = (self.active + self.tabs.len() - 1) % self.tabs.len();
        }
        if fire(sc(Modifiers::COMMAND, Key::Tab)) && !self.tabs.is_empty() {
            self.active = (self.active + 1) % self.tabs.len();
        }
        if fire(sc(Modifiers::COMMAND, Key::B)) {
            self.settings.sidebar = !self.settings.sidebar;
        }
        if fire(sc(Modifiers::SHIFT, Key::F5)) {
            self.stop(self.active);
        }
        // Run shortcuts work wherever the focus is (grid, sidebar, nothing), not only in the
        // editor — but never while a dialog is open (Enter belongs to it there).
        let dialog_open = self.conn_mgr.open || self.prompt.is_some() || self.confirm_close.is_some();
        if !dialog_open {
            if fire(sc(Modifiers::COMMAND | Modifiers::SHIFT, Key::Enter)) {
                self.run(self.active, RunRequest::All);
            } else if fire(sc(Modifiers::COMMAND, Key::Enter)) {
                self.run_statement_at_caret(ctx);
            }
            if fire(sc(Modifiers::NONE, Key::F5)) {
                let sel = self.tabs.get(self.active).and_then(|t| t.editor.selected_range(ctx));
                self.run(self.active, sel.map_or(RunRequest::All, RunRequest::Range));
            }
        }
        if fire(sc(Modifiers::COMMAND, Key::Comma)) {
            self.settings_open = true;
        }
        if fire(sc(Modifiers::NONE, Key::F1)) {
            self.shortcuts_open = !self.shortcuts_open;
        }
        if !dialog_open && fire(sc(Modifiers::NONE, Key::F2)) {
            self.start_rename(self.active);
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        });
        if !dropped.is_empty() {
            self.open_files(&dropped);
        }
    }

    pub fn ui(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.apply_theme(&ctx);
        if !self.fonts_ready {
            self.fonts_ready = true;
            ctx.request_repaint();
            return;
        }
        self.poll_sessions();
        self.shortcuts(&ctx);
        if self.tabs.is_empty() {
            self.new_tab(None, String::new());
        }
        self.active = self.active.min(self.tabs.len() - 1);
        let t = Theme::current(&ctx);

        egui::Panel::top("menu")
            .frame(
                egui::Frame::new()
                    .fill(t.bg)
                    .inner_margin(egui::Margin::symmetric(8, 3)),
            )
            .show(ui, |ui| self.menu_bar(ui, &t));
        egui::Panel::bottom("status")
            .frame(
                egui::Frame::new()
                    .fill(t.bg)
                    .inner_margin(egui::Margin::symmetric(8, 2)),
            )
            .show(ui, |ui| self.status_bar(ui, &t));
        if self.settings.sidebar {
            egui::Panel::left("sidebar")
                .resizable(true)
                .default_size(270.0)
                .size_range(180.0..=560.0)
                .frame(
                    egui::Frame::new()
                        .fill(t.panel)
                        .inner_margin(egui::Margin::symmetric(8, 4)),
                )
                .show(ui, |ui| self.sidebar(ui));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(t.bg))
            .show(ui, |ui| {
                // a closed tab ends its rename
                let mut rename = self
                    .tab_rename
                    .take()
                    .filter(|r| self.tabs.iter().any(|t| t.uid == r.uid));
                let tag = |tab: &QueryTab| tab.profile_id().and_then(|id| self.profile(id)).and_then(tag_color);
                let action = tabs::tab_bar(ui, &self.tabs, self.active, &mut rename, &tag);
                self.tab_rename = rename;
                match action {
                    Some(TabBarAction::Renamed { index, name, refocus }) => {
                        self.tab_rename = None;
                        if let (Some(name), Some(tab)) = (name, self.tabs.get_mut(index)) {
                            tabs::apply_rename(tab, &name);
                        }
                        if refocus && let Some(tab) = self.tabs.get_mut(self.active) {
                            tab.editor.request_focus();
                        }
                    }
                    Some(TabBarAction::Select(i)) => {
                        self.active = i;
                        self.ensure_connected(i);
                    }
                    Some(TabBarAction::Close(i)) => self.close_tab(i, false),
                    Some(TabBarAction::New) => {
                        self.new_tab(None, String::new());
                    }
                    None => {}
                }
                self.toolbar(ui, &t);
                self.editor_and_results(ui, &t);
            });

        let dialog_open = self.conn_mgr.open
            || self.backup.as_ref().is_some_and(|b| b.open)
            || self.prompt.is_some()
            || self.confirm_close.is_some()
            || self.settings_open
            || self.shortcuts_open;
        if dialog_open && let Some(tab) = self.tabs.get_mut(self.active) {
            tab.editor.close_popup();
        }
        self.dialogs(&ctx);
        self.paint_toasts(&ctx, &t);
        if self.settings.scanlines && t.glow {
            theme::scanlines(
                &ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("scan"))),
                ctx.content_rect(),
                t.accent,
            );
        }
        let title = match self.tabs.get(self.active) {
            Some(tab) => format!(
                "{}{} — DBlazar",
                tab.display_title(),
                if tab.dirty() { " ●" } else { "" }
            ),
            None => "DBlazar".into(),
        };
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
        self.save_session(false);
    }

    fn menu_bar(&mut self, ui: &mut Ui, t: &Theme) {
        egui::MenuBar::new().ui(ui, |ui| {
            let (r, _) = ui.allocate_exact_size(vec2(108.0, 20.0), egui::Sense::hover());
            let p = ui.painter();
            let left = pos2(r.left() + 2.0, r.center().y);
            let name = p.text(left, Align2::LEFT_CENTER, "DBLAZAR", theme::hud(17.0), t.accent);
            let slashes = pos2(name.right() + 6.0, r.center().y);
            p.text(slashes, Align2::LEFT_CENTER, "//", theme::hud(17.0), t.accent2);
            ui.menu_button("File", |ui| {
                if ui.button("New query          Ctrl+N").clicked() {
                    self.new_tab(None, String::new());
                }
                if ui.button("Open…              Ctrl+O").clicked() {
                    self.open_dialog();
                }
                if ui.button("Save               Ctrl+S").clicked() {
                    self.save_tab(self.active, false);
                }
                if ui.button("Save as…     Ctrl+Shift+S").clicked() {
                    self.save_tab(self.active, true);
                }
                ui.menu_button("Recent files", |ui| {
                    if self.settings.recent_files.is_empty() {
                        ui.label(RichText::new("none").color(t.text_faint));
                    }
                    let mut pick = None;
                    for p in &self.settings.recent_files {
                        if ui.button(p.display().to_string()).clicked() {
                            pick = Some(p.clone());
                        }
                    }
                    if let Some(p) = pick {
                        self.open_files(&[p]);
                    }
                });
                ui.separator();
                if ui.button("Close tab          Ctrl+W").clicked() {
                    self.close_tab(self.active, false);
                }
                if ui.button("Exit").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("Connection", |ui| {
                if ui.button("Manage connections…").clicked() {
                    let cur = self
                        .tabs
                        .get(self.active)
                        .and_then(QueryTab::profile_id)
                        .and_then(|id| self.profile(id).cloned());
                    self.conn_mgr.open_for(cur.as_ref(), self.secrets.as_ref());
                }
                ui.separator();
                if ui.button("Back up database…").clicked() {
                    self.open_backup(Mode::Backup);
                }
                if ui.button("Restore database…").clicked() {
                    self.open_backup(Mode::Restore);
                }
                ui.separator();
                if ui.button("Disconnect this tab").clicked()
                    && let Some(tab) = self.tabs.get_mut(self.active)
                {
                    tab.wanted_profile = tab.profile_id();
                    tab.wanted_database = tab.database();
                    tab.conn = None;
                    tab.running = None;
                }
                if ui.button("Forget session passwords").clicked() {
                    self.session_passwords.clear();
                }
            });
            ui.menu_button("Query", |ui| {
                if ui.button("Run statement      Ctrl+Enter").clicked() {
                    self.run_statement_at_caret(ui.ctx());
                }
                if ui.button("Run all            F5").clicked() {
                    self.run(self.active, RunRequest::All);
                }
                if ui.button("Stop               Shift+F5").clicked() {
                    self.stop(self.active);
                }
            });
            ui.menu_button("View", |ui| {
                ui.menu_button("Theme", |ui| {
                    for th in theme::THEMES {
                        if ui.radio(self.settings.theme == th.id, th.name).clicked() {
                            self.settings.theme = th.id.into();
                            let _ = self.settings.save(&self.paths.settings());
                        }
                    }
                });
                if ui
                    .checkbox(&mut self.settings.sidebar, "Schema sidebar   Ctrl+B")
                    .changed()
                {
                    let _ = self.settings.save(&self.paths.settings());
                }
                if ui.button("Settings…          Ctrl+,").clicked() {
                    self.settings_open = true;
                }
            });
            ui.menu_button("Help", |ui| {
                if ui.button("Keyboard shortcuts   F1").clicked() {
                    self.shortcuts_open = true;
                }
            });
        });
    }

    fn run_statement_at_caret(&mut self, ctx: &egui::Context) {
        let req = self.tabs.get(self.active).and_then(|t| t.editor.run_target(ctx));
        match req {
            Some(r) => self.run(self.active, r),
            None => self.toast("Nothing to run at the caret", false),
        }
    }

    fn toolbar(&mut self, ui: &mut Ui, t: &Theme) {
        let idx = self.active;
        let mut connect_to: Option<Uuid> = None;
        let mut use_db: Option<String> = None;
        let mut run: Option<RunRequest> = None;
        let mut stop = false;
        let mut manage = false;
        egui::Frame::new()
            .fill(t.panel)
            .inner_margin(egui::Margin::symmetric(8, 5))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let Some(tab) = self.tabs.get(idx) else { return };
                    let pid = tab.profile_id();
                    let cur = pid.and_then(|id| self.profile(id));
                    let label = cur.map_or_else(|| "Choose connection…".to_string(), |p| p.name.clone());
                    let color = cur.and_then(tag_color).unwrap_or(t.text_faint);
                    ui.label(RichText::new("◉").color(color));
                    let conn_combo = egui::ComboBox::from_id_salt(("conn", tab.uid))
                        .selected_text(RichText::new(label).strong())
                        .width(190.0)
                        .show_ui(ui, |ui| {
                            for p in &self.profiles {
                                let kind = p.dialect().tag();
                                if ui
                                    .selectable_label(Some(p.id) == pid, format!("{}   {kind}", p.name))
                                    .clicked()
                                {
                                    connect_to = Some(p.id);
                                }
                            }
                            ui.separator();
                            if ui.button("Manage connections…").clicked() {
                                manage = true;
                            }
                        });
                    let _ = conn_combo.response.accessible_name("Connection");
                    // database switcher (SQL Server, PostgreSQL)
                    if let Some(c) = &tab.conn
                        && c.switchable
                    {
                        ui.label(RichText::new("◆").color(t.accent2));
                        let db = c.database.clone().unwrap_or_default();
                        ui.add_enabled_ui(tab.running.is_none() && c.status == ConnStatus::Ready, |ui| {
                            let db_combo = egui::ComboBox::from_id_salt(("db", tab.uid))
                                .selected_text(RichText::new(&db).strong())
                                .width(170.0)
                                .height(420.0)
                                .show_ui(ui, |ui| {
                                    for d in &c.databases {
                                        if ui.selectable_label(*d == db, d).clicked() && *d != db {
                                            use_db = Some(d.clone());
                                        }
                                    }
                                });
                            let _ = db_combo.response.accessible_name("Database");
                        });
                    }
                    ui.add_space(10.0);
                    let running = tab.running.is_some();
                    if neon_button(ui, t, "▶ RUN", true, !running)
                        .on_hover_text("Run selection or statement at caret (Ctrl+Enter)")
                        .clicked()
                    {
                        run = tab.editor.run_target(ui.ctx());
                        if run.is_none() {
                            run = Some(RunRequest::All);
                        }
                    }
                    if neon_button(ui, t, "RUN ALL", false, !running)
                        .on_hover_text("Run the whole script (Ctrl+Shift+Enter / F5)")
                        .clicked()
                    {
                        run = Some(RunRequest::All);
                    }
                    if neon_button(ui, t, "■ STOP", false, running)
                        .on_hover_text("Stop the running query (Shift+F5)")
                        .clicked()
                    {
                        stop = true;
                    }
                    ui.add_space(8.0);
                    match tab.conn.as_ref().map(|c| &c.status) {
                        Some(ConnStatus::Connecting) => {
                            ui.spinner();
                            ui.label(RichText::new("connecting…").color(t.text_dim).small());
                        }
                        Some(ConnStatus::Failed(e)) => {
                            ui.label(RichText::new("✗ not connected").color(t.danger).small())
                                .on_hover_text(e);
                        }
                        Some(ConnStatus::Ready) => {}
                        None if tab.wanted_profile.is_some() => {
                            ui.label(
                                RichText::new("not connected — run to connect")
                                    .color(t.text_faint)
                                    .small(),
                            );
                        }
                        None => {}
                    }
                });
            });
        if manage {
            let cur = self
                .tabs
                .get(idx)
                .and_then(QueryTab::profile_id)
                .and_then(|id| self.profile(id).cloned());
            self.conn_mgr.open_for(cur.as_ref(), self.secrets.as_ref());
        }
        if let Some(pid) = connect_to {
            if let Some(tab) = self.tabs.get_mut(idx) {
                tab.conn = None;
                tab.running = None;
            }
            self.connect_tab(idx, pid, None);
        }
        if let Some(db) = use_db
            && let Some(c) = self.tabs.get(idx).and_then(|t| t.conn.as_ref())
        {
            c.session.send(Request::UseDatabase(db));
        }
        if let Some(r) = run {
            self.run(idx, r);
        }
        if stop {
            self.stop(idx);
        }
    }

    fn editor_and_results(&mut self, ui: &mut Ui, t: &Theme) {
        let idx = self.active;
        let avail = ui.available_rect_before_wrap();
        let Some(tab) = self.tabs.get_mut(idx) else { return };
        let handle_h = 7.0;
        let editor_h =
            ((avail.height() - handle_h) * tab.split).clamp(60.0, (avail.height() - handle_h - 60.0).max(60.0));
        let editor_rect = egui::Rect::from_min_size(avail.min, vec2(avail.width(), editor_h));
        let handle = egui::Rect::from_min_size(pos2(avail.left(), editor_rect.bottom()), vec2(avail.width(), handle_h));
        let results_rect = egui::Rect::from_min_max(pos2(avail.left(), handle.bottom()), avail.max);

        let profile = tab.profile_id();
        let db = tab.database().unwrap_or_else(|| "main".into());
        let index = profile
            .and_then(|p| match self.schemas.get(&(p, db)) {
                Some(SchemaEntry::Ready(i)) => Some(i.clone()),
                _ => None,
            })
            .unwrap_or_default();
        let mut out = None;
        ui.scope_builder(UiBuilder::new().max_rect(editor_rect), |ui| {
            tab.editor.smooth_caret = self.settings.smooth_caret;
            out = Some(tab.editor.show(ui, &index, self.settings.editor_size));
        });

        // splitter
        let resp = ui.interact(handle, ui.scope_id().with("split"), egui::Sense::drag());
        let p = ui.painter();
        p.rect_filled(handle, CornerRadius::ZERO, t.bg);
        let c = if resp.hovered() || resp.dragged() {
            t.accent
        } else {
            t.border
        };
        theme::neon_line(
            p,
            t,
            pos2(handle.left(), handle.center().y),
            pos2(handle.right(), handle.center().y),
            c,
            1.0,
        );
        p.text(handle.center(), Align2::CENTER_CENTER, "• • •", theme::mono(8.0), c);
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
        }
        if resp.dragged()
            && let Some(pp) = resp.interact_pointer_pos()
        {
            tab.split = ((pp.y - avail.top()) / avail.height().max(1.0)).clamp(0.1, 0.9);
        }

        let grid_size = self.settings.grid_size;
        let mut action = None;
        ui.scope_builder(UiBuilder::new().max_rect(results_rect), |ui| {
            egui::Frame::new()
                .fill(t.panel)
                .inner_margin(egui::Margin::symmetric(6, 4))
                .show(ui, |ui| {
                    ui.set_min_size(ui.available_size());
                    action = tabs::results_ui(ui, tab, grid_size);
                });
        });
        ui.allocate_rect(avail, egui::Sense::hover());
        if let Some(o) = out
            && let Some(r) = o.run
        {
            self.run(idx, r);
        }
        match action {
            Some(ResultsAction::Toast(s)) => self.toast(s, false),
            Some(ResultsAction::ExportCsv(i)) => self.export_csv(idx, i),
            None => {}
        }
    }

    fn export_csv(&mut self, idx: usize, set: usize) {
        let Some(g) = self
            .tabs
            .get(idx)
            .and_then(|t| t.results.as_ref())
            .and_then(|r| r.grids.get(set))
        else {
            return;
        };
        let Some(path) = rfd::FileDialog::new()
            .add_filter("CSV", &["csv"])
            .set_file_name("result.csv")
            .save_file()
        else {
            return;
        };
        let csv = g.set.to_delimited(None, ',', true);
        // BOM so Excel opens UTF-8 correctly.
        match std::fs::write(&path, [&[0xEF, 0xBB, 0xBF][..], csv.as_bytes()].concat()) {
            Ok(()) => self.toast(
                format!("Exported {} rows to {}", tabs::fmt_n(g.set.row_count()), path.display()),
                false,
            ),
            Err(e) => self.toast(format!("{}: {e}", path.display()), true),
        }
    }

    fn sidebar(&mut self, ui: &mut Ui) {
        let Some(tab) = self.tabs.get(self.active) else { return };
        let dialect = tab.editor.dialect;
        let conn = tab.conn.as_ref();
        let profile = conn.and_then(|c| self.profiles.iter().find(|p| p.id == c.profile_id));
        let db = conn.and_then(|c| c.database.clone());
        let entry = conn.and_then(|c| {
            self.schemas
                .get(&(c.profile_id, db.clone().unwrap_or_else(|| "main".into())))
        });
        let title = profile.map(|p| (p.name.as_str(), db.as_deref()));
        let action = sidebar_ui(ui, &mut self.sidebar, title, entry, dialect);
        match action {
            Some(SidebarAction::Insert(s)) => {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    let ctx = ui.ctx().clone();
                    insert_at_caret(&ctx, &mut tab.editor, &s);
                }
            }
            Some(SidebarAction::SelectTop(sql)) => {
                let idx = self.new_tab(None, sql);
                self.run(idx, RunRequest::All);
            }
            Some(SidebarAction::Refresh) => self.refresh_schema(),
            None => {}
        }
    }

    fn status_bar(&mut self, ui: &mut Ui, t: &Theme) {
        ui.horizontal(|ui| {
            if let Some(b) = self.backup.as_mut().filter(|b| !b.open)
                && let Some(s) = b.status()
            {
                let text = RichText::new(format!("▶ {s}")).font(theme::hud(11.5)).color(t.warn);
                if ui.link(text).on_hover_text("Show it").clicked() {
                    b.open = true;
                }
            }
            let Some(tab) = self.tabs.get(self.active) else { return };
            let small = |s: String, c| RichText::new(s).font(theme::hud(11.5)).color(c);
            match &tab.conn {
                Some(c) if c.status == ConnStatus::Ready => {
                    let name = self.profile(c.profile_id).map_or("?", |p| p.name.as_str());
                    ui.label(small("◆ LINK".into(), t.ok));
                    ui.label(small(
                        format!("{name} // {} // {}", c.database.as_deref().unwrap_or("-"), c.server),
                        t.text_dim,
                    ));
                }
                Some(c) if matches!(c.status, ConnStatus::Connecting) => {
                    ui.label(small("◇ CONNECTING".into(), t.warn));
                }
                _ => {
                    ui.label(small("◇ NO LINK".into(), t.text_faint));
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(small(Theme::by_id(&self.settings.theme).name.to_uppercase(), t.accent2));
                ui.label(small(
                    format!("{} · {}", tab.encoding.label(), if tab.crlf { "CRLF" } else { "LF" }),
                    t.text_faint,
                ));
                let (l, c) = tab.editor.caret_pos;
                ui.label(small(format!("LN {l}, COL {c}"), t.text_dim));
                ui.label(small(tab.editor.dialect.label().to_uppercase(), t.text_faint));
            });
        });
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        // connection manager
        let notify = self.notify.clone();
        let mut cx = ConnCtx {
            profiles: &mut self.profiles,
            store: &self.store,
            secrets: self.secrets.as_ref(),
            session_passwords: &mut self.session_passwords,
            notify,
        };
        if let Some(pid) = self.conn_mgr.show(ctx, &mut cx) {
            let idx = self.active;
            if let Some(tab) = self.tabs.get_mut(idx) {
                tab.conn = None;
                tab.running = None;
            }
            // Edited profile: drop cached schema + meta session so they reconnect fresh.
            self.meta.remove(&pid);
            self.schemas.retain(|(p, _), _| *p != pid);
            self.connect_tab(idx, pid, None);
        }

        self.backup_dialog(ctx);

        // password prompt
        if let Some((prompt, _)) = self.prompt.as_mut() {
            match prompt.show(ctx) {
                PromptOutcome::Pending => {}
                PromptOutcome::Cancel => {
                    if let Some((_, pending)) = self.prompt.take()
                        && let Some(i) = self.tab_index(pending.tab_uid)
                        && let Some(tab) = self.tabs.get_mut(i)
                    {
                        tab.queued_sql = None;
                        tab.wanted_profile = Some(pending.profile);
                    }
                }
                PromptOutcome::Ok { password, remember } => {
                    if let Some((_, pending)) = self.prompt.take() {
                        self.session_passwords.insert(pending.profile, password.clone());
                        if remember {
                            match self.secrets.set(&pending.profile, &password) {
                                Ok(()) => {
                                    if let Some(p) = self.profiles.iter_mut().find(|p| p.id == pending.profile) {
                                        p.save_password = true;
                                    }
                                    if let Err(e) = self.store.save(&self.profiles) {
                                        self.toast(e.to_string(), true);
                                    }
                                }
                                Err(e) => self.toast(format!("Could not save the password: {e}"), true),
                            }
                        }
                        if let (Some(i), Some(p)) =
                            (self.tab_index(pending.tab_uid), self.profile(pending.profile).cloned())
                        {
                            self.open_session(i, &p, Some(password), pending.database);
                        }
                    }
                }
            }
        }

        // unsaved changes on close
        if let Some(uid) = self.confirm_close {
            let name = self
                .tab_index(uid)
                .and_then(|i| self.tabs.get(i))
                .map(QueryTab::display_title)
                .unwrap_or_default();
            let t = Theme::current(ctx);
            let mut choice = None;
            egui::Modal::new(egui::Id::unique("dblazar-confirm-close")).show(ctx, |ui| {
                ui.set_width(320.0);
                theme::hud_label(ui, &t, "Unsaved changes");
                ui.label(format!("Save changes to “{name}” before closing?"));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(egui::Button::new(RichText::new("Save").color(t.on_accent)).fill(t.accent))
                        .clicked()
                    {
                        choice = Some(1);
                    }
                    if ui.button("Don't save").clicked() {
                        choice = Some(2);
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Some(0);
                    }
                });
            });
            if let Some(c) = choice {
                self.confirm_close = None;
                if let Some(i) = self.tab_index(uid) {
                    match c {
                        1 => {
                            if self.save_tab(i, false) {
                                self.close_tab(i, true);
                            }
                        }
                        2 => self.close_tab(i, true),
                        _ => {}
                    }
                }
            }
        }

        if self.settings_open {
            let mut open = self.settings_open;
            if settings::window(ctx, &mut open, &mut self.settings) {
                let _ = self.settings.save(&self.paths.settings());
            }
            self.settings_open = open;
        }
        if self.shortcuts_open {
            shortcuts_window(ctx, &mut self.shortcuts_open);
        }
    }

    fn paint_toasts(&mut self, ctx: &egui::Context, t: &Theme) {
        let now = ctx.input(|i| i.time);
        for toast in &mut self.toasts {
            if toast.until.is_nan() {
                toast.until = now + if toast.error { 6.0 } else { 3.0 };
            }
        }
        self.toasts.retain(|x| x.until > now);
        let screen = ctx.content_rect();
        let mut y = screen.bottom() - 34.0;
        for (i, toast) in self.toasts.iter().rev().enumerate().take(5) {
            let color = if toast.error { t.danger } else { t.ok };
            egui::Area::new(egui::Id::unique(("toast", i)))
                .order(egui::Order::Tooltip)
                .anchor(Align2::RIGHT_BOTTOM, vec2(-14.0, -(screen.bottom() - y)))
                .interactable(false)
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(t.panel)
                        .stroke(Stroke::new(1.0, color))
                        .inner_margin(egui::Margin::symmetric(10, 6))
                        .corner_radius(2)
                        .show(ui, |ui| {
                            ui.set_max_width(440.0);
                            ui.label(RichText::new(&toast.text).color(t.text));
                        });
                });
            y -= 40.0;
        }
        if !self.toasts.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    #[cfg(test)]
    pub(crate) fn tabs(&self) -> &[QueryTab] {
        &self.tabs
    }
}

/// Insert text at the editor's caret (sidebar double-click).
fn insert_at_caret(ctx: &egui::Context, ed: &mut crate::editor::SqlEditor, s: &str) {
    let count = ed.text.chars().count();
    let sel = egui::TextEdit::load_state(ctx, ed.id())
        .and_then(|st| st.cursor.char_range())
        .map(|r| {
            let a: usize = r.secondary.index.into();
            let c: usize = r.primary.index.into();
            (a, c)
        })
        .unwrap_or((count, count));
    let e = crate::edit_ops::insert(&ed.text, sel, s);
    ed.text = e.text;
    let mut st = egui::TextEdit::load_state(ctx, ed.id()).unwrap_or_default();
    st.cursor
        .set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(e.caret))));
    st.store(ctx, ed.id());
    ed.request_focus();
}

fn neon_button(ui: &mut Ui, t: &Theme, label: &str, primary: bool, enabled: bool) -> egui::Response {
    let font = theme::hud(12.5);
    let w = ui.fonts_mut(|f| f.layout_no_wrap(label.to_string(), font.clone(), t.text).size().x) + 22.0;
    let (r, resp) = ui.allocate_exact_size(
        vec2(w, 24.0),
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    let p = ui.painter();
    let (fill, stroke, text) = match (enabled, primary, resp.hovered()) {
        (false, _, _) => (t.panel, t.border_soft, t.text_faint),
        (true, true, h) => (
            if h { t.accent } else { t.accent.gamma_multiply(0.85) },
            t.accent,
            t.on_accent,
        ),
        (true, false, h) => (
            if h { t.raised } else { t.panel },
            if h { t.accent } else { t.border },
            t.text,
        ),
    };
    theme::chamfer_rect(p, r, 6.0, fill, Stroke::new(1.0, stroke));
    if enabled && primary && t.glow {
        p.rect_stroke(
            r.expand(1.5),
            CornerRadius::same(2),
            Stroke::new(2.0, t.accent.gamma_multiply(0.2)),
            egui::StrokeKind::Outside,
        );
    }
    p.text(r.center(), Align2::CENTER_CENTER, label, font, text);
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

fn shortcuts_window(ctx: &egui::Context, open: &mut bool) {
    let rows = [
        ("Ctrl+Enter", "Run selection, or the statement at the caret"),
        ("Ctrl+Shift+Enter", "Run the whole script"),
        ("F5", "Run selection, or the whole script"),
        ("Shift+F5", "Stop the running query"),
        ("Ctrl+Space", "Autocomplete"),
        ("Enter / Tab", "Accept a suggestion"),
        ("Ctrl+/", "Comment / uncomment lines"),
        ("Tab / Shift+Tab", "Indent / dedent"),
        ("Ctrl+N / Ctrl+W", "New / close tab"),
        ("F2 / double-click tab", "Rename tab (also right-click a tab)"),
        ("Ctrl+Tab", "Next tab"),
        ("Ctrl+O / Ctrl+S", "Open / save file"),
        ("Ctrl+Shift+S", "Save as"),
        ("Ctrl+B", "Toggle schema sidebar"),
        ("Ctrl+,", "Settings"),
        ("Grid: Ctrl+C", "Copy selected cells (TSV)"),
        ("Grid: Ctrl+A", "Select all"),
        ("Grid: double-click", "View a cell's full value"),
        ("Grid: header click", "Sort (asc → desc → off)"),
    ];
    egui::Window::new("KEYBOARD SHORTCUTS")
        .open(open)
        .resizable(false)
        .collapsible(false)
        .show(ctx, |ui| {
            egui::Grid::new("keys")
                .num_columns(2)
                .striped(true)
                .spacing([16.0, 4.0])
                .show(ui, |ui| {
                    for (k, d) in rows {
                        ui.label(
                            RichText::new(k)
                                .font(theme::mono(12.5))
                                .color(Theme::current(ui.ctx()).accent),
                        );
                        ui.label(d);
                        ui.end_row();
                    }
                });
        });
}

fn welcome_text(first_run: bool) -> String {
    let mut s = String::from(
        "-- DBlazar // SQL Server + PostgreSQL + SQLite\n\
         -- Ctrl+Enter runs the statement at the caret, F5 runs everything, Ctrl+Space completes.\n",
    );
    if first_run {
        s.push_str("-- Start by adding a connection (Connection → Manage connections…).\n");
    }
    s.push('\n');
    s
}

#[cfg(test)]
mod tests;

impl eframe::App for DBlazarApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        DBlazarApp::ui(self, ui);
    }

    fn on_exit(&mut self) {
        DBlazarApp::on_exit(self);
    }
}
