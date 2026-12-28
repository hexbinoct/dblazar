# DBlazar

A fast, compact desktop SQL IDE for **SQL Server**, **PostgreSQL** and **SQLite** — a lightweight
alternative to SSMS and pgAdmin for everyday querying. Native app for **Windows and Linux** written in
Rust with [egui](https://github.com/emilk/egui): one small program, starts instantly, scrolls
a million-row result smoothly.

![DBlazar — Neon Night theme, scope-aware autocomplete over a 300k-row result](docs/screenshots/neon-night.png)

| Synthwave '84 | Daylight Grid |
|---|---|
| ![Synthwave theme](docs/screenshots/synthwave.png) | ![Daylight theme](docs/screenshots/daylight.png) |

## Features

- **Query tabs** — each tab has its own connection session (own current database, `#temp`
  tables, transaction), like SSMS windows. New tabs inherit the current connection.
  Rename a tab by right-clicking it (or double-click / F2); the name is kept across restarts.
- **Saved connections** — add / edit / duplicate / delete; per profile choose to **save the
  password** (Windows Credential Manager, or the system keyring on Linux — never written to
  DBlazar's files) or be asked once
  per run. Test button, tag colour, SQL login or Windows auth (on Windows), encryption level. For
  PostgreSQL you can paste a `postgres://…` URL into the Host field.
- **Database switcher** (SQL Server, PostgreSQL) per tab; `USE x` in a T-SQL script updates it.
- **Scope-aware autocomplete** for every dialect: after `FROM`/`JOIN` tables; in
  `WHERE`/`ON`/`SELECT` only the columns of the tables in the statement; `alias.` →
  that alias's columns; shared column names insert `alias.col`; `@variables`, `@@globals`,
  `USE` → databases, `EXEC` → procedures, `CAST(x AS` → types (T-SQL); `PRAGMA` → pragmas
  (SQLite); `x::` → types, `CALL` → procedures (PostgreSQL); dialect-specific keywords and functions with signatures. Enter or Tab accepts.
- **Result grid** — virtualised and custom-painted: 1 000 000 rows scroll at ~3 ms/frame.
  Multiple result sets as tabs, Messages tab (PRINT, errors, row counts), cell/row/range
  selection, Ctrl+C to TSV, sort by header, resize/auto-fit columns, value viewer
  (pretty JSON), Copy all, Export CSV.
- **Stop** a running query (TDS attention for SQL Server, cancel request for PostgreSQL,
  interrupt for SQLite) — the
  session survives.
- **Backup and restore** (Connection menu) — with progress and Stop, for all three databases.
  A restore leaves the existing database alone until the new one is complete, so a damaged
  file or a stopped restore costs nothing. See [below](#backup-and-restore).
- **Files** — open/save `.sql` (UTF-8, UTF-8 BOM, UTF-16 as SSMS writes; CRLF kept),
  recent files, drag & drop, unsaved-changes prompt, tabs + unsaved text restored on start.
- **Smooth caret** — arrows, Ctrl+arrows, Home/End and Shift-selections glide; typing never
  lags (Settings → Behaviour).
- **Themes** — Neon Night (default), Synthwave '84, Matrix, Amber Terminal, Ice Blade,
  Daylight Grid (light), Graphite (calm). Cyberpunk chrome: chamfered tabs, neon lines,
  HUD labels, optional scanlines. Contrast is unit-tested (WCAG).
- Schema sidebar, Ctrl+/ comment toggle, auto-indent, F1 shortcut list.

## Download

From [Releases](../../releases); each release lists the files' SHA-256. Open `.sql` files by
passing them on the command line or dropping them on the window.

### Windows

`dblazar-<version>-windows-x64.exe` — a single exe, no installer, no runtime. Requires **Windows 10/11 (x64)** with DirectX 12. The exe isn't
code-signed, so SmartScreen may ask you to confirm the first run ("More info → Run anyway").

Settings, saved connections and the restored session live in `%APPDATA%\dblazar\config\`;
saved passwords live only in Windows Credential Manager.

### Linux

x64, glibc 2.35 or newer (Ubuntu 22.04+, Debian 12+, Fedora 36+, Arch, …), X11 or Wayland,
with a Vulkan or OpenGL driver.

```bash
sudo apt install ./dblazar-<version>-linux-x64.deb            # Debian, Ubuntu, Mint, …

tar xf dblazar-<version>-linux-x64.tar.gz                     # any other distribution:
cd dblazar-<version>-linux-x64 && ./install.sh                # menu entry + ~/.local/bin, no root
```

or just run `./dblazar` from the unpacked folder.

- Settings live in `~/.config/dblazar/`. Saved passwords go to the desktop's keyring (GNOME
  Keyring, KWallet, KeePassXC); without one, DBlazar asks once per run.
- The file dialogs come from `xdg-desktop-portal`, which every major desktop includes.
- Fonts: Inter and Cascadia Mono or JetBrains Mono if installed, else the system's.
- Not on Linux: Windows (integrated) authentication, and, under Wayland, dropping files on
  the window (use Open, or the command line).

## Backup and restore

| | How | File |
|---|---|---|
| SQL Server | `BACKUP` / `RESTORE DATABASE`; copy-only, so scheduled backups are not disturbed; checked after writing | `.bak`, **on the server** |
| PostgreSQL | `pg_dump` / `pg_restore`, which must be installed on your PC in the server's version or newer | `.dump` (custom format), on your PC |
| SQLite | SQLite's online backup, also while the database is in use | a copy of the database, on your PC |

- "Restore as" takes a new name (a copy beside the original) or an existing one, which must be
  confirmed. Replacing disconnects everyone from the old database, and on SQL Server and
  PostgreSQL needs disk space for both until the old one is dropped.
- PostgreSQL's tools: `sudo apt install postgresql-client` on Debian and Ubuntu, the "Command Line
  Tools" of the installer on Windows. DBlazar looks in the usual folders and the PATH; set
  `DBLAZAR_PG_BIN` for another one. Roles are not part of a backup: untick "Owners and permissions"
  to restore where they don't exist. Plain `.sql` dumps need `psql`.
- Rights: on SQL Server an administrator can do all of this. A login that may only create
  databases can restore under a new name, and replace databases it owns from its own backups.
  On PostgreSQL the owner of the database is enough, if the role may create databases.
- Not included: SQL Server log and differential backups, Azure SQL Database (it makes its own).

## Build from source

Needs [rustup](https://rustup.rs) (the toolchain pinned in `rust-toolchain.toml` installs
itself), and:

- Windows: the SDK's `rc.exe` (comes with the Visual Studio C++ build tools) to embed the icon.
- Linux: a C compiler, `pkg-config` and OpenSSL's headers
  (`sudo apt install build-essential pkg-config libssl-dev`).

```bash
cargo run --release -p dblazar            # or: target/release/dblazar file.sql

# the Linux release files → target/dist (built on Ubuntu 22.04 for its older glibc)
docker run --rm -v "$PWD:/src" -w /src ubuntu:22.04 packaging/linux/build.sh v0.2.0
```

## Develop

```bash
cargo test --workspace                                  # no server needed
packaging/linux/test-keyring.sh                         # Linux: saved passwords, in a private keyring
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
python apps/dblazar/assets/make_icon.py preview.png        # regenerate the app icon (+ preview sheet)

# GPU screenshots of the real UI → target/ui-shots/*.png
cargo test -p dblazar-ui --lib app::tests::screenshots_sqlite -- --ignored --nocapture
# 1M-row benchmark
cargo test --release -p dblazar-ui --lib app::tests::perf_million_rows -- --ignored --nocapture
# live SQL Server: uses a connection you saved in DBlazar (password from Credential Manager,
# or DBLAZAR_LIVE_PASSWORD); nothing server-specific lives in the repo
cargo run -p dblazar-db --example mssql_live -- "<saved connection name>" [database]
set DBLAZAR_LIVE_MSSQL=<saved connection name>     # optional: DBLAZAR_LIVE_DB, DBLAZAR_LIVE_TABLE
cargo test -p dblazar-ui --lib app::tests::screenshots_mssql_live -- --ignored --nocapture
cargo test -p dblazar-db --test mssql_live -- --ignored    # dropped connections
# live PostgreSQL: a throwaway server (the tests create and drop their own database)
docker run -d --name dblazar-pg -e POSTGRES_PASSWORD=pw -p 127.0.0.1:55432:5432 postgres:17-alpine
set DBLAZAR_LIVE_PG=postgres://postgres:pw@localhost:55432/postgres
cargo test -p dblazar-db --test pg_live -- --ignored
cargo test -p dblazar-ui --lib app::tests::screenshots_postgres_live -- --ignored --nocapture   # read-only
# backup and restore: throwaway servers only (it replaces and drops databases); setup in the file
cargo test -p dblazar-db --test backup -- --ignored
cargo test -p dblazar-ui --lib app::tests::screenshots_backup_live -- --ignored --nocapture
```

See [CLAUDE.md](./CLAUDE.md) for the architecture and the gotchas.

## Credits

- [egui / eframe](https://github.com/emilk/egui) for the UI, [rusqlite](https://github.com/rusqlite/rusqlite)
  (bundled SQLite) and [tiberius](https://github.com/prisma/tiberius) for SQL Server —
  vendored in `vendor/tiberius` with small patches, under its MIT/Apache-2.0 licences
  (see `vendor/README.md`); [postgres-protocol](https://github.com/rust-postgres/rust-postgres)
  for PostgreSQL's wire format.
- Structure and conventions inspired by [gridcraft](https://github.com/storytold/gridcraft):
  a layered workspace, a custom-painted virtual grid, theme tokens, `unsafe_code = "forbid"`.

## License

[MIT](LICENSE)
