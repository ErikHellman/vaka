package se.hellsoft.vaka

import se.hellsoft.vaka.internal.Client
import se.hellsoft.vaka.internal.MetricsAggregator

/**
 * Custom metrics, aggregated in memory and sent as `metric` items every
 * [VakaConfig.metricsFlushIntervalMillis] (default 10 s), on [Vaka.flush] and when the app goes
 * to the background. Use it as [Vaka.metrics] (`Vaka.getMetrics()` from Java). Every method is a
 * no-op before [Vaka.init].
 *
 * ```kotlin
 * Vaka.metrics.count("checkout.completed", tags = mapOf("plan" to "pro"))
 * Vaka.metrics.gauge("cache.size", cache.size.toDouble(), unit = "byte")
 * Vaka.metrics.distribution("image.decode", 12.5, unit = "millisecond")
 * Vaka.metrics.set("active.accounts", accountId)
 * val feed = Vaka.metrics.timing("feed.load") { repository.loadFeed() }
 * ```
 *
 * Names are 1 to 200 characters of letters, digits and `_ . - / :`; invalid names are dropped.
 * Up to 20 tags; keep their values low-cardinality (no user ids or raw URLs). See docs/metrics.md.
 */
public class VakaMetrics internal constructor(private val client: () -> Client?) {
    /** Adds [value] (default 1) to a counter. */
    @JvmOverloads
    public fun count(name: String, value: Double = 1.0, tags: Map<String, Any?>? = null, unit: String? = null) {
        record(MetricsAggregator.COUNTER, name, value, tags, unit)
    }

    /** Records the current value of something (queue depth, memory, cache size). */
    @JvmOverloads
    public fun gauge(name: String, value: Double, tags: Map<String, Any?>? = null, unit: String? = null) {
        record(MetricsAggregator.GAUGE, name, value, tags, unit)
    }

    /** Records one sample of a distribution (latency, size); percentiles are computed server-side. */
    @JvmOverloads
    public fun distribution(name: String, value: Double, tags: Map<String, Any?>? = null, unit: String? = null) {
        record(MetricsAggregator.DISTRIBUTION, name, value, tags, unit)
    }

    /** Counts unique members (account ids, tenants). Members are hashed by Vaka, never stored. */
    @JvmOverloads
    public fun set(name: String, value: String, tags: Map<String, Any?>? = null, unit: String? = null) {
        record(MetricsAggregator.SET, name, value, tags, unit)
    }

    /** Counts unique numeric members. */
    @JvmOverloads
    public fun set(name: String, value: Long, tags: Map<String, Any?>? = null, unit: String? = null) {
        record(MetricsAggregator.SET, name, value, tags, unit)
    }

    /**
     * Runs [block] and records its duration in milliseconds as a distribution with unit
     * `millisecond`, also when it throws. Returns what [block] returned.
     */
    @JvmSynthetic
    public inline fun <T> timing(name: String, tags: Map<String, Any?>? = null, block: () -> T): T {
        val t0 = System.nanoTime()
        try {
            return block()
        } finally {
            distribution(name, (System.nanoTime() - t0) / 1_000_000.0, tags, "millisecond")
        }
    }

    /** [timing] for Java callers: runs [block] and records its duration in milliseconds. */
    @Throws(Exception::class)
    public fun <T> timeCallable(name: String, tags: Map<String, Any?>?, block: java.util.concurrent.Callable<T>): T =
        timing(name, tags) { block.call() }

    private fun record(kind: String, name: String, value: Any, tags: Map<String, Any?>?, unit: String?) {
        client()?.recordMetric(kind, name, value, tags, unit)
    }
}
