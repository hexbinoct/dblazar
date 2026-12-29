# dblazar-rs — project guide for Claude

Desktop SQL IDE (SQL Server + PostgreSQL + SQLite) for Windows and Linux in Rust + egui 0.37 — the native successor of an
earlier Node/browser prototype (not in this repo). Inspired by
`storytold/gridcraft` (layering, custom virtual grid, theme tokens, kittest UI tests,
no-panic/no-unsafe rules). Toolchain pinned in `rust-toolchain.toml` (1.97.1; the default
stable on this machine is too old for egui 0.37).

## Layout (layered; nothing below `ui` knows about egui)

```
crates/core   dblazar-core  pure logic, no I/O: lexer, statement/batch splitting, dialect
                          keywords/functions/types, SchemaIndex, completion engine,
                          compact ResultSet (text arena + u32 offsets + null bitmap)
crates/db     dblazar-db    profiles (connections.json), secrets (Windows Credential
                          Manager / Linux Secret Service via keyring-core), Session workers: sqlite.rs (rusqlite,
                          bundled), mssql.rs (tiberius on a current-thread tokio runtime) and
                          postgres.rs (own client over postgres-protocol, same runtime)
crates/ui     dblazar-ui    egui: theme, fonts, editor (+completion popup), grid, tabs,
                          sidebar, connection manager, settings, files, app shell
apps/dblazar    DBlazar       the binary: window, icon, graphics config, crash log
                          assets/make_icon.py draws the icon -> dblazar.ico (embedded in the
                          exe by build.rs via embed-resource/rc.exe) + dblazar-256.png (window)
packaging/linux           build.sh (release build inside ubuntu:22.04), package.sh (.tar.gz + .deb),
                          smoke-test.sh (window opens under Xvfb), test-keyring.sh
vendor/tiberius           tiberius 0.13 with DBlazar patches (see vendor/README.md)
```

## Rules

- `unsafe_code = "forbid"`; clippy denies `unwrap`/`expect`/`panic` outside tests
  (`clippy.toml` allows them in tests). Errors are values; workers never take the UI down.
