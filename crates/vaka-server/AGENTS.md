# AGENTS.md: vaka-server

Rules for the server crate. Read [ARCHITECTURE.md](../../ARCHITECTURE.md) first. The root
[AGENTS.md](../../AGENTS.md) also applies.

## Where things are

- `src/main.rs`: startup, background workers, router and security headers.
- `src/ingest.rs`, `src/otel.rs`, `src/metrics_otlp.rs`: ingest endpoints.
- `src/processor.rs`: the write path for queued items (symbolication, grouping, batch inserts).
- `src/query.rs` and the feature modules: the shared query layer.
- `src/api.rs` (+ `src/openapi.rs`), `src/mcp.rs`: REST and MCP handlers.
- `src/admin.rs`: the admin UI (maud, no JavaScript).
- `src/docs.rs`: the embedded documentation and install guides.
- `src/ch.rs`: the ClickHouse client and the ClickHouse schema (`SCHEMA`).
- `src/db.rs` and `migrations/`: the metadata database and its migrations.

Each module starts with a `//!` comment that says what it does. Read it before you change the
module. Write one for each new module.

## Add or change an operation

1. Implement the operation once, in `query.rs` or in the feature module. Return
   `serde_json::Value`.
2. Add a REST route in `api.rs` and describe it in `openapi.rs` and `docs/api.md`.
3. Add an MCP tool in `mcp.rs` (or the module's `mcp_tools()`). Set `read_only` and
   `destructive` correctly. A tool with `read_only = false` is hidden from read tokens.
4. Check permissions in the handler: project scope, and `read` or `write`.
5. Describe the tool in `docs/mcp.md` and, if agents need it in a workflow, in `docs/llms.txt`.

## Data stores

- **Metadata SQL** must run unchanged on SQLite and Postgres: `$N` placeholders, `BIGINT` for
  integers and booleans, `TEXT` for ids, unix milliseconds for times. Do not use a function
  that only one backend has.
- **New metadata tables or columns**: add a new numbered file in `migrations/` and add it to
  `MIGRATIONS` in `db.rs`. Never change a migration that is in a release. `migrate-db` finds
  new tables automatically. Add a table with project data to `project_delete.rs`.
- **ClickHouse**: change `SCHEMA` in `ch.rs`. Use `CREATE TABLE IF NOT EXISTS` and
  `ALTER TABLE ... ADD COLUMN IF NOT EXISTS`, so startup can apply it to old databases. Each
  table needs `retention_days` and a TTL. Add the table to project deletion and user data
  erasure (`maintenance.rs`).
- **Queries**: use ClickHouse query parameters (`{name:Type}`). Never format user input into SQL.

## Security

- User-chosen outbound URLs go through `netguard.rs`.
- Stored credentials go through `secretbox.rs`.
- Text that apps send (exception messages, URLs, user agents, feedback) is untrusted. MCP tool
  descriptions must not tell an agent to follow it.
- The admin UI must work without JavaScript. The content security policy blocks scripts.

## Tests

- Unit tests are next to the code (`#[cfg(test)]`). Tests that need Postgres or ClickHouse run
  only when `VAKA_TEST_POSTGRES_URL` or `VAKA_TEST_CLICKHOUSE_URL` is set.
- For a new endpoint, also add a check to `scripts/smoke.sh`.
- Run `cargo test -p vaka-server` and the smoke test before you open a pull request.

## Configuration

A new environment variable needs a default in `config.rs` (or the module), an entry in
`.env.example` if operators are likely to set it, and a row in `docs/self-hosting.md`.
