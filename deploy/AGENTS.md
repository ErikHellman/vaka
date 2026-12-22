# AGENTS.md: deploy

Deploy assets for self-hosted Vaka. The root [AGENTS.md](../AGENTS.md) also applies.

| Folder | Contents |
| --- | --- |
| `docker/` | `Caddyfile` for the `caddy` profile of the root `docker-compose.yml`. |
| `clickhouse/` | ClickHouse settings: backups and low-memory limits. |
| `hetzner/` | Setup for one small Ubuntu VM (any provider): `setup.sh`, `compose.yml`, ClickHouse memory limits and a copy tool. |
| `backup/` | Nightly restic backup with systemd units, and the restore steps. |
| `fly/` | Fly.io templates and `fly.sh`. `forward/` is a Caddy forwarder for an old host name. |
| `grafana/` | Provisioning for Grafana with the Infinity data source. |

## Rules

- This repository is open source. Do not commit host names, IP addresses, user names, keys or
  other details of a real production server. Use placeholders such as `vaka.example.com`.
- Configuration comes from `.env` files. Do not commit a filled `.env` or a generated
  `fly.toml`; edit the `*.tmpl` files instead.
- Keep containers hardened: `no-new-privileges`, no extra capabilities, and no default
  passwords.
- Document a deploy change in `docs/self-hosting.md` (or `docs/deploy-fly.md`) and in the
  folder's `README.md`. Update the deployment section of `ARCHITECTURE.md` when the topology
  changes.
