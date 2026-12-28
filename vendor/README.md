# Vendored crates

## tiberius 0.13.0 (MIT OR Apache-2.0 — see `tiberius/LICENSE-*.txt`)

Copied verbatim from crates.io and wired in with `[patch.crates-io]` in the workspace
`Cargo.toml`. One small patch, all marked `DBlazar patch` in the source:

- `src/tds/stream/query.rs` — `QueryItem` gains two variants:
  - `RowsAffected(u64)`: emitted for DONE / DONEINPROC / DONEPROC tokens that carry a
    row count (DONE_COUNT bit). The stock stream drops them, so an IDE could not show
    "(N rows affected)".
  - `Message(ServerMessage)`: emitted for INFO tokens (`PRINT`, low-severity
    `RAISERROR`, "Changed database context to …") and ERROR tokens. The stock stream
    drops these too. Errors still end the stream with `Err(first error)` once drained,
    exactly as before.
  Internal matches on `QueryItem` were updated to ignore the new variants.
- `src/tds/codec/token/token_done.rs` — `TokenDone::has_count()`.
- `src/lib.rs` — re-exports `ServerMessage`.
- `src/client.rs` — `Client::simple_query_unforwarded()`: like `simple_query` but does not
  skip ahead to the first result set. Stock `simple_query` discards every token before
  the first `SELECT` (so `PRINT 'x'; SELECT …` lost the message, and DML row counts
  before a SELECT vanished) and blocks inside the call until that first result set
  arrives, where the caller cannot race it against a Stop button.
- `src/client/connection.rs` + `src/tds/stream/token.rs` — **bug fix in
  `cancel_request`**: after an Attention, SQL Server may finish the interrupted
  request's response message first and send the DONE_ATTN acknowledgement in a
  following message. Stock tiberius stopped at the end of the first message with
  "Never got a DONE token acknowledging the Attention signal." and the connection had to
  be thrown away. It now keeps reading (up to 16 messages) until the acknowledgement.

To upgrade: copy the new release over `vendor/tiberius`, re-apply the patch above
(search for `DBlazar patch`), run the live check (`cargo run -p dblazar-db --example mssql_live`).
