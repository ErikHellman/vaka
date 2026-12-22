## Project knowledge

This repository contains a **Grafana plugin**. You must Read @./.config/AGENTS/instructions.md before doing changes.

## Vaka repository rules

This plugin is part of the Vaka repository. The root [AGENTS.md](../../AGENTS.md) also applies.

- The plugin is a client of the Vaka REST API. When it needs a new API, change the server first
  (see [crates/vaka-server/AGENTS.md](../../crates/vaka-server/AGENTS.md)).
- The plugin has its own version (`package.json` and `CHANGELOG.md`) and its own release
  (`docs/releasing/grafana.md`). It does not share the server version.
- Document user-visible changes in `docs/grafana.md`.
