# AGENTS.md: SDKs

Rules for all SDKs in `sdks/` and for the Rust SDK in `crates/vaka-sdk-rust`. The root
[AGENTS.md](../AGENTS.md) also applies. Some SDKs have their own `AGENTS.md` with more rules.

## The contract

- All SDKs implement the wire protocol in [docs/ingest.md](../docs/ingest.md). That document is
  the contract. If an SDK needs a new field, change the server and `docs/ingest.md` first.
- Send batches to `POST /ingest/v1/batch` with the `X-Vaka-Key` header.
- On `429` or `503`, retry with exponential backoff (at most about 5 minutes). On `401`, stop
  sending until the app restarts. On `400` or `413`, drop or split the batch. Never retry
  forever, and never block the app's main thread.
- An SDK must never crash the host app. Catch and log all internal errors.
- Collect no personal data by default. User identification must be opt-in.

## Keep the SDKs consistent

When you add a feature to one SDK, check the other SDKs:

- Use the same concept names (`captureException`, `track`, `identify`, `setUser`, `metrics`,
  `captureFeedback`, ...) in the style of the language.
- Update the SDK page (`docs/sdk-<name>.md`) and the install guide (`docs/install/<name>.md`).
- Update the SDK table in the root [README.md](../README.md) when you add an SDK.

## Versions

All SDKs share the server version. Do not change one SDK version alone. The list of files is in
[docs/releasing/README.md](../docs/releasing/README.md).

## Build and test commands

| SDK | Folder | Commands (from the folder) |
| --- | --- | --- |
| Browser | `sdks/js` | `npm ci && npm run typecheck && npm test` |
| Bundler plugin | `sdks/js-bundler` | `npm test` |
| Node.js | `sdks/node` | `npm ci && npm run typecheck && npm test` |
| Python | `sdks/python` | `pip install -e ".[otel]" pytest flask django fastapi httpx && pytest -q` |
| Go | `sdks/go` | `gofmt -l . && go vet ./... && go test -race ./...` |
| JVM | `sdks/jvm` | `./gradlew :vaka-jvm:test` |
| Android | `sdks/android` | `./gradlew :vaka-android:testDebugUnitTest` |
| iOS / Apple | `sdks/ios` | `swift test` |
| .NET | `sdks/dotnet` | `dotnet test -c Release` |
| Rust | repository root | `cargo test -p vaka-sdk` |

CI runs the same commands (`.github/workflows/ci.yml`).
