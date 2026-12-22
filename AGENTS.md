# AGENTS.md

Instructions for coding agents (and people) who work in this repository. Folders can have their
own `AGENTS.md` with more rules. The nearest file to the code that you change has priority.

## Read first

- [ARCHITECTURE.md](ARCHITECTURE.md): the system design, the data stores, the write path and the
  module layers. Read it before you change the structure of the system.
- [README.md](README.md): the feature list and the entry points.
- [docs/ingest.md](docs/ingest.md): the wire protocol that all SDKs implement.

## Keep the top-level documents current (required)

Each pull request must keep these files correct for the code in that pull request:

- **`ARCHITECTURE.md`**: update it when you add, remove, rename or move a component, a module
  family, a data store, a ClickHouse table, a background worker, an HTTP route family, an
  authentication method, an outbound integration, an SDK, a deploy target or a CI workflow. Also
  update it when a design decision in section 9 changes.
- **`README.md`**: update it when you add or remove a user-visible feature, an SDK, an
  integration or a deploy method, or when the quick start changes.
- **`AGENTS.md` files**: update them when a build, test or release command changes, or when a
  rule in them is no longer true.

If your change does not affect these files, do not change them. Do not add a change log to them;
release notes go in `docs/releases/`.

## Repository layout

| Path | What | More rules |
| --- | --- | --- |
| `crates/vaka-server` | Rust server (Axum, ClickHouse, SQLite or Postgres) | [crates/vaka-server/AGENTS.md](crates/vaka-server/AGENTS.md) |
| `crates/vaka-cli` | `vaka` CLI | This file |
| `crates/vaka-sdk-rust` | Rust SDK | [sdks/AGENTS.md](sdks/AGENTS.md) |
| `sdks/*` | SDKs for other languages | [sdks/AGENTS.md](sdks/AGENTS.md) and the SDK's own file |
| `integrations/grafana` | Grafana data source plugin | [integrations/grafana/AGENTS.md](integrations/grafana/AGENTS.md) |
| `docs/` | Product documentation (embedded in the server) | [docs/AGENTS.md](docs/AGENTS.md) |
| `deploy/` | Compose extras, single-VM setup, backups, Fly.io | [deploy/AGENTS.md](deploy/AGENTS.md) |
| `site/` | Static docs site builder | [docs/AGENTS.md](docs/AGENTS.md) |
| `scripts/` | Smoke tests and load test | This file |

## Build and test

The server needs ClickHouse. Start one locally:

```sh
docker run -d -p 8123:8123 clickhouse/clickhouse-server:24.8
```

Build and run the Rust workspace:

```sh
cargo build --workspace --all-targets --features vaka-sdk/tracing
cargo test --workspace
VAKA_ADMIN_EMAIL=me@example.com VAKA_ADMIN_PASSWORD=dev-Passw0rd-local cargo run -p vaka-server
```

Run the end-to-end smoke test against the running server. It prints `SMOKE OK` on success:

```sh
PASSWORD=dev-Passw0rd-local scripts/smoke.sh
```

Optional test databases for `cargo test`: set `VAKA_TEST_POSTGRES_URL` and
`VAKA_TEST_CLICKHOUSE_URL` (see `.github/workflows/ci.yml`). Without them, those tests are
skipped.

Each SDK has its own build and test commands. CI runs them; see `.github/workflows/ci.yml` and
the SDK's `AGENTS.md`.

## Rules

### Workflow

- The `main` branch is protected. Make a branch, open a pull request and wait for CI to pass.
  CI runs about 12 jobs (Rust, audit, and one job for each SDK).
- Keep a pull request to one subject. Put the reason for the change in the description.
- Do not commit secrets, `.env` files, generated Fly configs (`fly.toml`) or build output, except
  `sdks/js/dist`, which is committed on purpose.
- Do not put private details of a production server (host names, IP addresses, user names,
  paths on a server) in this repository. It is open source.

### Server code

- REST and MCP use the same query layer. Implement an operation once, then expose it in both
  `api.rs` and `mcp.rs`. See [crates/vaka-server/AGENTS.md](crates/vaka-server/AGENTS.md).
- All metadata SQL must run on SQLite and on Postgres.
- Never put user input into ClickHouse SQL text. Use query parameters.

### Versions and releases

- All packages share one version. The list of files to change is in
  [docs/releasing/README.md](docs/releasing/README.md).
- A release has a notes file: `docs/releases/vX.Y.Z.md`.
- Release workflows run from GitHub Actions. Publishing to some registries needs the
  maintainer. Do not publish a package without the maintainer's approval.

### Documentation

- Write documentation in Simplified Technical English (ASD-STE100) where it is practical.
  The reader is an experienced software engineer who is not a native English speaker. See
  [docs/AGENTS.md](docs/AGENTS.md) for the rules.
- A new feature is not complete without documentation and an MCP tool description that an agent
  can follow.
