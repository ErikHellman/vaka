import json
import threading
import time

import pytest

import vaka


def _profiles(server):
    with server.lock:
        return [json.loads(b) for p, _, b in server.requests if p.startswith("/ingest/v1/profiles")]


def _busy_report(seconds):
    end = time.monotonic() + seconds
    x = 0
    while time.monotonic() < end:
        x += sum(range(50))
    return x


def _samples(profiles):
    out = []
    for p in profiles:
        for s in p["samples"]:
            out.append((s, [p["frames"][i] for i in p["stacks"][s["stack_id"]]], p))
    return out


def test_profiler_sends_folded_samples(server):
    vaka.init(key="vk_test", endpoint=server.url, release="1.2.3", environment="test", service="reports",
              profiles_sample_rate=1.0, profile_interval=0.005, profile_chunk=0.2, sessions=False)
    worker = threading.Thread(target=_busy_report, args=(0.4,), name="report-worker")
    worker.start()
    worker.join()
    idle = threading.Event()
    waiter = threading.Thread(target=idle.wait, args=(0.3,), name="idle-waiter")
    waiter.start()
    waiter.join()
    vaka.shutdown(timeout=2)
    profiles = _profiles(server)
    assert len(profiles) >= 2
    p = profiles[0]
    assert p["type"] == "profile" and p["platform"] == "python"
    assert p["release"] == "1.2.3" and p["service"] == "reports" and p["environment"] == "test"
    busy = [(s, st, pr) for s, st, pr in _samples(profiles) if any(f["function"] == "_busy_report" for f in st)]
    assert busy, "busy function sampled"
    s, stack, pr = busy[0]
    assert pr["threads"][s["thread_id"]]["name"] == "report-worker"
    frame = next(f for f in stack if f["function"] == "_busy_report")
    assert frame["in_app"] is True and frame["lineno"] > 0
    # Idle waits and the SDK's own threads are not sampled.
    names = {t["name"] for pr in profiles for t in pr["threads"].values()}
    assert "idle-waiter" not in names
    assert not any(n.startswith("vaka") for n in names)


def test_profiler_off_by_default(server):
    c = vaka.init(key="vk_test", endpoint=server.url, sessions=False)
    assert c.profiler is None
    vaka.shutdown(timeout=1)
    assert _profiles(server) == []


def test_profiler_ties_samples_to_root_span(server):
    pytest.importorskip("opentelemetry.sdk")
    from opentelemetry import trace

    import vaka.otel

    vaka.init(key="vk_test", endpoint=server.url, profiles_sample_rate=1.0, profile_interval=0.005, profile_chunk=5, sessions=False)
    tp, _ = vaka.otel.setup(set_global=False, logs=False)
    tracer = tp.get_tracer("test")
    result = {}

    def handle():
        with tracer.start_as_current_span("GET /report", kind=trace.SpanKind.SERVER) as span:
            result["trace"] = format(span.get_span_context().trace_id, "032x")
            _busy_report(0.2)

    t = threading.Thread(target=handle)
    t.start()
    t.join()
    vaka.shutdown(timeout=2)
    tp.shutdown()
    busy = [s for s, st, _ in _samples(_profiles(server)) if any(f["function"] == "_busy_report" for f in st)]
    assert busy and all(s.get("trace_id") == result["trace"] for s in busy)
