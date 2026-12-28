//! End-to-end tests of the real app, driven through egui_kittest. They use a temporary
//! data directory and a SQLite file, so they need no server. The `#[ignore]`d ones render
//! screenshots (GPU) or talk to a live SQL Server:
//!
//!   cargo test -p dblazar-ui --lib app::tests -- --ignored --nocapture

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};

use super::*;
use dblazar_db::{ConnectionProfile, MemorySecrets, ProfileKind};

pub(crate) const SAMPLE_SQL: &str = "\
create table users(id integer primary key, name text not null, email text, city text);
create table orders(id integer primary key, user_id integer references users(id), total real, placed_at text, status text);
with recursive n(i) as (select 1 union all select i+1 from n where i < 2000)
insert into users select i, 'user ' || i, 'user' || i || '@example.com',
  case i % 4 when 0 then 'Karachi' when 1 then 'Lahore' when 2 then 'Islamabad' else 'Jhelum' end from n;
with recursive n(i) as (select 1 union all select i+1 from n where i < 300000)
insert into orders select i, 1 + i % 2000, round((i % 977) * 1.37, 2), date('2024-01-01', '+' || (i % 365) || ' days'),
  case i % 3 when 0 then 'paid' when 1 then 'shipped' else 'pending' end from n;
select o.id, u.name, u.city, o.total, o.placed_at, o.status from orders o join users u on u.id = o.user_id;
";

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dblazar-ui-{tag}-{}", Uuid::new_v4()));
    let _ = std::fs::create_dir_all(&d);
    d
}

/// A data dir with one SQLite profile pointing at `db` (created on connect).
fn data_dir_with_sqlite(tag: &str) -> (PathBuf, Uuid, PathBuf) {
    let dir = temp_dir(tag);
    let db = dir.join("sample.db");
    let mut p = ConnectionProfile::new_sqlite("sample", &db.to_string_lossy());
    if let ProfileKind::Sqlite { create, .. } = &mut p.kind {
        *create = true;
    }
    p.color = Some(crate::connections::TAG_COLORS[0]);
    let id = p.id;
    let _ = ProfileStore::new(dir.join("connections.json")).save(&[p]);
    (dir, id, db)
}

/// Run `sql` on a database file from outside the app.
fn run_outside(path: &Path, sql: &str) {
    let mut p = ConnectionProfile::new_sqlite("outside", &path.to_string_lossy());
    if let ProfileKind::Sqlite { create, .. } = &mut p.kind {
        *create = true;
    }
    let target = ConnectTarget {
        profile: p,
        password: None,
        database: None,
    };
    let s = Session::open(target, Arc::new(|| {}));
    s.execute(sql.into(), 1);
    loop {
        match s.recv_timeout(Duration::from_secs(10)) {
            Some(Event::QueryDone { outcome, .. }) => {
                assert!(outcome.error.is_none(), "{:?}", outcome.error);
                return;
            }
            Some(_) => {}
            None => panic!("no answer"),
        }
    }
}

type H<'a> = Harness<'a, Option<DBlazarApp>>;

fn harness<'a>(dir: &Path) -> H<'a> {
    harness_dt(dir, 1.0 / 4.0)
}

/// A harness whose frames are `dt` seconds apart (animations need real frame steps).
fn harness_dt<'a>(dir: &Path, dt: f32) -> H<'a> {
    let paths = AppPaths {
        data_dir: dir.to_path_buf(),
    };
    let mut h = Harness::builder()
        .with_size(egui::vec2(1440.0, 900.0))
        .with_step_dt(dt)
        .build_ui_state(
            move |ui, st: &mut Option<DBlazarApp>| {
                let app = st.get_or_insert_with(|| {
                    DBlazarApp::new(ui.ctx(), paths.clone(), Box::new(MemorySecrets::default()))
                });
                app.ui(ui);
            },
            None,
        );
    h.step();
    h
}

fn app<'h>(h: &'h mut H<'_>) -> &'h mut DBlazarApp {
    match h.state_mut() {
        Some(a) => a,
        None => panic!("app not created"),
    }
}

