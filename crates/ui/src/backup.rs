//! "Back up database" and "Restore database". The work happens in a [`Job`]; closing the window
//! leaves it running, and the status bar shows it until it is done.

use std::path::Path;

use egui::{RichText, Ui};
use uuid::Uuid;

use dblazar_core::Dialect;
use dblazar_db::backup::{Job, JobError, JobEvent, JobOutput, JobSpec, extension, suggested_name};
use dblazar_db::{ConnectTarget, Notify, ProfileKind};

use crate::tabs::QueryTab;
use crate::theme::{self, Theme};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Backup,
    Restore,
}

struct Run {
    job: Job,
    fraction: Option<f32>,
    text: String,
    stopping: bool,
}

pub struct BackupDialog {
    pub open: bool,
    mode: Mode,
    target: ConnectTarget,
    notify: Notify,
    /// The database to back up, or the one to create or replace (SQLite: a file).
    database: String,
    /// The name taken from the backup file; not taken again once the user changes it.
    named_by_file: String,
    file: String,
    /// Overwrite the file, or replace the database.
    confirmed: bool,
    owners: bool,
    /// SQL Server: its backup folder and the files there.
    folder: Option<String>,
    server_files: Vec<String>,
    look: Option<Job>,
    inspect: Option<Job>,
    contents: Option<Result<String, String>>,
    /// Does the local file that would be written exist? (looked up only when its name changes)
    exists: (String, bool),
    run: Option<Run>,
    result: Option<Result<String, String>>,
}

/// What the app has to do or tell once a job ends.
pub enum Outcome {
    /// `database` holds other data now.
    Restored { profile: Uuid, database: String },
    /// It ended while the window was closed.
    Toast { text: String, error: bool },
}

