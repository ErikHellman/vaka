package se.hellsoft.vaka.jvm;

import java.util.Map;
import java.util.concurrent.Callable;
import java.util.function.Supplier;
import se.hellsoft.vaka.jvm.internal.MetricsAggregator;

/**
 * Custom metrics, aggregated in memory and sent as {@code metric} items every
 * {@link VakaOptions.Builder#metricsFlushInterval metricsFlushInterval} (default 10 s) and on
 * {@link Vaka#flush} / {@link Vaka#close}. Get it from {@link Vaka#metrics()} or
 * {@link VakaClient#metrics()}; every method is a no-op while the SDK is not initialised.
 *
 * <pre>{@code
 * Vaka.metrics().count("checkout.completed", 1, Map.of("region", "eu"));
 * Vaka.metrics().gauge("queue.depth", queue.size());
 * Vaka.metrics().distribution("db.query", 12.5, null, "millisecond");
 * Vaka.metrics().set("active.accounts", accountId);
 * Order o = Vaka.metrics().timing("checkout.duration", () -> checkout(cart));
 * }</pre>
 *
 * <p>Names are 1 to 200 characters of letters, digits and {@code _ . - / :}; invalid names are
 * dropped. Up to 20 tags; keep their values low-cardinality (no user ids or raw URLs). See
 * docs/metrics.md for the wire format and server-side limits.
 */
public final class Metrics {
    private final Supplier<VakaClient> client;

    Metrics(Supplier<VakaClient> client) { this.client = client; }

    /** Adds 1 to a counter. */
    public void count(String name) { count(name, 1, null, null); }

    /** Adds {@code value} to a counter. */
    public void count(String name, double value) { count(name, value, null, null); }

    /** Adds {@code value} to a counter with tags. */
    public void count(String name, double value, Map<String, ?> tags) { count(name, value, tags, null); }

    /** Adds {@code value} to a counter with tags (may be null) and a unit (may be null). */
    public void count(String name, double value, Map<String, ?> tags, String unit) {
        record(MetricsAggregator.COUNTER, name, value, tags, unit);
    }

    /** Records the current value of something (queue depth, memory, connections). */
    public void gauge(String name, double value) { gauge(name, value, null, null); }

    public void gauge(String name, double value, Map<String, ?> tags) { gauge(name, value, tags, null); }

    public void gauge(String name, double value, Map<String, ?> tags, String unit) {
        record(MetricsAggregator.GAUGE, name, value, tags, unit);
    }

    /** Records one sample of a distribution (latency, size); percentiles are computed server-side. */
    public void distribution(String name, double value) { distribution(name, value, null, null); }

    public void distribution(String name, double value, Map<String, ?> tags) { distribution(name, value, tags, null); }

    public void distribution(String name, double value, Map<String, ?> tags, String unit) {
        record(MetricsAggregator.DISTRIBUTION, name, value, tags, unit);
    }

    /** Counts unique members (account ids, tenants). Members are hashed by Vaka, never stored. */
    public void set(String name, String value) { set(name, value, null, null); }

    public void set(String name, String value, Map<String, ?> tags) { set(name, value, tags, null); }

    public void set(String name, String value, Map<String, ?> tags, String unit) {
        record(MetricsAggregator.SET, name, value, tags, unit);
    }

    /** Counts unique numeric members. */
    public void set(String name, long value) { set(name, value, null, null); }

    public void set(String name, long value, Map<String, ?> tags) { set(name, value, tags, null); }

    public void set(String name, long value, Map<String, ?> tags, String unit) {
        record(MetricsAggregator.SET, name, value, tags, unit);
    }

    /**
     * Runs {@code fn} and records its duration in milliseconds as a distribution with unit
     * {@code millisecond}, also when it throws. Returns what {@code fn} returned.
     */
    public <T> T timing(String name, Supplier<T> fn) { return timing(name, null, fn); }

    public <T> T timing(String name, Map<String, ?> tags, Supplier<T> fn) {
        long t0 = System.nanoTime();
        try {
            return fn.get();
        } finally {
            recordDuration(name, tags, t0);
        }
    }

    /** {@link #timing(String, Supplier)} for code without a result. */
    public void timing(String name, Runnable fn) { timing(name, null, fn); }

    public void timing(String name, Map<String, ?> tags, Runnable fn) {
        long t0 = System.nanoTime();
        try {
            fn.run();
        } finally {
            recordDuration(name, tags, t0);
        }
    }

    /** {@link #timing(String, Supplier)} for code that throws checked exceptions. */
    public <T> T timeCallable(String name, Map<String, ?> tags, Callable<T> fn) throws Exception {
        long t0 = System.nanoTime();
        try {
            return fn.call();
        } finally {
            recordDuration(name, tags, t0);
        }
    }

    private void recordDuration(String name, Map<String, ?> tags, long t0) {
        record(MetricsAggregator.DISTRIBUTION, name, (System.nanoTime() - t0) / 1_000_000.0, tags, "millisecond");
    }

    private void record(String kind, String name, Object value, Map<String, ?> tags, String unit) {
        VakaClient c = client.get();
        if (c != null) c.recordMetric(kind, name, value, tags, unit);
    }
}