/// Step frames until `cond` holds (workers run on their own threads).
fn wait(h: &mut H<'_>, what: &str, secs: u64, mut cond: impl FnMut(&DBlazarApp) -> bool) {
    let start = Instant::now();
    loop {
        h.step();
        if h.state().as_ref().is_some_and(&mut cond) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(secs),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn connect_and_load_sample(h: &mut H<'_>, pid: Uuid) {
    app(h).conn_mgr.open = false;
    app(h).connect_tab(0, pid, None);
    wait(h, "connection", 20, |a| {
        a.tabs()
            .first()
            .and_then(|t| t.conn.as_ref())
            .is_some_and(|c| c.status == ConnStatus::Ready)
    });
    app(h).tabs[0].editor.text = SAMPLE_SQL.to_string();
    app(h).run(0, RunRequest::All);
    wait(h, "query", 60, |a| {
        a.tabs().first().is_some_and(|t| t.results.is_some())
    });
    app(h).refresh_schema();
    wait(h, "schema", 20, |a| {
        a.schemas
            .values()
            .any(|e| matches!(e, SchemaEntry::Ready(i) if i.lookup(None, "orders").is_some()))
    });
}

#[test]
fn sqlite_end_to_end_big_result_and_schema() {
    let (dir, pid, _) = data_dir_with_sqlite("e2e");
    let mut h = harness(&dir);
    connect_and_load_sample(&mut h, pid);
    let tab = &app(&mut h).tabs[0];
    let r = tab.results.as_ref();
    assert!(r.is_some_and(|r| r.ok), "{:?}", r.map(|r| r.messages.clone()));
    let rows = r.and_then(|r| r.grids.first()).map(|g| g.set.row_count());
    assert_eq!(rows, Some(300_000));
    // a few frames of the 300k-row grid must stay fast
    let t0 = Instant::now();
    for _ in 0..30 {
        h.step();
    }
    let per_frame = t0.elapsed() / 30;
    assert!(per_frame < Duration::from_millis(60), "frame took {per_frame:?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn typing_in_the_editor_opens_scoped_completion() {
    let (dir, pid, _) = data_dir_with_sqlite("complete");
    let mut h = harness(&dir);
    connect_and_load_sample(&mut h, pid);
    let ctx = h.ctx.clone();
    let text = "select * from orders o where o";
    {
        let a = app(&mut h);
        a.tabs[0].editor.text = text.to_string();
        a.tabs[0].editor.set_caret(&ctx, text.chars().count());
        a.tabs[0].editor.request_focus();
    }
    h.step();
    h.step();
    h.event(egui::Event::Text(".".into()));
    h.step();
    h.step();
    let labels = app(&mut h).tabs[0].editor.completion_labels();
    assert!(
        labels.contains(&"placed_at".to_string()) && labels.contains(&"total".to_string()),
        "{labels:?}"
    );
    assert!(
        !labels.contains(&"email".to_string()),
        "only the alias's table: {labels:?}"
    );
    // Tab accepts the first suggestion
    let first = labels.first().cloned().unwrap_or_default();
    std::thread::sleep(Duration::from_millis(120));
    h.key_press(egui::Key::Tab);
    h.step();
    h.step();
    assert_eq!(app(&mut h).tabs[0].editor.text, format!("{text}.{first}"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn smooth_caret_glides_on_moves_and_snaps_on_typing() {
    let dir = temp_dir("caret");
    let mut h = harness_dt(&dir, 1.0 / 60.0);
    let ctx = h.ctx.clone();
    {
        let a = app(&mut h);
        a.tabs[0].editor.text = "select alpha, beta, gamma from orders".into();
        a.tabs[0].editor.set_caret(&ctx, 0);
        a.tabs[0].editor.request_focus();
    }
    h.run_steps(4);
    let caret = |h: &mut H<'_>| app(h).tabs[0].editor.caret_anim_state();
    let (pos, start) = caret(&mut h);
    assert_eq!(pos, Some(start), "settled at column 0 before any move");

    // End: one 60 Hz frame later the drawn caret is part-way, then it arrives.
    h.key_press(egui::Key::End);
    h.step();
    let (pos, target) = caret(&mut h);
    let x = pos.map_or(f32::NAN, |p| p.x);
    assert!(x > start.x && x < target.x, "mid-glide: {start:?} -> {x} -> {target:?}");
    h.run_steps(12);
    assert_eq!(caret(&mut h).0, Some(target), "arrived");

    // Ctrl+Shift+Left grows a selection and the caret glides back with it.
    h.key_press_modifiers(egui::Modifiers::CTRL | egui::Modifiers::SHIFT, egui::Key::ArrowLeft);
    h.step();
    let (pos, word) = caret(&mut h);
    let x = pos.map_or(f32::NAN, |p| p.x);
    assert!(x < target.x && x > word.x, "selection head mid-glide: {x} vs {word:?}");
    assert!(app(&mut h).tabs[0].editor.selected_range(&ctx).is_some());
    h.run_steps(12);

    // Typing replaces the selection and the caret snaps — it never trails typed text.
    h.event(egui::Event::Text("x".into()));
    h.step();
    let (pos, target) = caret(&mut h);
    assert_eq!(pos, Some(target), "typing snaps");
    let text = app(&mut h).tabs[0].editor.text.clone();
    assert!(text.ends_with("from x"), "{text:?}");

    // Setting off: egui draws the caret, DBlazar's animation is idle.
    app(&mut h).settings.smooth_caret = false;
    h.key_press(egui::Key::Home);
    h.step();
    assert_eq!(caret(&mut h).0, None);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn files_open_save_keep_encoding_and_dirty_state() {
    let dir = temp_dir("files");
    let f = dir.join("script.sql");
    std::fs::write(&f, crate::files::encode("select 1\r\n", Encoding::Utf16Le)).ok();
    let mut h = harness(&dir);
    app(&mut h).open_files(std::slice::from_ref(&f));
    h.step();
    let a = app(&mut h);
    let idx = a.active;
    assert_eq!(a.tabs[idx].editor.text, "select 1\n");
    assert!(!a.tabs[idx].dirty());
    a.tabs[idx].editor.text.push_str("select 2\n");
    assert!(a.tabs[idx].dirty());
    assert!(a.save_tab(idx, false));
    assert!(!a.tabs[idx].dirty());
    let raw = std::fs::read(&f).unwrap_or_default();
    assert!(raw.starts_with(&[0xFF, 0xFE]), "UTF-16 kept");
    assert_eq!(crate::files::decode(&raw).0, "select 1\r\nselect 2\r\n", "CRLF kept");
    // opening the same file again just switches to its tab
    let before = a.tabs.len();
    a.open_files(std::slice::from_ref(&f));
    assert_eq!(a.tabs.len(), before);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn session_restores_tabs_and_unsaved_text() {
    let (dir, pid, _) = data_dir_with_sqlite("restore");
    {
        let mut h = harness(&dir);
        let a = app(&mut h);
        a.tabs[0].editor.text = "-- unsaved work\nselect 42".into();
        a.tabs[0].wanted_profile = Some(pid);
        a.new_tab(None, "select 'second'".into());
        a.on_exit();
    }
    let mut h = harness(&dir);
    let a = app(&mut h);
    assert_eq!(a.tabs.len(), 2);
    assert_eq!(a.tabs[0].editor.text, "-- unsaved work\nselect 42");
    assert_eq!(a.tabs[0].profile_id(), Some(pid));
    assert_eq!(a.tabs[1].editor.text, "select 'second'");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn closing_a_dirty_tab_asks_first() {
    let dir = temp_dir("close");
    let mut h = harness(&dir);
    let a = app(&mut h);
    a.tabs[0].editor.text = "edited".into();
    a.tabs[0].path = Some(dir.join("x.sql"));
    a.close_tab(0, false);
    assert!(a.confirm_close.is_some(), "asks before discarding");
    assert_eq!(a.tabs.len(), 1);
    a.close_tab(0, true);
    assert_eq!(a.tabs.len(), 1, "a fresh tab replaces the last one");
    let _ = std::fs::remove_dir_all(dir);
}

/// Wait for the dialog's job; returns its message.
fn wait_backup(h: &mut H<'_>) -> Result<String, String> {
    let mut last = None;
    wait(h, "the backup job", 60, |a| {
        last = a.backup.as_ref().and_then(|b| b.result().cloned());
        last.is_some()
    });
    last.unwrap_or(Err("no result".into()))
}

/// Pick an entry of the Connection menu.
fn connection_menu(h: &mut H<'_>, item: &str) {
    h.get_by_role_and_label(egui::accesskit::Role::Button, "Connection")
        .click();
    h.run_steps(3);
    h.get_by_label(item).click();
    h.run_steps(3);
}

fn type_into(h: &mut H<'_>, field: &str, text: &str) {
    h.get_by_label(field).focus();
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.event(egui::Event::Text(text.into()));
    h.run_steps(2);
}

fn count_orders(h: &mut H<'_>) -> Option<String> {
    app(h).tabs[0].results = None;
    app(h).tabs[0].editor.text = "select count(*) from orders".into();
    app(h).run(0, RunRequest::All);
    wait(h, "count", 30, |a| a.tabs()[0].results.is_some());
    let r = app(h).tabs[0].results.as_ref()?;
    r.grids.first()?.set.cell(0, 0).map(str::to_string)
}

#[test]
fn backup_and_restore_through_the_dialogs() {
    let (dir, pid, _) = data_dir_with_sqlite("backup-ui");
    let mut h = harness(&dir);
    connect_and_load_sample(&mut h, pid);
    let before = count_orders(&mut h);
    let file = dir.join("copy.db");
    let file = file.to_string_lossy();

    connection_menu(&mut h, "Back up database…");
    type_into(&mut h, "Backup file path", &file);
    h.get_by_label("Back up").click();
    let r = wait_backup(&mut h);
    assert!(r.as_ref().is_ok_and(|m| m.contains("Backed up")), "{r:?}");
    // The file exists now, so doing it again takes a tick first.
    h.run_steps(3);
    assert!(h.get_by_label("Back up").accesskit_node().is_disabled());
    h.get_by_label("Overwrite the existing file").click();
    h.run_steps(3);
    assert!(!h.get_by_label("Back up").accesskit_node().is_disabled());
    h.get_by_label("Close").click();
    h.run_steps(3);
    assert!(h.query_by_label("Backup file path").is_none(), "closed");

    app(&mut h).tabs[0].editor.text = "delete from orders; drop table users".into();
    app(&mut h).tabs[0].results = None;
    app(&mut h).run(0, RunRequest::All);
    wait(&mut h, "delete", 30, |a| a.tabs()[0].results.is_some());
    assert_eq!(count_orders(&mut h).as_deref(), Some("0"));

    connection_menu(&mut h, "Restore database…");
    type_into(&mut h, "Backup file path", &file);
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    // The profile's own file is the target, and it exists: no restore without the tick.
    assert!(h.get_by_label("Replace").accesskit_node().is_disabled());
    h.get_by_label_contains("Replace everything").click();
    wait(&mut h, "what the file holds", 20, |a| {
        a.backup.as_ref().is_some_and(|b| b.contents().is_some())
    });
    h.run_steps(2);
    h.get_by_label("Replace").click();
    let r = wait_backup(&mut h);
    assert!(r.as_ref().is_ok_and(|m| m.starts_with("Restored")), "{r:?}");
    assert_eq!(count_orders(&mut h), before, "the open tab sees the restored rows");
    wait(&mut h, "the schema to come back", 20, |a| {
        a.schemas
            .values()
            .any(|e| matches!(e, SchemaEntry::Ready(i) if i.lookup(None, "users").is_some()))
    });
    let _ = std::fs::remove_dir_all(dir);
}

// ------------------------------------------------------------------ screenshots

fn shots_dir() -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/ui-shots");
    let _ = std::fs::create_dir_all(&d);
    d
}

fn save_shot(h: &mut H<'_>, name: &str) {
    match h.render() {
        Ok(img) => {
            let p = shots_dir().join(format!("{name}.png"));
            match img.save(&p) {
                Ok(()) => println!("screenshot: {}", p.display()),
                Err(e) => println!("could not save {name}: {e}"),
            }
        }
        Err(e) => println!("render failed for {name}: {e}"),
    }
}

#[test]
#[ignore = "renders with the GPU; run with --ignored"]
fn screenshots_sqlite() {
    let (dir, pid, _) = data_dir_with_sqlite("shots");
    let mut h = harness(&dir);
    connect_and_load_sample(&mut h, pid);
    let ctx = h.ctx.clone();
    let text = "-- 300k orders joined to users\nselect o.id, u.name, u.city, o.total, o.placed_at, o.status\nfrom orders o\njoin users u on u.id = o.user_id\nwhere o";
    {
        let a = app(&mut h);
        a.sidebar.expanded.insert("main.orders".into());
        a.tabs[0].editor.text = text.to_string();
        a.tabs[0].editor.set_caret(&ctx, text.chars().count());
        a.tabs[0].editor.request_focus();
        if let Some(r) = a.tabs[0].results.as_mut() {
            r.tab = crate::tabs::ResultsTab::Set(0);
        }
    }
    h.step();
    h.event(egui::Event::Text(".".into()));
    h.run_steps(4);
    save_shot(&mut h, "01-neon-night-sqlite");
    for th in ["synthwave", "matrix", "daylight", "graphite"] {
        app(&mut h).settings.theme = th.into();
        h.run_steps(3);
        save_shot(&mut h, &format!("02-theme-{th}"));
    }
    app(&mut h).settings.theme = theme::DEFAULT_THEME.into();
    h.run_steps(3);
    // tab context menu, then the inline rename
    let title = app(&mut h).tabs[0].display_title();
    h.get_by_label(&title).click_secondary();
    h.run_steps(3);
    save_shot(&mut h, "04-tab-context-menu");
    h.get_by_label_contains("Rename tab").click();
    h.run_steps(3);
    h.event(egui::Event::Text("Orders by city".into()));
    h.run_steps(3);
    save_shot(&mut h, "05-tab-rename");
    h.key_press(egui::Key::Escape);
    h.run_steps(2);
    // editor right-click menu over a selected line
    {
        let a = app(&mut h);
        a.tabs[0].editor.text = text.to_string();
        a.tabs[0].editor.request_focus();
    }
    h.run_steps(2);
    app(&mut h).tabs[0].editor.set_selection_for_test(&ctx, 31, 89);
    h.run_steps(2);
    // right-click on the selected line 2 (inside the selection: it stays selected)
    let r = h.get_by_label("SQL editor").rect();
    click_at(&mut h, r.min + egui::vec2(120.0, 24.0), egui::PointerButton::Secondary);
    h.run_steps(3);
    save_shot(&mut h, "06-editor-context-menu");
    h.key_press(egui::Key::Escape);
    h.run_steps(2);
    let a = app(&mut h);
    let p = a.profiles.first().cloned();
    a.conn_mgr.open_for(p.as_ref(), a.secrets.as_ref());
    h.run_steps(4);
    save_shot(&mut h, "03-connection-manager");
    let _ = std::fs::remove_dir_all(dir);
}

/// The smooth caret frozen mid-glide (one 60 Hz frame after the key) and settled.
#[test]
#[ignore = "renders with the GPU; run with --ignored"]
fn screenshots_smooth_caret() {
    let dir = temp_dir("caret-shots");
    let mut h = harness_dt(&dir, 1.0 / 60.0);
    let ctx = h.ctx.clone();
    {
        let a = app(&mut h);
        a.conn_mgr.open = false;
        a.tabs[0].editor.text = "select o.id, u.name, u.city\nfrom orders o\njoin users u on u.id = o.user_id".into();
        a.tabs[0].editor.set_caret(&ctx, 7);
        a.tabs[0].editor.request_focus();
    }
    h.run_steps(6);
    h.key_press(egui::Key::End);
    h.step();
    save_shot(&mut h, "06-caret-mid-glide-end");
    h.run_steps(12);
    h.key_press(egui::Key::Home);
    h.run_steps(12);
    h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::ArrowDown);
    h.run_steps(12);
    for _ in 0..2 {
        h.key_press_modifiers(egui::Modifiers::CTRL | egui::Modifiers::SHIFT, egui::Key::ArrowRight);
        h.step();
    }
    save_shot(&mut h, "07-selection-mid-glide");
    h.run_steps(12);
    save_shot(&mut h, "08-selection-settled");
    let _ = std::fs::remove_dir_all(dir);
}

/// Live SQL Server: a connection saved in the DBlazar app, named by `DBLAZAR_LIVE_MSSQL`
/// (password from Credential Manager or `DBLAZAR_LIVE_PASSWORD`). Optional: `DBLAZAR_LIVE_DB`
/// (else the profile's database), `DBLAZAR_LIVE_TABLE` (else the first table with columns).
///   set DBLAZAR_LIVE_MSSQL=my-server && cargo test -p dblazar-ui --lib app::tests::screenshots_mssql_live -- --ignored --nocapture
#[test]
#[ignore = "needs a live SQL Server; run with --ignored"]
fn screenshots_mssql_live() {
    let Ok(name) = std::env::var("DBLAZAR_LIVE_MSSQL") else {
        println!("set DBLAZAR_LIVE_MSSQL to the name of a saved SQL Server connection");
        return;
    };
    let target = match dblazar_db::saved_target(&name) {
        Ok(t) => t,
        Err(e) => panic!("{e}"),
    };
    let database = std::env::var("DBLAZAR_LIVE_DB").ok();
    let dir = temp_dir("mssql");
    let mut p = target.profile.clone();
    p.save_password = false;
    p.color = Some(crate::connections::TAG_COLORS[1]);
    let pid = p.id;
    let _ = ProfileStore::new(dir.join("connections.json")).save(&[p]);
    let mut h = harness(&dir);
    {
        let a = app(&mut h);
        a.conn_mgr.open = false;
        if let Some(pw) = target.password.clone() {
            a.session_passwords.insert(pid, pw);
        }
        a.connect_tab(0, pid, database.clone());
    }
    wait(&mut h, "mssql connection", 30, |a| {
        a.tabs()[0].conn.as_ref().is_some_and(|c| {
            c.status == ConnStatus::Ready && (database.is_none() || c.database == database) && !c.databases.is_empty()
        })
    });
    let wanted = std::env::var("DBLAZAR_LIVE_TABLE").ok();
    let mut table: Option<(String, Vec<String>)> = None;
    wait(&mut h, "schema", 60, |a| {
        table = a.schemas.values().find_map(|e| match e {
            SchemaEntry::Ready(i) => i
                .tables()
                .iter()
                .find(|t| !t.columns.is_empty() && wanted.as_deref().is_none_or(|w| t.name.eq_ignore_ascii_case(w)))
                .map(|t| (t.name.clone(), t.columns.iter().map(|c| c.name.clone()).collect())),
            _ => None,
        });
        table.is_some()
    });
    let Some((table, columns)) = table else { return };
    let ctx = h.ctx.clone();
    {
        let a = app(&mut h);
        a.tabs[0].editor.text = format!(
            "select top 5000 * from {table};

select * from {table} where"
        );
        let end = a.tabs[0].editor.text.find(';').map_or(0, |i| i + 1);
        a.run(0, RunRequest::Range(0..end));
    }
    wait(&mut h, "mssql query", 60, |a| a.tabs()[0].results.is_some());
    let ok = app(&mut h).tabs[0].results.as_ref().is_some_and(|r| r.ok);
    assert!(
        ok,
        "{:?}",
        app(&mut h).tabs[0].results.as_ref().map(|r| r.messages.clone())
    );
    {
        let a = app(&mut h);
        let n = a.tabs[0].editor.text.chars().count();
        a.tabs[0].editor.set_caret(&ctx, n);
        a.tabs[0].editor.request_focus();
    }
    h.step();
    h.event(egui::Event::Text(" ".into()));
    h.run_steps(4);
    let labels = app(&mut h).tabs[0].editor.completion_labels();
    println!(
        "completion after WHERE: {} items, first: {:?}",
        labels.len(),
        labels.iter().take(5).collect::<Vec<_>>()
    );
    assert!(
        labels.iter().any(|l| columns.iter().any(|c| c.eq_ignore_ascii_case(l))),
        "columns of {table} offered: {labels:?}"
    );
    save_shot(&mut h, "10-mssql-live");
    let _ = std::fs::remove_dir_all(dir);
}

/// One million rows: load, memory, frame time while scrolling, and sort time.
///   cargo test --release -p dblazar-ui --lib app::tests::perf_million_rows -- --ignored --nocapture
#[test]
#[ignore = "benchmark; run in release with --ignored"]
fn perf_million_rows() {
    let (dir, pid, _) = data_dir_with_sqlite("perf");
    let mut h = harness(&dir);
    app(&mut h).conn_mgr.open = false;
    app(&mut h).settings.max_rows = 2_000_000;
    app(&mut h).connect_tab(0, pid, None);
    wait(&mut h, "connection", 20, |a| {
        a.tabs()[0].conn.as_ref().is_some_and(|c| c.status == ConnStatus::Ready)
    });
    app(&mut h).tabs[0].editor.text = "with recursive n(i) as (select 1 union all select i+1 from n where i < 1000000)
select i as id, 'customer ' || i as name, i * 1.5 as amount, date('2024-01-01', '+' || (i % 365) || ' days') as day,
  case i % 3 when 0 then 'paid' when 1 then 'shipped' else 'pending' end as status, hex(randomblob(8)) as token from n"
        .into();
    let t0 = Instant::now();
    app(&mut h).run(0, RunRequest::All);
    wait(&mut h, "1M rows", 120, |a| a.tabs()[0].results.is_some());
    let load = t0.elapsed();
    let (rows, mem) = app(&mut h).tabs[0]
        .results
        .as_ref()
        .and_then(|r| r.grids.first())
        .map(|g| (g.set.row_count(), g.set.memory_bytes()))
        .unwrap_or_default();
    assert_eq!(rows, 1_000_000);
    // frames while jumping through the result (wheel events over the grid)
    let grid_pos = egui::pos2(900.0, 750.0);
    let mut frames = Vec::new();
    for k in 0..120 {
        h.hover_at(grid_pos);
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Page,
            delta: egui::vec2(0.0, if k % 40 < 30 { -400.0 } else { 300.0 }),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
            source: egui::MouseWheelSource::Wheel,
        });
        let f = Instant::now();
        h.step();
        frames.push(f.elapsed());
    }
    frames.sort();
    let median = frames[frames.len() / 2];
    let p95 = frames[frames.len() * 95 / 100];
    let t1 = Instant::now();
    let order = app(&mut h).tabs[0]
        .results
        .as_ref()
        .and_then(|r| r.grids.first())
        .map(|g| g.set.sorted_order(1, false).len())
        .unwrap_or_default();
    let sort = t1.elapsed();
    println!(
        "1M rows x 6 cols: query+transfer {load:?}, result memory {:.1} MB, frame median {median:?} p95 {p95:?}, text sort {sort:?} ({order} rows)",
        mem as f64 / 1_048_576.0
    );
    assert!(p95 < Duration::from_millis(33), "p95 frame {p95:?}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Repro for "queries show no data": 150% scaling, Graphite theme, Ctrl+Enter as a real key.
#[test]
#[ignore = "renders with the GPU; run with --ignored"]
fn repro_select_1_scaled() {
    let (dir, pid, _) = data_dir_with_sqlite("repro");
    let paths = AppPaths { data_dir: dir.clone() };
    let mut h: H<'_> = Harness::builder()
        .with_size(egui::vec2(1200.0, 760.0))
        .with_pixels_per_point(1.5)
        .build_ui_state(
            move |ui, st: &mut Option<DBlazarApp>| {
                let app = st.get_or_insert_with(|| {
                    DBlazarApp::new(ui.ctx(), paths.clone(), Box::new(MemorySecrets::default()))
                });
                app.ui(ui);
            },
            None,
        );
    h.step();
    app(&mut h).conn_mgr.open = false;
    app(&mut h).settings.theme = "graphite".into();
    app(&mut h).connect_tab(0, pid, None);
    wait(&mut h, "connection", 20, |a| {
        a.tabs()[0].conn.as_ref().is_some_and(|c| c.status == ConnStatus::Ready)
    });
    let ctx = h.ctx.clone();
    {
        let a = app(&mut h);
        a.tabs[0].editor.text = "-- comment\n\nselect 1\n\n".into();
        a.tabs[0].editor.set_caret(&ctx, 15);
        a.tabs[0].editor.request_focus();
    }
    h.run_steps(3);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Enter);
    wait(&mut h, "results", 20, |a| a.tabs()[0].results.is_some());
    h.run_steps(3);
    let r = app(&mut h).tabs[0]
        .results
        .as_ref()
        .map(|r| (r.summary.clone(), r.grids.len(), r.tab));
    println!("results: {r:?}");
    save_shot(&mut h, "20-repro-select-1");
    let _ = std::fs::remove_dir_all(dir);
}

/// Regression: Esc (to close the completion popup) used to drop the editor's focus, after
/// which Ctrl+Enter / F5 silently did nothing — "queries show no data".
#[test]
fn esc_closes_popup_keeps_focus_and_run_keys_work_anywhere() {
    let (dir, pid, _) = data_dir_with_sqlite("esc");
    let mut h = harness(&dir);
    connect_and_load_sample(&mut h, pid);
    let ctx = h.ctx.clone();
    let text = "select * from orders o where o";
    {
        let a = app(&mut h);
        a.tabs[0].results = None;
        a.tabs[0].editor.text = text.to_string();
        a.tabs[0].editor.set_caret(&ctx, text.chars().count());
        a.tabs[0].editor.request_focus();
    }
    h.run_steps(2);
    h.event(egui::Event::Text(".".into()));
    h.run_steps(2);
    assert!(!app(&mut h).tabs[0].editor.completion_labels().is_empty(), "popup open");
    h.key_press(egui::Key::Escape);
    h.run_steps(2);
    let editor_id = app(&mut h).tabs[0].editor.id();
    assert!(
        app(&mut h).tabs[0].editor.completion_labels().is_empty(),
        "Esc closed the popup"
    );
    assert!(ctx.memory(|m| m.has_focus(editor_id)), "Esc kept the editor focused");
    // finish the statement and run it with Ctrl+Enter
    h.event(egui::Event::Text("id < 4".into()));
    h.run_steps(2);
    h.key_press(egui::Key::Escape);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Enter);
    wait(&mut h, "Ctrl+Enter results", 20, |a| a.tabs()[0].results.is_some());
    let rows = app(&mut h).tabs[0]
        .results
        .as_ref()
        .and_then(|r| r.grids.first())
        .map(|g| g.set.row_count());
    assert_eq!(rows, Some(3));

    // F5 with nothing focused still runs the tab
    app(&mut h).tabs[0].results = None;
    ctx.memory_mut(|m| m.surrender_focus(editor_id));
    h.run_steps(2);
    assert!(!ctx.memory(|m| m.has_focus(editor_id)));
    h.key_press(egui::Key::F5);
    wait(&mut h, "F5 results", 20, |a| a.tabs()[0].results.is_some());
    let _ = std::fs::remove_dir_all(dir);
}

fn click_at(h: &mut H<'_>, pos: egui::Pos2, button: egui::PointerButton) {
    h.hover_at(pos);
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
    }
}

fn grid_cursor(h: &mut H<'_>) -> Option<(usize, usize)> {
    app(h).tabs[0]
        .results
        .as_ref()
        .and_then(|r| r.grids.first())
        .and_then(crate::grid::GridView::cursor)
}

/// Left/Right in the result grid move the cell and never hand focus to the sidebar or
/// editor (egui moves focus on arrow keys unless the focused widget locks them).
#[test]
fn grid_arrow_keys_keep_focus_in_the_grid() {
    let (dir, pid, _) = data_dir_with_sqlite("gridkeys");
    let mut h = harness(&dir);
    connect_and_load_sample(&mut h, pid);
    let ctx = h.ctx.clone();
    click_at(&mut h, egui::pos2(560.0, 750.0), egui::PointerButton::Primary);
    let start = grid_cursor(&mut h);
    let focused = ctx.memory(|m| m.focused());
    assert!(
        start.is_some() && focused.is_some(),
        "click selected a cell and focused the grid"
    );
    let (r, c) = start.unwrap_or_default();
    // Like a real window: no idle frames between the click and the keys.
    let keys = [
        (egui::Key::ArrowRight, (r, c + 1)),
        (egui::Key::ArrowLeft, (r, c)),
        (egui::Key::ArrowLeft, (r, c.saturating_sub(1))),
        (egui::Key::ArrowLeft, (r, c.saturating_sub(2))),
        (egui::Key::ArrowDown, (r + 1, c.saturating_sub(2))),
        (egui::Key::ArrowUp, (r, c.saturating_sub(2))),
    ];
    for (i, (key, want)) in keys.into_iter().enumerate() {
        h.key_press(key);
        h.step();
        assert_eq!(grid_cursor(&mut h), Some(want), "after key #{i} {key:?}");
        assert_eq!(
            ctx.memory(|m| m.focused()),
            focused,
            "focus left the grid on key #{i} {key:?}"
        );
    }
    // Left at the first column stays there, still focused.
    for _ in 0..c + 3 {
        h.key_press(egui::Key::ArrowLeft);
        h.step();
    }
    assert_eq!(grid_cursor(&mut h), Some((r, 0)));
    assert_eq!(ctx.memory(|m| m.focused()), focused, "focus left the grid at column 0");
    let _ = std::fs::remove_dir_all(dir);
}

/// A menu entry by its label; the accessible name also carries the shortcut ("Cut Ctrl+X").
fn menu_item<'t>(h: &'t H<'_>, label: &'t str) -> egui_kittest::Node<'t> {
    let prefix = format!("{label} ");
    let mut found = h.query_all_by_label_contains(label).filter(|n| {
        let node = n.accesskit_node();
        node.role() == egui::accesskit::Role::Button
            && node.label().is_some_and(|l| l == label || l.starts_with(&prefix))
    });
    match (found.next(), found.next()) {
        (Some(n), None) => n,
        (None, _) => panic!("no menu item {label:?}"),
        (Some(a), Some(b)) => panic!("several menu items {label:?}: {a:?} / {b:?}"),
    }
}

fn editor_menu(h: &mut H<'_>, item: &str) {
    h.get_by_label("SQL editor").click_secondary();
    h.run_steps(2);
    menu_item(h, item).click();
    h.step();
}

/// Text put on the clipboard within the next few frames.
fn copied_text(h: &mut H<'_>) -> Option<String> {
    for _ in 0..4 {
        let t = h.output().platform_output.commands.iter().find_map(|c| match c {
            egui::OutputCommand::CopyText(t) => Some(t.clone()),
            _ => None,
        });
        if t.is_some() {
            return t;
        }
        h.step();
    }
    None
}

/// Right-click in the editor: the usual commands, greyed out when they cannot apply,
/// and the editor keeps the keyboard afterwards.
#[test]
fn editor_right_click_menu_edits_and_runs() {
    let (dir, pid, _) = data_dir_with_sqlite("ctxmenu");
    let mut h = harness(&dir);
    connect_and_load_sample(&mut h, pid);
    let ctx = h.ctx.clone();
    let text = "select id from users where id < 3";
    {
        let a = app(&mut h);
        a.tabs[0].results = None;
        a.tabs[0].editor.text = text.to_string();
        a.tabs[0].editor.set_caret(&ctx, 0);
        a.tabs[0].editor.request_focus();
    }
    h.run_steps(4);
    let editor_id = app(&mut h).tabs[0].editor.id();

    // nothing selected: Cut/Copy/case are greyed out, Paste is not
    h.get_by_label("SQL editor").click_secondary();
    h.run_steps(2);
    for label in ["Cut", "Copy", "Delete", "Make uppercase"] {
        assert!(
            menu_item(&h, label).accesskit_node().is_disabled(),
            "{label} disabled without a selection"
        );
    }
    for label in ["Paste", "Select all", "Run statement", "Run all", "Toggle comment"] {
        assert!(!menu_item(&h, label).accesskit_node().is_disabled(), "{label} enabled");
    }
    h.key_press(egui::Key::Escape);
    h.run_steps(2);

    editor_menu(&mut h, "Select all");
    h.run_steps(2);
    assert_eq!(app(&mut h).tabs[0].editor.selected_range(&ctx), Some(0..text.len()));
    assert!(
        ctx.memory(|m| m.has_focus(editor_id)),
        "the menu hands the keyboard back"
    );

    // a right-click inside the selection keeps it, so Copy copies it
    editor_menu(&mut h, "Copy");
    assert_eq!(copied_text(&mut h).as_deref(), Some(text));
    h.run_steps(2);

    editor_menu(&mut h, "Make uppercase");
    h.run_steps(6); // let egui's undo history settle
    assert_eq!(app(&mut h).tabs[0].editor.text, text.to_uppercase());
    editor_menu(&mut h, "Undo");
    h.run_steps(2);
    assert_eq!(app(&mut h).tabs[0].editor.text, text, "Undo restores the text");
    editor_menu(&mut h, "Redo");
    h.run_steps(2);
    assert_eq!(
        app(&mut h).tabs[0].editor.text,
        text.to_uppercase(),
        "Redo re-applies it"
    );

    editor_menu(&mut h, "Toggle comment");
    h.run_steps(2);
    assert!(app(&mut h).tabs[0].editor.text.starts_with("-- "));
    editor_menu(&mut h, "Toggle comment");
    h.run_steps(2);
    assert_eq!(app(&mut h).tabs[0].editor.text, text.to_uppercase());

    editor_menu(&mut h, "Run selection");
    wait(&mut h, "menu run", 20, |a| a.tabs()[0].results.is_some());
    let rows = app(&mut h).tabs[0]
        .results
        .as_ref()
        .and_then(|r| r.grids.first())
        .map(|g| g.set.row_count());
    assert_eq!(rows, Some(2));

    // Cut removes the selection and puts it on the clipboard
    editor_menu(&mut h, "Cut");
    assert_eq!(copied_text(&mut h), Some(text.to_uppercase()));
    h.run_steps(2);
    assert_eq!(app(&mut h).tabs[0].editor.text, "");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn right_click_rename_tab_esc_cancels_reset_and_restore() {
    let dir = temp_dir("rename");
    {
        let mut h = harness(&dir);
        app(&mut h).conn_mgr.open = false; // no saved connections opens it (modal)
        h.run_steps(2);
        let ctx = h.ctx.clone();
        let default = app(&mut h).tabs[0].display_title();

        // right-click the tab → Rename → type over the selected name → Enter
        h.get_by_label(&default).click_secondary();
        h.run_steps(2);
        h.get_by_label_contains("Rename tab").click();
        h.run_steps(3);
        assert!(app(&mut h).tab_rename.is_some(), "rename started");
        h.event(egui::Event::Text("Monthly report".into()));
        h.run_steps(1);
        h.key_press(egui::Key::Enter);
        h.run_steps(3);
        assert!(app(&mut h).tab_rename.is_none(), "Enter finished the rename");
        assert_eq!(app(&mut h).tabs[0].display_title(), "Monthly report");
        let editor_id = app(&mut h).tabs[0].editor.id();
        assert!(
            ctx.memory(|m| m.has_focus(editor_id)),
            "the editor gets the keyboard back"
        );
        h.get_by_label("Monthly report"); // the tab bar shows the new name

        // F2 → type → Esc keeps the old name
        h.key_press(egui::Key::F2);
        h.run_steps(3);
        h.event(egui::Event::Text("zzz".into()));
        h.run_steps(1);
        h.key_press(egui::Key::Escape);
        h.run_steps(3);
        assert!(app(&mut h).tab_rename.is_none());
        assert_eq!(app(&mut h).tabs[0].display_title(), "Monthly report", "Esc cancels");

        // an empty name goes back to the default
        let mut probe = QueryTab::new(99, "Query 9".into(), String::new(), Dialect::Sqlite);
        tabs::apply_rename(&mut probe, "  x  ");
        assert_eq!(probe.display_title(), "x");
        tabs::apply_rename(&mut probe, "   ");
        assert_eq!(probe.display_title(), "Query 9");

        // the name survives a restart
        app(&mut h).on_exit();
    }
    let mut h = harness(&dir);
    assert_eq!(app(&mut h).tabs[0].display_title(), "Monthly report");

    // right-click → Reset name
    app(&mut h).conn_mgr.open = false;
    h.run_steps(2);
    h.get_by_label("Monthly report").click_secondary();
    h.run_steps(2);
    h.get_by_label("Reset name").click();
    h.run_steps(2);
    assert!(app(&mut h).tabs[0].custom_title.is_none());
    let _ = std::fs::remove_dir_all(dir);
}

/// The caret at column 0 used to sit exactly on the scroll area's clip edge and was clipped
/// away (egui 0.37 ignores `TextEdit::margin` once a frame is set), so empty lines and new
/// tabs showed no caret until something was typed.
#[test]
fn editor_text_is_padded_off_the_clip_edge() {
    let dir = temp_dir("caret");
    let mut h = harness(&dir);
    app(&mut h).conn_mgr.open = false;
    app(&mut h).new_tab(None, String::new());
    h.run_steps(3);
    let inset = app(&mut h).tabs[1].editor.text_inset;
    assert!(inset.x >= 4.0 && inset.y >= 2.0, "text inset {inset:?}");
    let _ = std::fs::remove_dir_all(dir);
}

fn schema_has(a: &DBlazarApp, table: &str) -> bool {
    a.schemas
        .values()
        .any(|e| matches!(e, SchemaEntry::Ready(i) if i.lookup(None, table).is_some()))
}

/// Refresh used to show "Loading schema…" for ever when the schema connection was gone.
#[test]
fn refresh_reconnects_after_the_connection_failed() {
    let dir = temp_dir("refresh");
    let db = dir.join("late.db");
    let p = ConnectionProfile::new_sqlite("late", &db.to_string_lossy());
    let pid = p.id;
    let _ = ProfileStore::new(dir.join("connections.json")).save(&[p]);
    let mut h = harness(&dir);
    app(&mut h).conn_mgr.open = false;
    app(&mut h).connect_tab(0, pid, None);
    let failed = |a: &DBlazarApp| {
        a.meta.is_empty()
            && a.tabs()[0]
                .conn
                .as_ref()
                .is_some_and(|c| matches!(c.status, ConnStatus::Failed(_)))
    };
    wait(&mut h, "the connection to fail", 10, failed);
    // Still down: refresh says so instead of loading for ever.
    app(&mut h).refresh_schema();
    wait(&mut h, "the second failure", 10, failed);

    // The server is back (here: the file exists).
    let sql = "create table orders(id integer primary key)";
    run_outside(&db, sql);
    app(&mut h).refresh_schema();
    wait(&mut h, "the schema", 10, |a| schema_has(a, "orders"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn refresh_works_when_only_the_schema_connection_is_gone() {
    let (dir, pid, db) = data_dir_with_sqlite("refresh-meta");
    let mut h = harness(&dir);
    connect_and_load_sample(&mut h, pid);
    app(&mut h).meta.clear();
    run_outside(&db, "create table added_later(id integer)");
    app(&mut h).refresh_schema();
    wait(&mut h, "the new table", 10, |a| schema_has(a, "added_later"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn refresh_connects_a_disconnected_tab() {
    let (dir, pid, db) = data_dir_with_sqlite("refresh-tab");
    run_outside(&db, "create table orders(id integer)");
    let mut h = harness(&dir);
    {
        let a = app(&mut h);
        a.conn_mgr.open = false;
        a.tabs[0].wanted_profile = Some(pid); // restored tab, or "Disconnect this tab"
        a.refresh_schema();
    }
    wait(&mut h, "the schema", 10, |a| schema_has(a, "orders"));
    let _ = std::fs::remove_dir_all(dir);
}

/// The real UI against a live PostgreSQL (read-only). Takes the same URL as
/// `crates/db/tests/pg_live.rs`; optionally a table with DBLAZAR_LIVE_TABLE:
///
///   set DBLAZAR_LIVE_PG=postgres://user:password@localhost:5432/database
///   cargo test -p dblazar-ui --lib app::tests::screenshots_postgres_live -- --ignored --nocapture
#[test]
#[ignore = "needs a live PostgreSQL; run with --ignored"]
fn screenshots_postgres_live() {
    let Ok(url) = std::env::var("DBLAZAR_LIVE_PG") else {
        println!("set DBLAZAR_LIVE_PG to a postgres:// URL");
        return;
    };
    let Some((settings, password)) = dblazar_db::PgSettings::from_url(&url) else {
        panic!("DBLAZAR_LIVE_PG is not a postgres:// URL");
    };
    let database = settings.database.clone();
    let mut p = ConnectionProfile::new_postgres("postgres", "", "");
    p.kind = ProfileKind::Postgres(settings);
    p.color = Some(crate::connections::TAG_COLORS[2]);
    let pid = p.id;
    let dir = temp_dir("postgres");
    let _ = ProfileStore::new(dir.join("connections.json")).save(&[p]);
    let mut h = harness(&dir);
    {
        let a = app(&mut h);
        a.conn_mgr.open = false;
        a.session_passwords.insert(pid, password.unwrap_or_default());
        a.connect_tab(0, pid, None);
    }
    let wanted = std::env::var("DBLAZAR_LIVE_TABLE").ok();
    let mut found = None;
    wait(&mut h, "the schema", 30, |a| {
        found = a.schemas.values().find_map(|e| match e {
            SchemaEntry::Ready(i) => i
                .tables()
                .iter()
                .find(|t| t.columns.len() > 2 && wanted.as_deref().is_none_or(|w| t.name == w))
                .cloned(),
            _ => None,
        });
        found.is_some() && a.tabs()[0].conn.as_ref().is_some_and(|c| !c.databases.is_empty())
    });
    let Some(table) = found else { return };
    let ctx = h.ctx.clone();
    let from = crate::sidebar::qualified_name(&table, Dialect::Postgres);
    {
        let a = app(&mut h);
        assert_eq!(a.tabs[0].conn.as_ref().and_then(|c| c.database.clone()), Some(database));
        a.sidebar.expanded.insert(table.qualified());
        a.tabs[0].editor.text = format!(
            "-- PostgreSQL\nselect * from {from} limit 500;\n\nselect 'it''s'::text, $$a; b$$, now()::date\nfrom {from} t where t"
        );
        let end = a.tabs[0].editor.text.find(';').unwrap_or(0);
        a.run(0, RunRequest::Range(0..end));
    }
    wait(&mut h, "the query", 30, |a| a.tabs()[0].results.is_some());
    let r = app(&mut h).tabs[0].results.as_ref();
    assert!(r.is_some_and(|r| r.ok), "{:?}", r.map(|r| r.messages.clone()));
    {
        let a = app(&mut h);
        let n = a.tabs[0].editor.text.chars().count();
        a.tabs[0].editor.set_caret(&ctx, n);
        a.tabs[0].editor.request_focus();
    }
    h.step();
    h.event(egui::Event::Text(".".into()));
    h.run_steps(4);
    let labels = app(&mut h).tabs[0].editor.completion_labels();
    assert!(table.columns.iter().all(|c| labels.contains(&c.name)), "{labels:?}");
    save_shot(&mut h, "postgres");

    app(&mut h).conn_mgr.open = true;
    h.run_steps(3);
    h.get_by_label("+ PostgreSQL").click();
    h.run_steps(3);
    save_shot(&mut h, "postgres-connection");
    let _ = std::fs::remove_dir_all(dir);
}

/// The backup dialogs against throwaway servers (see `crates/db/tests/backup.rs`): replaces a
/// database a tab is connected to, which then works again.
///
///   set DBLAZAR_THROWAWAY_MSSQL=sa:password@127.0.0.1,51433
///   set DBLAZAR_LIVE_PG=postgres://postgres:pw@localhost:55432/postgres
///   cargo test -p dblazar-ui --lib app::tests::screenshots_backup_live -- --ignored --nocapture
#[test]
#[ignore = "needs throwaway servers; run with --ignored"]
fn screenshots_backup_live() {
    let ms = std::env::var("DBLAZAR_THROWAWAY_MSSQL").expect("set DBLAZAR_THROWAWAY_MSSQL");
    let pg = std::env::var("DBLAZAR_LIVE_PG").expect("set DBLAZAR_LIVE_PG");
    let (login, server) = ms.rsplit_once('@').unwrap();
    let (user, ms_password) = login.split_once(':').unwrap();
    let mssql = ConnectionProfile::new_mssql("throwaway mssql", server, user);
    let (settings, pg_password) = dblazar_db::PgSettings::from_url(&pg).unwrap();
    let mut postgres = ConnectionProfile::new_postgres("throwaway pg", "x", "x");
    postgres.kind = ProfileKind::Postgres(settings);

    for (p, password, shot) in [
        (mssql, ms_password.to_string(), "mssql"),
        (postgres, pg_password.unwrap_or_default(), "pg"),
    ] {
        let dir = temp_dir(&format!("backup-{shot}"));
        let id = format!("shop{}", &Uuid::new_v4().simple().to_string()[..6]);
        dblazar_db::ProfileStore::new(dir.join("connections.json"))
            .save(std::slice::from_ref(&p))
            .unwrap();
        let mut h = harness(&dir);
        app(&mut h).conn_mgr.open = false;
        app(&mut h).session_passwords.insert(p.id, password);
        app(&mut h).connect_tab(0, p.id, None);
        let ready = |a: &DBlazarApp, db: Option<&str>| {
            a.tabs()[0]
                .conn
                .as_ref()
                .is_some_and(|c| c.status == ConnStatus::Ready && (db.is_none() || c.database.as_deref() == db))
        };
        wait(&mut h, "connection", 30, |a| ready(a, None));
        let run = |h: &mut H<'_>, sql: &str| {
            app(h).tabs[0].results = None;
            app(h).tabs[0].editor.text = sql.into();
            app(h).run(0, RunRequest::All);
            wait(h, sql, 30, |a| a.tabs()[0].results.is_some());
            let r = app(h).tabs[0].results.as_ref().unwrap();
            assert!(r.ok, "{sql}: {:?}", r.error);
        };
        run(&mut h, &format!("create database {id}"));
        app(&mut h).connect_tab(0, p.id, Some(id.clone()));
        wait(&mut h, "the new database", 30, |a| ready(a, Some(&id)));
        run(
            &mut h,
            "create table orders(i int); insert into orders values (1), (2), (3)",
        );

        connection_menu(&mut h, "Back up database…");
        if shot == "mssql" {
            wait(&mut h, "the server's folder", 20, |a| {
                a.backup.as_ref().is_some_and(|b| b.file().ends_with(".bak"))
            });
        } else {
            type_into(&mut h, "Backup file path", &dir.join("shop.dump").to_string_lossy());
        }
        h.run_steps(3);
        save_shot(&mut h, &format!("20-backup-{shot}"));
        h.get_by_label("Back up").click();
        let r = wait_backup(&mut h);
        assert!(r.is_ok(), "{r:?}");
        h.run_steps(3);
        save_shot(&mut h, &format!("21-backup-done-{shot}"));
        let file = app(&mut h).backup.as_ref().unwrap().file().to_string();
        h.get_by_label("Close").click();
        h.run_steps(3);

        run(&mut h, "delete from orders");
        connection_menu(&mut h, "Restore database…");
        type_into(&mut h, "Backup file path", &file);
        h.key_press(egui::Key::Enter);
        wait(&mut h, "what the file holds", 20, |a| {
            a.backup
                .as_ref()
                .is_some_and(|b| b.contents().is_some_and(Result::is_ok))
        });
        h.run_steps(3);
        h.get_by_label_contains("Replace the existing database").click();
        h.run_steps(3);
        save_shot(&mut h, &format!("22-restore-{shot}"));
        h.get_by_label("Replace").click();
        let r = wait_backup(&mut h);
        assert!(r.is_ok(), "{r:?}");
        h.run_steps(3);
        save_shot(&mut h, &format!("23-restore-done-{shot}"));
        // The tab was thrown out of the old database and is connected to the new one.
        wait(&mut h, "the tab to reconnect", 30, |a| ready(a, Some(&id)));
        assert_eq!(count_orders(&mut h).as_deref(), Some("3"));
        wait(
            &mut h,
            "the schema",
            30,
            |a| matches!(a.schemas.get(&(p.id, id.clone())), Some(SchemaEntry::Ready(i)) if i.lookup(None, "orders").is_some()),
        );
        app(&mut h).connect_tab(0, p.id, None);
        wait(&mut h, "connection", 30, |a| ready(a, None));
        app(&mut h).meta.clear();
        run(&mut h, &format!("drop database {id}"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