impl BackupDialog {
    /// `target.database` is the tab's current database.
    pub fn new(mode: Mode, target: ConnectTarget, notify: Notify) -> BackupDialog {
        let database = match (&target.profile.kind, mode) {
            (ProfileKind::Sqlite { path, .. }, _) => path.clone(),
            (_, Mode::Backup) => target.database.clone().unwrap_or_default(),
            // Filled in from the backup.
            (_, Mode::Restore) => String::new(),
        };
        let look = (target.profile.dialect() == Dialect::MsSql)
            .then(|| Job::start(target.clone(), JobSpec::ServerFiles, notify.clone()));
        BackupDialog {
            open: true,
            mode,
            target,
            notify,
            named_by_file: database.clone(),
            database,
            file: String::new(),
            confirmed: false,
            owners: true,
            folder: None,
            server_files: Vec::new(),
            look,
            inspect: None,
            contents: None,
            exists: Default::default(),
            run: None,
            result: None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.run.is_some()
    }

    /// `BACKUP 45%` for the status bar.
    pub fn status(&self) -> Option<String> {
        let r = self.run.as_ref()?;
        let what = match self.mode {
            Mode::Backup => "BACKUP",
            Mode::Restore => "RESTORE",
        };
        Some(match r.fraction {
            Some(f) => format!("{what} {:.0}%", f * 100.0),
            None => format!("{what} …"),
        })
    }

    fn dialect(&self) -> Dialect {
        self.target.profile.dialect()
    }

    fn start(&self, spec: JobSpec) -> Job {
        Job::start(self.target.clone(), spec, self.notify.clone())
    }

    fn suggest_server_file(&mut self) {
        if let (Mode::Backup, Some(f)) = (self.mode, &self.folder) {
            self.file = format!("{f}{}", suggested_name(&self.database, Dialect::MsSql));
        }
    }

    fn inspect_file(&mut self) {
        self.contents = None;
        self.confirmed = false;
        self.inspect = (!self.file.trim().is_empty()).then(|| {
            self.start(JobSpec::Inspect {
                file: self.file.trim().to_string(),
            })
        });
    }

    /// Take in what the jobs report. Call every frame, also while the window is closed.
    pub fn poll(&mut self) -> Option<Outcome> {
        while let Some(e) = self.look.as_mut().and_then(Job::try_recv) {
            if let JobEvent::Done(r) = e {
                self.look = None;
                // Without a list the user can still type a path.
                if let Ok(JobOutput::ServerFiles { folder, backups }) = r {
                    self.folder = folder;
                    self.server_files = backups;
                    if self.file.is_empty() {
                        self.suggest_server_file();
                    }
                }
            }
        }
        while let Some(e) = self.inspect.as_mut().and_then(Job::try_recv) {
            if let JobEvent::Done(r) = e {
                self.inspect = None;
                self.contents = Some(match r {
                    Ok(JobOutput::Contents { database, text }) => {
                        if let Some(d) = database.filter(|_| self.database == self.named_by_file) {
                            self.database = d.clone();
                            self.named_by_file = d;
                        }
                        Ok(text)
                    }
                    Ok(_) => Ok(String::new()),
                    Err(e) => Err(e.to_string()),
                });
            }
        }
        while let Some(e) = self.run.as_mut().and_then(|r| r.job.try_recv()) {
            match e {
                JobEvent::Progress { fraction, text } => {
                    if let Some(r) = &mut self.run {
                        r.fraction = fraction;
                        r.text = text;
                    }
                }
                JobEvent::Done(r) => return self.finished(r),
            }
        }
        None
    }

    fn finished(&mut self, r: Result<JobOutput, JobError>) -> Option<Outcome> {
        self.run = None;
        self.confirmed = false;
        self.exists = Default::default();
        let restored = r.is_ok() && self.mode == Mode::Restore;
        let result = match r {
            Ok(JobOutput::Finished(m)) => Ok(m),
            Ok(_) => Ok("Done.".into()),
            Err(JobError::Canceled) if self.mode == Mode::Restore => Err("Stopped. Nothing was changed.".into()),
            Err(e) => Err(e.to_string()),
        };
        self.result = Some(result.clone());
        if restored {
            return Some(Outcome::Restored {
                profile: self.target.profile.id,
                database: self.database.trim().to_string(),
            });
        }
        (!self.open).then_some(match result {
            Ok(text) => Outcome::Toast { text, error: false },
            Err(text) => Outcome::Toast { text, error: true },
        })
    }

    #[cfg(test)]
    pub fn result(&self) -> Option<&Result<String, String>> {
        self.result.as_ref()
    }

    #[cfg(test)]
    pub fn contents(&self) -> Option<&Result<String, String>> {
        self.contents.as_ref()
    }

    #[cfg(test)]
    pub fn file(&self) -> &str {
        &self.file
    }

    /// The databases of this connection that some tab has listed.
    pub fn databases_of<'t>(&self, tabs: &'t [QueryTab]) -> &'t [String] {
        tabs.iter()
            .filter_map(|t| t.conn.as_ref())
            .find(|c| c.profile_id == self.target.profile.id && !c.databases.is_empty())
            .map_or(&[], |c| &c.databases)
    }

    /// The finished message, for a toast when the window is closed.
    pub fn message(&self) -> Option<&str> {
        self.result.as_ref().and_then(|r| r.as_deref().ok())
    }

    /// Would the job write over something?
    fn collides(&mut self, databases: &[String]) -> bool {
        let name = match self.mode {
            Mode::Backup => self.file.trim(),
            Mode::Restore => self.database.trim(),
        }
        .to_string();
        match (self.mode, self.dialect()) {
            (Mode::Backup, Dialect::MsSql) => self.server_files.contains(&name),
            (Mode::Restore, Dialect::MsSql) => databases.iter().any(|d| d.eq_ignore_ascii_case(&name)),
            (Mode::Restore, Dialect::Postgres) => databases.contains(&name),
            _ => {
                if self.exists.0 != name {
                    self.exists = (name.clone(), Path::new(&name).is_file());
                }
                self.exists.1
            }
        }
    }

    fn begin(&mut self) {
        let (database, file) = (self.database.trim().to_string(), self.file.trim().to_string());
        let spec = match self.mode {
            Mode::Backup => JobSpec::Backup {
                database,
                file,
                overwrite: self.confirmed,
            },
            Mode::Restore => JobSpec::Restore {
                file,
                database,
                replace: self.confirmed,
                owners: self.owners,
            },
        };
        self.result = None;
        self.run = Some(Run {
            job: self.start(spec),
            fraction: None,
            text: "Connecting…".into(),
            stopping: false,
        });
    }

    /// `databases` are those of the connection, as far as known.
    pub fn show(&mut self, ctx: &egui::Context, databases: &[String]) {
        if !self.open {
            return;
        }
        let t = Theme::current(ctx);
        let mut open = true;
        let title = match self.mode {
            Mode::Backup => "BACK UP DATABASE",
            Mode::Restore => "RESTORE DATABASE",
        };
        egui::Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(620.0)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                ui.set_width(620.0);
                theme::hud_label(ui, &t, &self.target.profile.name);
                ui.add_space(4.0);
                ui.add_enabled_ui(self.run.is_none(), |ui| {
                    egui::Grid::new("backup-form")
                        .num_columns(2)
                        .spacing([12.0, 8.0])
                        .min_col_width(90.0)
                        .show(ui, |ui| match self.mode {
                            Mode::Backup => self.backup_form(ui, &t, databases),
                            Mode::Restore => self.restore_form(ui, &t),
                        });
                });
                ui.add_space(6.0);
                self.footer(ui, &t, databases);
            });
        // The Close button may have cleared it meanwhile.
        self.open &= open;
    }

    fn backup_form(&mut self, ui: &mut Ui, t: &Theme, databases: &[String]) {
        ui.label("Database");
        if self.dialect() == Dialect::Sqlite {
            ui.add(egui::Label::new(RichText::new(&self.database).color(t.text_dim)).truncate());
        } else {
            let before = self.database.clone();
            let combo = egui::ComboBox::from_id_salt("backup-db")
                .selected_text(RichText::new(&self.database).strong())
                .width(250.0)
                .height(420.0)
                .show_ui(ui, |ui| {
                    for d in databases {
                        ui.selectable_value(&mut self.database, d.clone(), d);
                    }
                });
            let _ = combo.response.accessible_name("Database to back up");
            if self.database != before {
                self.suggest_server_file();
            }
        }
        ui.end_row();

        ui.label("Save to");
        ui.horizontal(|ui| {
            if self.file_field(ui) {
                self.confirmed = false;
            }
            if self.dialect() != Dialect::MsSql && ui.button("Browse…").clicked() {
                let name = match &self.target.profile.kind {
                    ProfileKind::Sqlite { path, .. } => Path::new(path)
                        .file_stem()
                        .map_or_else(|| "database".into(), |s| s.to_string_lossy().into_owned()),
                    _ => self.database.clone(),
                };
                if let Some(f) = rfd::FileDialog::new()
                    .add_filter("Backup", &[extension(self.dialect())])
                    .set_file_name(suggested_name(&name, self.dialect()))
                    .save_file()
                {
                    self.file = f.to_string_lossy().into_owned();
                    // The file dialog has asked about overwriting already.
                    self.confirmed = f.exists();
                    self.result = None;
                }
            }
        });
        ui.end_row();
        self.server_note(ui, t);
    }

    fn restore_form(&mut self, ui: &mut Ui, t: &Theme) {
        ui.label("Backup file");
        ui.horizontal(|ui| {
            if self.file_field(ui) {
                self.inspect_file();
            }
            if self.dialect() == Dialect::MsSql {
                let mut pick = None;
                let combo = egui::ComboBox::from_id_salt("server-files")
                    .selected_text("Choose…")
                    .width(100.0)
                    .height(420.0)
                    .show_ui(ui, |ui| {
                        if self.server_files.is_empty() {
                            ui.label(RichText::new("No .bak files in the server's backup folder").color(t.text_faint));
                        }
                        let skip = self.folder.as_deref().map_or(0, str::len);
                        for f in &self.server_files {
                            if ui
                                .selectable_label(*f == self.file, f.get(skip..).unwrap_or(f))
                                .clicked()
                            {
                                pick = Some(f.clone());
                            }
                        }
                    });
                let _ = combo.response.accessible_name("Backups on the server");
                if let Some(f) = pick {
                    self.file = f;
                    self.inspect_file();
                }
            } else if ui.button("Browse…").clicked()
                && let Some(f) = rfd::FileDialog::new()
                    .add_filter("Backup", restore_extensions(self.dialect()))
                    .add_filter("All files", &["*"])
                    .pick_file()
            {
                self.file = f.to_string_lossy().into_owned();
                self.inspect_file();
            }
        });
        ui.end_row();
        self.server_note(ui, t);

        if self.inspect.is_some() || self.contents.is_some() {
            ui.label("");
            match &self.contents {
                None => {
                    ui.spinner();
                }
                Some(Ok(c)) => {
                    ui.add(egui::Label::new(RichText::new(c).color(t.ok)).wrap());
                }
                Some(Err(e)) => {
                    ui.add(egui::Label::new(RichText::new(e).color(t.danger)).wrap());
                }
            }
            ui.end_row();
        }

        let sqlite = self.dialect() == Dialect::Sqlite;
        let l = ui.label("Restore as");
        let field = egui::TextEdit::singleline(&mut self.database)
            .desired_width(if sqlite { 420.0 } else { 250.0 })
            .hint_text(if sqlite { "database file" } else { "database name" });
        if ui.add(field).labelled_by(l.id).changed() {
            self.confirmed = false;
            self.result = None;
        }
        ui.end_row();

        if self.dialect() == Dialect::Postgres {
            ui.label("");
            ui.checkbox(&mut self.owners, "Owners and permissions")
                .on_hover_text("Needs the same roles on this server. Without it, everything belongs to you.");
            ui.end_row();
        }
    }

    /// Returns true when the user finished changing the path.
    fn file_field(&mut self, ui: &mut Ui) -> bool {
        let edit = egui::TextEdit::singleline(&mut self.file).desired_width(400.0);
        let r = ui.add(edit);
        let changed = r.changed();
        let left = r.lost_focus();
        let _ = r.accessible_name("Backup file path");
        if changed {
            self.confirmed = false;
            self.result = None;
            // What it said about the previous file no longer holds.
            self.contents = None;
            self.inspect = None;
        }
        match self.mode {
            Mode::Backup => changed,
            Mode::Restore => left && self.contents.is_none() && self.inspect.is_none(),
        }
    }

    fn server_note(&self, ui: &mut Ui, t: &Theme) {
        if let ProfileKind::MsSql(s) = &self.target.profile.kind {
            ui.label("");
            let host = dblazar_db::profile::parse_server(&s.server, s.port).host;
            let text = format!("A path on the server ({host}): SQL Server itself reads and writes the file.");
            ui.label(RichText::new(text).small().color(t.text_faint));
            ui.end_row();
        }
    }

    fn footer(&mut self, ui: &mut Ui, t: &Theme, databases: &[String]) {
        if let Some(r) = &mut self.run {
            ui.add(egui::Label::new(RichText::new(&r.text).color(t.text_dim)).truncate());
            ui.horizontal(|ui| {
                let bar = egui::ProgressBar::new(r.fraction.unwrap_or(0.0))
                    .desired_width(500.0)
                    .fill(t.accent.gamma_multiply(0.6));
                ui.add(if r.fraction.is_some() {
                    bar.show_percentage()
                } else {
                    bar.animate(true)
                });
                if ui.add_enabled(!r.stopping, egui::Button::new("Stop")).clicked() {
                    r.stopping = true;
                    r.job.cancel();
                }
            });
            let hint = "You can close this window; the status bar shows the progress.";
            ui.label(RichText::new(hint).small().color(t.text_faint));
            return;
        }

        let collides = self.collides(databases);
        if collides {
            let text = match (self.mode, self.dialect()) {
                (Mode::Backup, _) => "Overwrite the existing file".to_string(),
                (Mode::Restore, Dialect::Sqlite) => "Replace everything in the existing database file".into(),
                (Mode::Restore, _) => format!(
                    "Replace the existing database {}. Everyone using it is disconnected.",
                    self.database.trim()
                ),
            };
            ui.checkbox(&mut self.confirmed, RichText::new(text).color(t.warn));
            if self.mode == Mode::Restore {
                let safe = if self.dialect() == Dialect::Sqlite {
                    "It changes only when the whole backup has been read without errors."
                } else {
                    "The old one stays until the restore has succeeded, so the server needs room for both."
                };
                ui.label(RichText::new(safe).small().color(t.text_faint));
            }
        }
        if let Some(r) = &self.result {
            let (text, color) = match r {
                Ok(m) => (m, t.ok),
                Err(e) => (e, t.danger),
            };
            egui::ScrollArea::vertical().max_height(160.0).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
            });
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let ready = !self.file.trim().is_empty()
                && !self.database.trim().is_empty()
                && (self.confirmed || !collides)
                && !matches!(self.contents, Some(Err(_)));
            let danger = collides && self.mode == Mode::Restore;
            let label = match self.mode {
                Mode::Backup => "Back up",
                Mode::Restore if danger => "Replace",
                Mode::Restore => "Restore",
            };
            let fill = if danger { t.danger } else { t.accent };
            let go = egui::Button::new(RichText::new(label).color(t.on_accent)).fill(fill);
            if ui.add_enabled(ready, go).clicked() {
                self.begin();
            }
            if ui.button("Close").clicked() {
                self.open = false;
            }
        });
    }
}

fn restore_extensions(d: Dialect) -> &'static [&'static str] {
    match d {
        Dialect::MsSql => &["bak"],
        Dialect::Postgres => &["dump", "backup", "pgdump"],
        Dialect::Sqlite => &["db", "sqlite", "sqlite3", "db3", "bak"],
    }
}
