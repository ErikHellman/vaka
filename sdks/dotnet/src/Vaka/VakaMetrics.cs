using System.Diagnostics;
using System.Globalization;
using System.Text;
using System.Text.RegularExpressions;

namespace Vaka;

public static partial class VakaSdk
{
    /// <summary>
    /// Custom metrics: counters, gauges, distributions and sets, aggregated in memory and sent as
    /// <c>metric</c> items every <see cref="VakaOptions.MetricsFlushInterval"/> (default 10 s), on
    /// <see cref="Flush"/> and on shutdown. See docs/metrics.md for the wire format.
    /// <code>
    /// VakaSdk.Metrics.Count("checkout.completed", tags: new Dictionary&lt;string, object?&gt; { ["region"] = "eu" });
    /// VakaSdk.Metrics.Gauge("queue.depth", 42);
    /// VakaSdk.Metrics.Distribution("db.query", 12.5, unit: "millisecond");
    /// VakaSdk.Metrics.Set("active.accounts", accountId);
    /// using (VakaSdk.Metrics.StartTimer("job.run")) { RunJob(); }
    /// </code>
    /// Names are 1-200 characters of letters, digits and <c>_ . - / :</c>. Tags (at most 20) should be
    /// low-cardinality: no user ids or raw URLs. Every method is a no-op when the SDK is disabled.
    /// </summary>
    public static class Metrics
    {
        /// <summary>Add <paramref name="value"/> (default 1) to a counter.</summary>
        public static void Count(string name, double value = 1, IReadOnlyDictionary<string, object?>? tags = null, string? unit = null) =>
            Record(MetricKind.Counter, name, value, null, tags, unit);

        /// <summary>Record the current value of something (queue depth, memory, connections).</summary>
        public static void Gauge(string name, double value, IReadOnlyDictionary<string, object?>? tags = null, string? unit = null) =>
            Record(MetricKind.Gauge, name, value, null, tags, unit);

        /// <summary>Record one sample of a distribution (latency, size); percentiles are computed server-side.</summary>
        public static void Distribution(string name, double value, IReadOnlyDictionary<string, object?>? tags = null, string? unit = null) =>
            Record(MetricKind.Distribution, name, value, null, tags, unit);

        /// <summary>Count unique members (account ids, tenants). Members are hashed by Vaka, never stored.</summary>
        public static void Set(string name, string value, IReadOnlyDictionary<string, object?>? tags = null, string? unit = null) =>
            Record(MetricKind.Set, name, 0, value, tags, unit);

        /// <summary>Count unique numeric members (account ids, tenants). Members are hashed by Vaka, never stored.</summary>
        public static void Set(string name, long value, IReadOnlyDictionary<string, object?>? tags = null, string? unit = null) =>
            Record(MetricKind.Set, name, 0, value.ToString(CultureInfo.InvariantCulture), tags, unit);

        /// <summary>
        /// Start timing; disposing the returned handle records the elapsed milliseconds as a distribution
        /// with unit <c>millisecond</c>. Use it with <c>using</c>.
        /// </summary>
        public static IDisposable StartTimer(string name, IReadOnlyDictionary<string, object?>? tags = null) => new Timer(name, tags);

        /// <summary>Run <paramref name="action"/> and record its duration in milliseconds as a distribution.</summary>
        public static void Timing(string name, Action action, IReadOnlyDictionary<string, object?>? tags = null)
        {
            ArgumentNullException.ThrowIfNull(action);
            using (StartTimer(name, tags)) action();
        }

        /// <summary>Run <paramref name="func"/>, record its duration in milliseconds as a distribution and return its result.</summary>
        public static T Timing<T>(string name, Func<T> func, IReadOnlyDictionary<string, object?>? tags = null)
        {
            ArgumentNullException.ThrowIfNull(func);
            using (StartTimer(name, tags)) return func();
        }

        /// <summary>Await <paramref name="func"/> and record its duration in milliseconds as a distribution.</summary>
        public static async Task TimingAsync(string name, Func<Task> func, IReadOnlyDictionary<string, object?>? tags = null)
        {
            ArgumentNullException.ThrowIfNull(func);
            using (StartTimer(name, tags)) await func().ConfigureAwait(false);
        }

