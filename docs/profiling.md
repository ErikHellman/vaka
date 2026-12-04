# Profiling

A profiler samples the call stack of a running app many times a second. Vaka stores those samples
and answers "which function, in which file and line, uses the CPU time of this endpoint" and "which
code got more expensive in the new release". Spans say *that* a transaction is slow; profiles say
*where* in the code the time goes, including time no span covers.

Profiles are tied to transactions (the same names as in [performance.md](performance.md)), traces
and releases, so an agent can go from `slow_endpoints` to the hot function in one more call.

## Turning it on

| SDK | How |
| --- | --- |
| Node | `init({ profilesSampleRate: 0.1 })`: the V8 CPU profiler runs in the sampled share of processes and sends a chunk every 30 s. See [sdk-node.md](sdk-node.md) |
| Python | `vaka.init(profiles_sample_rate=0.1)`: a sampling thread reads every thread's stack 100 times a second. See [sdk-python.md](sdk-python.md) |
| Go | `vaka.StartProfiler(vaka.ProfilerOptions{})`: uploads `runtime/pprof` CPU profiles. See [sdk-go.md](sdk-go.md) |
| Anything that writes pprof | `POST /ingest/v1/profiles/pprof` (below) |

Profiling costs CPU (a few percent at the default rates), so the sample rate picks which
processes profile, not which requests. Start with 0.1 for busy services, 1.0 for small ones.

## What an agent asks

| Question | Tool (REST) |
| --- | --- |
| Is profiling working, which transactions have profiles? | `list_profiles` (`GET /projects/{p}/profiles`) |
| Where does `GET /api/orders` spend its CPU? | `profile_hotspots` with `transaction` (`GET /projects/{p}/profiles/hotspots`) |
| What got slower in release 2.4.0? | `compare_profile_hotspots` with `base`, `target` (`GET /projects/{p}/profiles/compare`) |
| Why is this slow transaction slow? | `span_breakdown` adds `hot_functions` when the transaction has profiles |
| Is this timeout a CPU problem? | `get_fix_context` adds `profile_hotspots` for the issue's transaction (last 7 days) |

`profile_hotspots` returns three views of the same samples:

- `functions`: self time, charged to the innermost frame where the CPU was. Often a library or the
  runtime (`JSON.parse`, `runtime.mallocgc`).
- `in_app`: time charged to the innermost frame of the app's own code, with `spends_time_in`, the
  heaviest path into the code it calls (`JSON.parse <- parseBody`). This is the list to fix.
  `line` is the line that took the most time.
- `total_ms` / `total_share` on each function: inclusive time (the function and everything it calls).

Shares are of all profiled time matching the filter. `compare_profile_hotspots` compares each
function's inclusive share between the two releases, so different traffic volumes compare fairly;
`new_in_target` marks code that only runs in the newer release.

Filters: `since` (default 24 h; 30 d for compare), `until`, `transaction`, `release`, `environment`,
`service`, `thread`, `limit`.

A frame is in-app when the SDK says so (`in_app`), otherwise by path: `node_modules`,
`site-packages`, Go module cache and standard library, `node:` built-ins and runtime functions are
not. Samples the SDK can't tie to one transaction are kept under the transaction `""` and listed as
`(unattributed)`; they still count for project-wide and release-wide hotspots.

## Ingest format

`POST /ingest/v1/profiles` with one profile or an array (20 MB per request, gzip accepted), or a
`profile` item in `/ingest/v1/batch`:

```json
{"type": "profile", "profile_id": "0f0c…", "timestamp": "2026-12-04T10:00:00Z", "interval_ms": 10,
 "release": "2.4.0", "environment": "production", "platform": "node", "service": "api",
 "transaction": "GET /api/orders", "trace_id": "4bf92f3577b34da6a3ce929d0e0e4736",
 "frames": [{"function": "JSON.parse", "filename": "node:internal/json"},
            {"function": "loadOrders", "filename": "/srv/app/orders.js", "lineno": 42, "in_app": true}],
 "stacks": [[0, 1], [1]],
 "samples": [{"stack_id": 0, "elapsed_ms": 0}, {"stack_id": 1, "elapsed_ms": 10, "thread_id": 1,
              "transaction": "GET /api/users/:id", "trace_id": "…"}],
 "threads": {"1": {"name": "main"}}}
```

| Field | Meaning |
| --- | --- |
| `frames` | Each distinct frame once: `function`, `module`, `filename`, `abs_path`, `lineno`, `colno`, `in_app`, or `instruction_addr` for native code (symbolicated with uploaded debug files and `debug_images`, like crashes) |
| `stacks` | Lists of frame indices, **leaf first** (the frame where the CPU was, then its callers) |
| `samples` | `stack_id`; optional `elapsed_ms` since `timestamp`, `thread_id`, `count` (identical samples folded, default 1), `weight_ms` (default `interval_ms` × `count`), and `transaction` / `trace_id` / `span_id` when the sample belongs to a different transaction than the profile |
| `interval_ms` | Sampling interval (default 10) |
| `transaction`, `trace_id`, `span_id` | What the whole profile belongs to; samples can override them |
| `release`, `environment`, `platform`, `service` | As for other items |

Limits: 50,000 frames, 50,000 stacks and 200,000 samples per profile, 128 frames per stack
(the outermost are dropped). Send longer recordings as chunks.

### pprof

`POST /ingest/v1/profiles/pprof` takes a pprof protobuf (gzipped, as Go writes it, or plain)
with metadata in the query string: `transaction`, `release`, `environment`, `platform`, `service`,
`trace_id`, `profile_id`, `timestamp`. Samples are weighed by their `cpu` or `wall` nanoseconds
(else sample count × period). String labels `transaction`, `trace_id`, `span_id` and `thread` on
samples set those per sample: in Go, `pprof.Do(ctx, pprof.Labels("transaction", "GET /x"), …)`.
Locations without line info become native frames, symbolicated with the mapping's build id.

```sh
curl -X POST "$VAKA/ingest/v1/profiles/pprof?release=1.4.0&service=worker" \
  -H "X-Vaka-Key: $KEY" --data-binary @cpu.pprof
```

## Storage and privacy

Samples are folded per distinct stack, thread and transaction and stored in ClickHouse
(`profile_samples`) with the project's retention. Profiles hold function names, file paths and
line numbers, never variable values or arguments, and no user ids.
