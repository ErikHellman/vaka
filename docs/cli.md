# CLI

The `vaka` CLI uploads debug files from build pipelines and shows issues in a terminal.

## Install

```sh
cargo install --git https://github.com/ErikHellman/vaka vaka
```

Each GitHub release has binaries for Linux, macOS and Windows. The Docker image also contains
`vaka` (`docker compose exec vaka vaka --help`).

## Configuration

| Flag | Environment variable | Meaning |
| --- | --- | --- |
| `--url` | `VAKA_URL` | The server URL (default `http://localhost:8080`). |
| `--token` | `VAKA_TOKEN` | The API token (`vt_...`). Uploads need write access. |
| `-p, --project` | `VAKA_PROJECT` | The project slug or id. |
| `--key` | `VAKA_KEY` | The ingest key. Only for `send-test-event`. |
| `--json` | | Print the raw JSON responses. |

## Upload debug files

```sh
# JavaScript: every *.map under dist, served from /assets
vaka upload sourcemaps dist --release 1.4.0 --url-prefix /assets

# Android: R8/ProGuard mapping
vaka upload proguard app/build/outputs/mapping/release/mapping.txt --release 2.3.1

# iOS/macOS: dSYM bundles, or a folder containing them (matched by UUID, no release needed)
vaka upload dsym build/MyApp.xcarchive/dSYMs

# Native (Rust, C/C++): ELF with debug info, Mach-O, PDB (matched by build id / debug id)
vaka upload debug-files target/release/myapp
```

- `--release` must be the same as the `release` that the SDK reports.
- Vaka matches a source map by the URL path of the minified file. Thus `--url-prefix` must be the
  path that serves the files. For example, use `/assets` when `https://example.com/assets/app.js`
  serves `dist/app.js`.

## Record release commits

```sh
# In CI, after tagging: commits since the previous tag (or the last 100), with changed files
vaka releases set-commits --release 1.4.0
vaka releases set-commits --release 1.4.0 --range v1.3.0..v1.4.0 --repo-url https://github.com/acme/shop
vaka releases commits --release 1.4.0
```

After this, issues that first occur in that release list `suspect_commits`: the commits that
changed files in the stack trace.

- The checkout must have enough history for the range (`fetch-depth: 0` in GitHub Actions).
- A commit message that contains `Fixes WEB-12` (or `Closes` or `Resolves`) resolves that issue
  in the release.
- The head commit of the release pins the source links on stack frames to the code that
  crashed.

## Code mappings

```sh
# Stack paths under src/ live under packages/web/src/ in the repository
vaka code-mappings set-one --stack-root src/ --source-root packages/web/src/ --repository https://github.com/acme/shop
vaka code-mappings set mappings.json   # [{"stack_root", "source_root", "repository", "default_branch"}]
vaka code-mappings show
```

## Ownership rules

```sh
vaka ownership set .vaka/OWNERS   # replace the project's rules with a file from the repo
vaka ownership show
```

For the rule format, see [REST API: Ownership](api.md#ownership).

## Query

```sh
vaka projects
vaka issues -p web --since 7d --sort events     # --status open|resolved|ignored|all
vaka issue WEB-12                                # latest event with stack trace
vaka resolve WEB-12 --release 1.4.1
vaka health -p web --release 1.4.0              # crash-free sessions and users
```

## Monitor a cron job

`vaka monitor run` runs a command and reports each run to a [heartbeat monitor](monitoring.md).
The exit code of the command gives `ok` or `error`, and `vaka` exits with the same code. If the
check-in fails, `vaka` only prints a warning.

```sh
# crontab
0 3 * * * VAKA_URL=https://vaka.example.com VAKA_KEY=vk_... vaka monitor run nightly-backup --cron "0 3 * * *" --timezone Europe/Stockholm -- /usr/local/bin/backup.sh
```

- `--every 1h` or `--cron` creates the monitor on its first check-in. With `--cron`, you can also
  set `--timezone`, `--grace` and `--max-runtime` (in seconds).
- Vaka stores `--release` and `--environment` (or `VAKA_RELEASE` and `VAKA_ENVIRONMENT`) with each
  check.
- To send one check-in, use
  `vaka monitor check-in hourly-sync [--status error --message "..."]`.

## Verify an installation

```sh
VAKA_URL=https://vaka.example.com VAKA_KEY=vk_... vaka send-test-event
```

This command sends a test error with the ingest key and prints the response of the server.
