# Profiling

A profiler samples the call stack of a running app many times each second. Vaka stores the
samples. Then it can answer these questions:

- Which function, in which file and line, uses the CPU time of this endpoint?
- Which code became more expensive in the new release?

Spans tell you *that* a transaction is slow. Profiles tell you *where* in the code the time goes,
also the time that no span covers.

Profiles are linked to transactions (the same names as in [performance.md](performance.md)),
traces and releases. Thus an agent can go from `slow_endpoints` to the hot function with one more
call.

## Turn on profiling

| SDK | How |
| --- | --- |
| Node | `init({ profilesSampleRate: 0.1 })`. The V8 CPU profiler runs in the sampled share of processes and sends a chunk every 30 s. See [sdk-node.md](sdk-node.md). |
| Python | `vaka.init(profiles_sample_rate=0.1)`. A sampling thread reads the stack of each thread 100 times each second. See [sdk-python.md](sdk-python.md). |
| Go | `vaka.StartProfiler(vaka.ProfilerOptions{})`. Uploads `runtime/pprof` CPU profiles. See [sdk-go.md](sdk-go.md). |
| Anything that writes pprof | `POST /ingest/v1/profiles/pprof` (see below). |

Profiling uses CPU (a few percent at the default rates). Thus the sample rate selects which
processes do profiling, not which requests. Start with 0.1 for busy services and 1.0 for small
services.

## Questions for an agent

| Question | Tool (REST) |
| --- | --- |
| Does profiling work? Which transactions have profiles? | `list_profiles` (`GET /projects/{p}/profiles`) |
| Where does `GET /api/orders` use its CPU time? | `profile_hotspots` with `transaction` (`GET /projects/{p}/profiles/hotspots`) |
| What became slower in release 2.4.0? | `compare_profile_hotspots` with `base`, `target` (`GET /projects/{p}/profiles/compare`) |
| Why is this slow transaction slow? | `span_breakdown` adds `hot_functions` when the transaction has profiles. |
| Is this timeout a CPU problem? | `get_fix_context` adds `profile_hotspots` for the transaction of the issue (last 7 days). |

`profile_hotspots` returns three views of the same samples:

- `functions`: self time. Vaka gives the time to the innermost frame where the CPU was. This is
  frequently a library or the runtime (`JSON.parse`, `runtime.mallocgc`).
- `in_app`: Vaka gives the time to the innermost frame of the app's own code. `spends_time_in`
  shows the heaviest path into the code that it calls (`JSON.parse <- parseBody`). This is the
  list to fix. `line` is the line that used the most time.
- `total_ms` / `total_share` on each function: inclusive time (the function and all code that it
  calls).

Shares are relative to all profiled time that matches the filter. `compare_profile_hotspots`
compares the inclusive share of each function between the two releases. Thus different traffic
volumes do not change the result. `new_in_target` marks code that runs only in the newer release.

Filters: `since` (default 24 h; 30 d for compare), `until`, `transaction`, `release`,
`environment`, `service`, `thread`, `limit`.

A frame is in-app when the SDK says so (`in_app`). If the SDK does not say, Vaka uses the path:
`node_modules`, `site-packages`, the Go module cache and standard library, `node:` built-ins and
runtime functions are not in-app.

When the SDK cannot link samples to one transaction, Vaka keeps them under the transaction `""`
and lists them as `(unattributed)`. They still count for hotspots of the project and of the
release.

## Ingest format

Send one profile or an array to `POST /ingest/v1/profiles` (20 MB for each request, gzip
accepted), or send a `profile` item in `/ingest/v1/batch`:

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
| `frames` | Each distinct frame one time: `function`, `module`, `filename`, `abs_path`, `lineno`, `colno`, `in_app`. For native code, `instruction_addr`. Vaka symbolicates native frames with uploaded debug files and `debug_images`, as for crashes. |
| `stacks` | Lists of frame indices, **leaf first** (the frame where the CPU was, then its callers). |
| `samples` | `stack_id`. Optional: `elapsed_ms` since `timestamp`, `thread_id`, `count` (identical samples together, default 1), `weight_ms` (default `interval_ms` × `count`), and `transaction` / `trace_id` / `span_id` when the sample is for a different transaction than the profile. |
| `interval_ms` | The sampling interval (default 10). |
| `transaction`, `trace_id`, `span_id` | The context of the full profile. Samples can override them. |
| `release`, `environment`, `platform`, `service` | As for other items. |

Limits for each profile: 50,000 frames, 50,000 stacks, 200,000 samples and 128 frames for each
stack. Vaka drops the outermost frames above the limit. Send longer recordings as chunks.

### pprof

`POST /ingest/v1/profiles/pprof` accepts a pprof protobuf (gzipped, as Go writes it, or plain).
Give the metadata in the query string: `transaction`, `release`, `environment`, `platform`,
`service`, `trace_id`, `profile_id`, `timestamp`.

- Vaka weighs samples by their `cpu` or `wall` nanoseconds (else sample count × period).
- The string labels `transaction`, `trace_id`, `span_id` and `thread` on samples set these
  values for each sample. In Go: `pprof.Do(ctx, pprof.Labels("transaction", "GET /x"), …)`.
- Locations without line information become native frames. Vaka symbolicates them with the
  build id of the mapping.

```sh
curl -X POST "$VAKA/ingest/v1/profiles/pprof?release=1.4.0&service=worker" \
  -H "X-Vaka-Key: $KEY" --data-binary @cpu.pprof
```

## Storage and privacy

Vaka adds samples together for each distinct stack, thread and transaction and stores them in
ClickHouse (`profile_samples`) with the retention of the project. Profiles contain function
names, file paths and line numbers. They never contain variable values, arguments or user ids.