        /// <summary>Await <paramref name="func"/>, record its duration in milliseconds as a distribution and return its result.</summary>
        public static async Task<T> TimingAsync<T>(string name, Func<Task<T>> func, IReadOnlyDictionary<string, object?>? tags = null)
        {
            ArgumentNullException.ThrowIfNull(func);
            using (StartTimer(name, tags)) return await func().ConfigureAwait(false);
        }

        private static void Record(MetricKind kind, string name, double value, string? member, IReadOnlyDictionary<string, object?>? tags, string? unit)
        {
            var c = _client;
            if (c is null) return;
            string? traceId = Activity.Current is { } act && act.TraceId != default ? act.TraceId.ToHexString() : null;
            c.Metrics.Add(kind, name, value, member, tags, unit, traceId);
        }

        private sealed class Timer(string name, IReadOnlyDictionary<string, object?>? tags) : IDisposable
        {
            private readonly long _start = Stopwatch.GetTimestamp();
            private int _done;

            public void Dispose()
            {
                if (Interlocked.Exchange(ref _done, 1) == 1) return;
                Record(MetricKind.Distribution, name, Stopwatch.GetElapsedTime(_start).TotalMilliseconds, null, tags, "millisecond");
            }
        }
    }
}

internal enum MetricKind { Counter, Gauge, Distribution, Set }

/// <summary>
/// In-memory metric buffer: one entry per (kind, name, unit, tags). Counters add up, gauges keep
/// count/sum/min/max/last, distributions keep count/sum/min/max plus up to 1000 samples (reservoir),
/// sets keep up to 1000 unique members.
/// </summary>
internal sealed partial class MetricsAggregator(Action<string> log)
{
    internal const int MaxSamples = 1000;
    internal const int MaxKeys = 2000;
    private const int MaxTags = 20;
    private const int MaxTagValue = 200;

    [GeneratedRegex(@"^[A-Za-z0-9_.\-/:]{1,200}$")]
    private static partial Regex NameRegex();

    private readonly object _lock = new();
    private Dictionary<string, Entry> _entries = new();
    private bool _warned;

    private sealed class Entry
    {
        public MetricKind Kind;
        public string Name = "";
        public string? Unit;
        public SortedDictionary<string, string>? Tags;
        public long Count;
        public double Sum;
        public double Min = double.PositiveInfinity;
        public double Max = double.NegativeInfinity;
        public double Last;
        public List<double>? Values;
        public long Offered;
        public HashSet<string>? Members;
        public string? TraceId;
    }

    public int Count { get { lock (_lock) return _entries.Count; } }

    public void Add(MetricKind kind, string name, double value, string? member, IReadOnlyDictionary<string, object?>? tags, string? unit, string? traceId)
    {
        if (name is null || !NameRegex().IsMatch(name))
        {
            Warn($"metric name \"{name}\" is invalid (1-200 of letters, digits, _ . - / :); dropped");
            return;
        }
        if (kind != MetricKind.Set && !double.IsFinite(value)) return;
        if (kind == MetricKind.Set && member is null) return;
        if (string.IsNullOrEmpty(unit)) unit = null;
        var t = NormTags(tags);
        var key = Key(kind, name, unit, t);
        lock (_lock)
        {
            if (!_entries.TryGetValue(key, out var e))
            {
                if (_entries.Count >= MaxKeys)
                {
                    Warn($"more than {MaxKeys} metric series buffered; dropping new ones until the next flush");
                    return;
                }
                e = new Entry { Kind = kind, Name = name, Unit = unit, Tags = t };
                if (kind == MetricKind.Set) e.Members = new HashSet<string>();
                if (kind == MetricKind.Distribution) e.Values = new List<double>();
                _entries[key] = e;
            }
            if (traceId is not null) e.TraceId = traceId;
            e.Count++;
            if (kind == MetricKind.Set)
            {
                if (e.Members!.Count < MaxSamples) e.Members.Add(member!);
                return;
            }
            e.Sum += value;
            e.Min = Math.Min(e.Min, value);
            e.Max = Math.Max(e.Max, value);
            e.Last = value;
            if (kind == MetricKind.Distribution)
            {
                e.Offered++;
                if (e.Values!.Count < MaxSamples) e.Values.Add(value);
                else
                {
                    var j = Random.Shared.NextInt64(e.Offered);
                    if (j < MaxSamples) e.Values[(int)j] = value;
                }
            }
        }
    }

