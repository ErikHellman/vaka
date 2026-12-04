using System.Text.Json.Nodes;
using Xunit;

namespace Vaka.Tests;

public class MetricsTests
{
    private static readonly Dictionary<string, object?> Eu = new() { ["region"] = "eu" };
    private static readonly Dictionary<string, object?> Us = new() { ["region"] = "us" };

    [Fact]
    public async Task AggregatedPerSeriesAndSentAsMetricItemsOnFlush()
    {
        var (fake, h) = FakeIngest.Init(o => { o.AutoSessions = false; o.MetricsFlushInterval = TimeSpan.FromMinutes(1); });
        using (h)
        {
            VakaSdk.Metrics.Count("checkout.completed", 1, Eu);
            VakaSdk.Metrics.Count("checkout.completed", 2, Eu);
            VakaSdk.Metrics.Count("checkout.completed", 1, Us);
            foreach (var v in new[] { 10.0, 20, 30 }) VakaSdk.Metrics.Distribution("db.query", v, unit: "millisecond");
            VakaSdk.Metrics.Gauge("queue.depth", 5);
            VakaSdk.Metrics.Gauge("queue.depth", 3);
            VakaSdk.Metrics.Set("active.accounts", "a");
            VakaSdk.Metrics.Set("active.accounts", "a");
            VakaSdk.Metrics.Set("active.accounts", "b");
            VakaSdk.Metrics.Count("bad name!");
            Assert.Equal(7, VakaSdk.Metrics.Timing("job.run", () => 7));
            Assert.Equal(8, await VakaSdk.Metrics.TimingAsync("job.async", async () => { await Task.Yield(); return 8; }));
            using (VakaSdk.Metrics.StartTimer("job.block")) { }
            Assert.Empty(fake.Items("metric"));
            Assert.True(VakaSdk.Flush(TimeSpan.FromSeconds(5)));
        }
        var m = fake.Items("metric");
        List<JsonObject> By(string name, string? region = null) =>
            m.Where(i => (string?)i["name"] == name && (region is null || (string?)i["tags"]?["region"] == region)).ToList();

        Assert.Equal(3.0, (double)By("checkout.completed", "eu").Single()["value"]!);
        Assert.Equal(1.0, (double)By("checkout.completed", "us").Single()["value"]!);
        Assert.Equal("counter", (string?)By("checkout.completed", "eu")[0]["kind"]);

        var d = By("db.query").Single();
        Assert.Equal("distribution", (string?)d["kind"]);
        Assert.Equal("millisecond", (string?)d["unit"]);
        Assert.Equal(3, (int)d["count"]!);
        Assert.Equal(60.0, (double)d["sum"]!);
        Assert.Equal(10.0, (double)d["min"]!);
        Assert.Equal(30.0, (double)d["max"]!);
        Assert.Equal(new[] { 10.0, 20, 30 }, d["values"]!.AsArray().Select(v => (double)v!));
        Assert.Null(d["tags"]);
        Assert.Null(d["trace_id"]);

        var g = By("queue.depth").Single();
        Assert.Equal("gauge", (string?)g["kind"]);
        Assert.Equal(3.0, (double)g["value"]!);
        Assert.Equal(2, (int)g["count"]!);
        Assert.Equal(8.0, (double)g["sum"]!);
        Assert.Equal(3.0, (double)g["min"]!);
        Assert.Equal(5.0, (double)g["max"]!);
        Assert.Null(g["unit"]);

        var s = By("active.accounts").Single();
        Assert.Equal("set", (string?)s["kind"]);
        Assert.Equal(new[] { "a", "b" }, s["values"]!.AsArray().Select(v => (string)v!).Order());

        foreach (var name in new[] { "job.run", "job.async", "job.block" })
        {
            var t = By(name).Single();
            Assert.Equal("distribution", (string?)t["kind"]);
            Assert.Equal("millisecond", (string?)t["unit"]);
            Assert.Equal(1, (int)t["count"]!);
        }
        Assert.Empty(By("bad name!"));
        Assert.Equal("1.2.3", (string?)d["release"]);
        Assert.Equal("test", (string?)d["environment"]);
        Assert.True(DateTimeOffset.TryParse((string?)d["timestamp"], out _));
    }

    [Fact]
    public void SentOnCloseAndCarriesTraceId()
    {
        var (fake, h) = FakeIngest.Init(o => { o.AutoSessions = false; o.MetricsFlushInterval = TimeSpan.FromMinutes(1); });
        using (var act = new System.Diagnostics.Activity("op").Start())
        {
            VakaSdk.Metrics.Count("orders", tags: new Dictionary<string, object?> { ["paid"] = true, ["n"] = 2 });
        }
        h.Dispose();
        var c = fake.Items("metric").Single();
        Assert.Equal("true", (string?)c["tags"]!["paid"]);
        Assert.Equal("2", (string?)c["tags"]!["n"]);
        Assert.Equal(32, ((string?)c["trace_id"])!.Length);
    }

    [Fact]
    public void SentByTheBackgroundTimer()
    {
        var (fake, h) = FakeIngest.Init(o => { o.AutoSessions = false; o.MetricsFlushInterval = TimeSpan.FromMilliseconds(50); });
        using (h)
        {
            VakaSdk.Metrics.Gauge("memory", 1, unit: "byte");
            var until = DateTime.UtcNow.AddSeconds(5);
            while (fake.Items("metric").Count == 0 && DateTime.UtcNow < until) Thread.Sleep(20);
        }
        Assert.Equal("byte", (string?)fake.Items("metric").Single()["unit"]);
    }

    [Fact]
    public void NoOpWhenDisabled()
    {
        using var h = VakaSdk.Init(o => { o.Key = ""; o.Endpoint = "http://x"; });
        VakaSdk.Metrics.Count("x");
        Assert.Equal(4, VakaSdk.Metrics.Timing("t", () => 4));
    }

    [Fact]
    public void AggregatorLimits()
    {
        var logs = new List<string>();
        var a = new MetricsAggregator(logs.Add);
        for (var i = 0; i < MetricsAggregator.MaxKeys + 5; i++) a.Add(MetricKind.Counter, "c" + i, 1, null, null, null, null);
        Assert.Equal(MetricsAggregator.MaxKeys, a.Count);
        a.Add(MetricKind.Counter, "", 1, null, null, null, null);
        Assert.Single(logs);
        a.Drain("1", "test");
        for (var i = 0; i < 1500; i++) a.Add(MetricKind.Distribution, "d", i, null, null, null, null);
        for (var i = 0; i < 1500; i++) a.Add(MetricKind.Set, "s", 0, i.ToString(), null, null, null);
        var items = a.Drain(null, "test");
        var d = items.Single(i => (string?)i["kind"] == "distribution");
        Assert.Equal(MetricsAggregator.MaxSamples, ((List<double>)d["values"]!).Count);
        Assert.Equal(1500L, d["count"]);
        Assert.False(d.ContainsKey("release"));
        Assert.Equal(MetricsAggregator.MaxSamples, ((List<string>)items.Single(i => (string?)i["kind"] == "set")["values"]!).Count);
    }
}
