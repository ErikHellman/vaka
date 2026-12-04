import asyncio

import vaka


def test_metrics_aggregated_and_sent_on_flush(server):
    vaka.init(key="vk_test", endpoint=server.url, release="1.2.3", environment="test",
              flush_interval=0.2, metrics_flush_interval=60, sessions=False)
    m = vaka.metrics
    m.count("checkout.completed", tags={"region": "eu"})
    m.count("checkout.completed", 2, tags={"region": "eu"})
    m.count("checkout.completed", tags={"region": "us"})
    for v in (10, 20, 30):
        m.distribution("db.query", v, unit="millisecond")
    m.gauge("queue.depth", 5)
    m.gauge("queue.depth", 3)
    m.set("active.accounts", "a")
    m.set("active.accounts", "a")
    m.set("active.accounts", "b")
    m.count("bad name!")

    with m.timing("job.run"):
        pass

    @m.timing("job.decorated", tags={"region": "eu"})
    def work():
        return 7

    @m.timing("job.async")
    async def awork():
        return 8

    assert work() == 7
    assert asyncio.run(awork()) == 8
    assert server.items("metric") == []  # buffered until flush

    assert vaka.flush(2.0)
    items = server.items("metric")

    def by(name, region=None):
        return [i for i in items if i["name"] == name and (region is None or i.get("tags", {}).get("region") == region)]

    assert by("checkout.completed", "eu")[0]["value"] == 3
    assert by("checkout.completed", "us")[0]["value"] == 1
    assert by("checkout.completed", "eu")[0]["kind"] == "counter"
    [d] = by("db.query")
    assert [d["kind"], d["unit"], d["count"], d["sum"], d["min"], d["max"], d["values"]] == [
        "distribution", "millisecond", 3, 60, 10, 30, [10, 20, 30]]
    assert "tags" not in d and "trace_id" not in d
    [g] = by("queue.depth")
    assert [g["kind"], g["value"], g["count"], g["sum"], g["min"], g["max"]] == ["gauge", 3, 2, 8, 3, 5]
    assert sorted(by("active.accounts")[0]["values"]) == ["a", "b"]
    for name in ("job.run", "job.decorated", "job.async"):
        [t] = by(name)
        assert (t["kind"], t["unit"], t["count"]) == ("distribution", "millisecond", 1)
    assert by("job.decorated")[0]["tags"] == {"region": "eu"}
    assert by("bad name!") == []
    assert (d["release"], d["environment"]) == ("1.2.3", "test")
    assert d["timestamp"].endswith("Z")

    # drained: a second flush sends nothing new
    n = len(items)
    vaka.flush(1.0)
    assert len(server.items("metric")) == n


def test_metrics_sent_on_shutdown_and_through_before_send(server):
    seen = []

    def before_send(item):
        if item["type"] == "metric":
            seen.append(item["name"])
            if item["name"] == "drop.me":
                return None
        return item

    vaka.init(key="vk_test", endpoint=server.url, before_send=before_send, sessions=False, metrics_flush_interval=60)
    vaka.metrics.count("kept")
    vaka.metrics.count("drop.me")
    vaka.shutdown(timeout=2)
    assert sorted(seen) == ["drop.me", "kept"]
    assert [i["name"] for i in server.items("metric")] == ["kept"]


def test_metrics_background_interval(server):
    vaka.init(key="vk_test", endpoint=server.url, flush_interval=0.1, metrics_flush_interval=0.1, sessions=False)
    vaka.metrics.gauge("mem.used", 42, unit="byte")
    [g] = server.wait_for(lambda it: it["type"] == "metric")
    assert (g["value"], g["unit"]) == (42, "byte")


def test_metrics_series_cap(server, monkeypatch):
    from vaka import metrics as mod

    monkeypatch.setattr(mod, "MAX_KEYS", 3)
    vaka.init(key="vk_test", endpoint=server.url, sessions=False, metrics_flush_interval=60)
    for i in range(5):
        vaka.metrics.count("c", tags={"i": i})
    vaka.metrics.count("c", tags={"i": 0})
    vaka.flush(2.0)
    items = server.items("metric")
    assert len(items) == 3
    assert [i["value"] for i in items if i["tags"] == {"i": "0"}] == [2]


def test_metrics_noop_without_init():
    vaka.metrics.count("x")
    vaka.metrics.distribution("x", 1)
    with vaka.metrics.timing("x"):
        pass