    /// <summary>Take everything buffered as ingest items.</summary>
    public List<Dictionary<string, object?>> Drain(string? release, string environment)
    {
        Dictionary<string, Entry> entries;
        lock (_lock)
        {
            if (_entries.Count == 0) return new();
            entries = _entries;
            _entries = new();
        }
        var ts = DateTimeOffset.UtcNow.ToString("yyyy-MM-dd'T'HH:mm:ss.fff'Z'", CultureInfo.InvariantCulture);
        var items = new List<Dictionary<string, object?>>(entries.Count);
        foreach (var e in entries.Values)
        {
            var m = new Dictionary<string, object?>
            {
                ["type"] = "metric",
                ["name"] = e.Name,
                ["kind"] = KindName(e.Kind),
                ["timestamp"] = ts,
                ["environment"] = environment,
            };
            if (!string.IsNullOrEmpty(release)) m["release"] = release;
            if (e.Unit is not null) m["unit"] = e.Unit;
            if (e.Tags is not null) m["tags"] = new Dictionary<string, string>(e.Tags);
            if (e.TraceId is not null) m["trace_id"] = e.TraceId;
            switch (e.Kind)
            {
                case MetricKind.Counter:
                    m["value"] = e.Sum;
                    break;
                case MetricKind.Gauge:
                    m["value"] = e.Last;
                    m["count"] = e.Count;
                    m["sum"] = e.Sum;
                    m["min"] = e.Min;
                    m["max"] = e.Max;
                    break;
                case MetricKind.Distribution:
                    m["values"] = e.Values;
                    m["count"] = e.Count;
                    m["sum"] = e.Sum;
                    m["min"] = e.Min;
                    m["max"] = e.Max;
                    break;
                case MetricKind.Set:
                    m["values"] = e.Members!.ToList();
                    break;
            }
            items.Add(m);
        }
        return items;
    }

    private void Warn(string message)
    {
        lock (_lock)
        {
            if (_warned) return;
            _warned = true;
        }
        log(message);
    }

    private static string KindName(MetricKind k) => k switch
    {
        MetricKind.Counter => "counter",
        MetricKind.Gauge => "gauge",
        MetricKind.Distribution => "distribution",
        _ => "set",
    };

    private static string Key(MetricKind kind, string name, string? unit, SortedDictionary<string, string>? tags)
    {
        var sb = new StringBuilder().Append((int)kind).Append('\0').Append(name).Append('\0').Append(unit).Append('\0');
        if (tags is not null) foreach (var (k, v) in tags) sb.Append(k).Append('\u0001').Append(v).Append('\u0002');
        return sb.ToString();
    }

    private static SortedDictionary<string, string>? NormTags(IReadOnlyDictionary<string, object?>? tags)
    {
        if (tags is null || tags.Count == 0) return null;
        SortedDictionary<string, string>? all = null;
        foreach (var (k, v) in tags)
        {
            if (v is null) continue;
            var s = v switch
            {
                bool b => b ? "true" : "false",
                IFormattable f => f.ToString(null, CultureInfo.InvariantCulture),
                _ => v.ToString() ?? "",
            };
            if (s.Length > MaxTagValue) s = s[..MaxTagValue];
            (all ??= new SortedDictionary<string, string>(StringComparer.Ordinal))[k] = s;
        }
        if (all is null || all.Count <= MaxTags) return all;
        var kept = new SortedDictionary<string, string>(StringComparer.Ordinal);
        foreach (var (k, v) in all.Take(MaxTags)) kept[k] = v;
        return kept;
    }
}