- Gates before calling something done: `cargo fmt --all`,
  `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
- **Look at UI changes**: run the `screenshots_sqlite` test (and `screenshots_mssql_live`
  when SQL Server matters) and view `target/ui-shots/*.png`.
- New behaviour gets tests: pure logic in `core` (completion has a big table of cases in
  `crates/core/src/complete/tests.rs`), workers in `db` (SQLite tests run on temp files),
  UI flows in `crates/ui/src/app/tests.rs` (kittest drives the real app).

## Design notes / gotchas

- **Sessions**: one worker thread + connection per tab (`Session`), plus one "meta" session
  per profile that loads schemas (database-qualified `INFORMATION_SCHEMA` queries) so the
  sidebar/completion never wait behind a running query. UI ↔ worker via std mpsc; workers
  call `ctx.request_repaint()`.
- **SQL Server batches** go through the patched `simple_query_unforwarded` (plain SQL batch
  like SSMS: `#temp`, `USE`, `SET` persist; PRINT/row counts before the first SELECT are
  not lost). Scripts split on `GO` lines (`GO n` repeats). Stop / row cap = TDS attention
  via `cancel_query` (patched to wait across messages for DONE_ATTN). If the attention
  drain fails the worker reconnects to the same database and says so in Messages.
- **PostgreSQL** (`postgres.rs`, `postgres/conn.rs`): simple query protocol over
  `postgres-protocol`; `tokio-postgres` hides column types and command tags in that mode.
  Statements are split (`split::statements`: dollar quotes, `BEGIN ATOMIC`, `CREATE RULE`) and
  sent **one at a time**. A whole script in one message is one implicit transaction, so a
  cancel or error at the end would undo everything before it. The script stops at the first error.
  At the row cap only a plain read outside a transaction is canceled (a cancel aborts the
  transaction); anything else is read to the end with its rows dropped.
  No `USE`: switching databases reconnects, and is refused while a transaction is open.
  Bare names fold to lower case, so `quote_ident` quotes anything with upper case.
- **Dead connections**: the schema ("meta") connection sits unused between refreshes, so
  `LoadSchema` pings it after 30 s idle and reconnects (both network workers), and the load has
  a 60 s limit. In the UI, `ensure_schema` starts the meta connection if it is gone and retries
  `Failed` entries. Never insert `SchemaEntry::Loading` without a request that will be
  answered: that was the "refresh sometimes does nothing" bug.
- **Old servers / TLS 1.0**: SQL Server 2008 R2 RTM (and older) speaks only TLS 1.0, which
  current Windows 11 Schannel refuses, so even "Login only" encryption fails with
  `SEC_E_ALGORITHM_MISMATCH` (-2146893007). Encryption "Off (old servers)" sends
  `ENCRYPT_NOT_SUP` (no TLS at all, password in the clear); the connect error suggests it.
- **Backup / restore** (`backup.rs` in `db` and in `ui`; `mssql/`, `postgres/`, `sqlite/backup.rs`): a
  `Job` has its own thread and connection, not a tab's session. Invariant: the existing database is
  untouched until the restored one is complete. The servers restore under a temporary name, then
  swap by renaming; SQLite copies in one transaction. Keep it that way: SQL Server's own `WITH
  REPLACE` destroys the old database first. Gotchas: dropping a database whose restore was stopped
  leaves its files on the server's disk (`delete_files`; `xp_delete_files` works from 2017 on). A
  `pg_dump` archive has no database-level privileges, settings or locale, so replacing carries
  them over (`Traits`), privileges *before* the data. A newer `pg_restore` sets options an older
  server refuses (`HARMLESS`). `after_restore` in the app reconnects the tabs that were thrown out.
- **SQLite** runs whole scripts with `rusqlite::Batch` (SQLite's own parser, so trigger
  bodies work); Stop uses the interrupt handle. Needs rusqlite `column_decltype`.
- **Grid** keeps its own `f64` row offset and scrollbars (egui ScrollArea is f32 and loses
  precision near a million rows). Never fill the scrollbar strips with `vbar.union(hbar)` —
  that bounding box covers the body (it once hid every cell).
- **Grid focus**: the grid's `Response` must carry `GridView::id` (`ui.interact(rect, id, ..)`),
  because `set_focus_lock_filter` is keyed on it. With an auto id the arrow-key lock never
  applied, egui also treated arrows as focus navigation, and Left handed focus to the
  sidebar's resize handle (`grid_arrow_keys_keep_focus_in_the_grid`).
- **Editor right-click menu** (`editor_menu` in `editor.rs`): egui's TextEdit moves the caret
  on *any* button press and collapses its selection once a menu click takes the pointer. So
  the selection is read before the TextEdit runs (restored on a right-press inside it), kept
  in `menu_sel` while the menu is open, and restored before the command runs. Undo/Redo use
  the TextEdit's own undoer (same history as Ctrl+Z); Paste reads the clipboard via `arboard`.
- **Graphics** (`apps/dblazar/src/main.rs`): DirectX 12 only + FXC + LowPower adapter. With
  eframe's default backends the app **segfaulted in the Intel UHD driver** while enumerating
  Vulkan adapters (gridcraft documents the same, issue #120). `WGPU_BACKEND`,
  `WGPU_DX12_COMPILER`, `WGPU_POWER_PREF` override. `egui_glow` has no 0.37 release.
- **Linux** — most libraries are `dlopen`ed (X11, Wayland, xkbcommon, EGL, Vulkan), so a missing one
  fails at start, not at link time: the `.deb`'s `Depends` in `package.sh` is written by hand.
  Release files have OpenSSL built in (`--features vendored-openssl`): distributions disagree on
  its version (Fedora 45 has no `libssl.so.3`). So an OpenSSL security fix needs a DBlazar release;
  CA certificates still come from the system (openssl-probe). `winit` is a direct dependency only for `wayland-csd-adwaita`: without it
  a window on GNOME/Wayland has no title bar. Keep `zbus-secret-service-keyring-store` on 1.x
  while accesskit uses zbus 5. `SecretStore::saved_in` is None when there is no keyring, and
  the UI then says so instead of offering to save.
- **Fonts**: Segoe UI / Bahnschrift (HUD) / Cascadia Mono from `C:\Windows\Fonts`; on Linux the
  first match by file name under the XDG font folders (`fonts.rs`). Each is parsed
  with skrifa first (egui panics on unparseable fonts); egui's `monochrome_emoji_fonts`
  as symbol fallback. Fonts set in `DBlazarApp::new` apply from the next frame, so the first
  frame draws nothing (kittest's strict glyph check caught this).
- **Accessibility**: kittest fails on unnamed widgets — give combo boxes / text edits an
  `accessible_name`.
- Completion keys are consumed *before* the TextEdit runs; CodeMirror-style 75 ms accept
  delays don't exist here, but the popup closes when any dialog opens.
- **TextEdit padding**: with a custom `.frame(..)`, egui 0.37 *ignores* `.margin(..)`. Put the
  padding in the frame (`Frame::NONE.inner_margin(..)`). Without it, column 0 sits on the
  scroll clip edge and the caret there is clipped away (looked like "no caret in new tabs").
- **Smooth caret** (setting `smooth_caret`, default on; `caret_anim.rs` + `SqlEditor::show`):
  egui's caret stroke and selection fill are blanked inside the editor and DBlazar paints both
  (selection into a `Shape::Noop` slot added before the TextEdit, so it sits under the text).
  Only explicit moves animate; text edits, font-size changes, mouse drags and jumps longer
  than the view snap (VS Code `explicit` mode / JetBrains "typing must feel instantaneous").
  First-order exponential approach, τ = 25 ms, in galley coordinates (scrolling never
  animates). Selected-text colour is still egui's and jumps to the target at once; the fill
  catches up in ~100 ms. Animation tests need `harness_dt(dir, 1/60)`; kittest's default step
  is 0.25 s, which finishes any animation in one frame.
- **Live SQL Server checks** use a connection saved in the app, by name: `dblazar_db::saved_target`
  (password from Credential Manager or `DBLAZAR_LIVE_PASSWORD`). Never put server names,
  databases or table names of a real server into the repo; tests take them from
  `DBLAZAR_LIVE_MSSQL` / `DBLAZAR_LIVE_DB` / `DBLAZAR_LIVE_TABLE`. PostgreSQL tests take a URL in
  `DBLAZAR_LIVE_PG`; `pg_live` needs a throwaway server. `crates/db/tests/proxy` drops or
  freezes connections for them.
- **GitHub Actions** (`.github/workflows`): CI on Windows and Ubuntu; a `v*` tag builds both and
  then publishes one release (`workflow_dispatch` = same build, artifacts only).
  Every job has `if: !github.event.repository.private` so a private copy never spends
  metered minutes.
- **Tabs** are painted, not widgets: each has `widget_info` (`Role::Tab`, its title) so
  kittest/screen readers can find it. Rename is inline (`TabRename`), name in `custom_title`.
- egui 0.37 renames: `Panel::left/top(..).show(ui, ..)`, `App::ui(&mut self, ui, frame)`,
  `Id::unique`, `Ui::scope_id`, `CharIndex`/`ByteIndex` newtypes (`.into()` to usize).

## Not done yet / ideas

- Find/replace in the editor; multi-cursor.
- Windows (integrated) auth is wired but untested here (dev server uses SQL logins).
- Grid: column filters; editing cells.
- Query history; per-connection snippets.
