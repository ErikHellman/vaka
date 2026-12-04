package se.hellsoft.vaka.internal

import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.TimeZone
import java.util.concurrent.ThreadLocalRandom

/**
 * Custom metrics buffered in memory: one entry per (kind, name, unit, tags). Counters add up,
 * gauges keep count/sum/min/max/last, distributions keep count/sum/min/max plus up to 1000
 * samples (reservoir sampled beyond that), sets keep up to 1000 unique members. [drain] turns
 * everything into `metric` ingest items. Thread-safe.
 */
internal class MetricsAggregator(private val log: Logger) {
    private class Entry(val kind: String, val name: String, val unit: String?, val tags: Map<String, String>?) {
        var count = 0L
        var sum = 0.0
        var min = Double.POSITIVE_INFINITY
        var max = Double.NEGATIVE_INFINITY
        var last = 0.0
        val values = ArrayList<Double>()
        var offered = 0L
        val members: LinkedHashSet<String>? = if (kind == SET) LinkedHashSet() else null
    }

    private val entries = LinkedHashMap<String, Entry>()
    private var warned = false

    /** [value] is a number (or numeric string) for counters, gauges and distributions, anything for sets. */
    @Synchronized
    fun add(kind: String, name: String, value: Any, tags: Map<String, Any?>?, unit: String?) {
        if (!NAME.matches(name)) {
            warn("metric name \"$name\" is invalid (1-200 of letters, digits, _ . - / :); dropped")
            return
        }
        var n = Double.NaN
        if (kind != SET) {
            n = (value as? Number)?.toDouble() ?: value.toString().trim().toDoubleOrNull() ?: return
            if (n.isNaN() || n.isInfinite()) return
        }
        val u = unit?.takeIf { it.isNotEmpty() }
        val t = normTags(tags)
        val key = "$kind\u0000$name\u0000${u ?: ""}\u0000${t ?: ""}"
        val e = entries[key] ?: run {
            if (entries.size >= MAX_KEYS) {
                warn("more than $MAX_KEYS metric series buffered; dropping new ones until the next flush")
                return
            }
            Entry(kind, name, u, t).also { entries[key] = it }
        }
        e.count++
        if (kind == SET) {
            if (e.members!!.size < MAX_SAMPLES) e.members.add(memberString(value))
            return
        }
        e.sum += n
        e.min = minOf(e.min, n)
        e.max = maxOf(e.max, n)
        e.last = n
        if (kind == DISTRIBUTION) {
            e.offered++
            if (e.values.size < MAX_SAMPLES) {
                e.values.add(n)
            } else {
                val j = ThreadLocalRandom.current().nextLong(e.offered)
                if (j < MAX_SAMPLES) e.values[j.toInt()] = n
            }
        }
    }

    @get:Synchronized val size: Int get() = entries.size

    /** Takes everything buffered as ingest items, timestamped [nowMillis]. */
    fun drain(release: String?, environment: String?, nowMillis: Long): List<Map<String, Any?>> {
        val taken = synchronized(this) { ArrayList(entries.values).also { entries.clear() } }
        if (taken.isEmpty()) return emptyList()
        val ts = iso(nowMillis)
        return taken.map { e ->
            val item = linkedMapOf<String, Any?>("type" to "metric", "name" to e.name, "kind" to e.kind, "timestamp" to ts)
            if (release != null) item["release"] = release
            if (environment != null) item["environment"] = environment
            e.unit?.let { item["unit"] = it }
            e.tags?.let { item["tags"] = it }
            when (e.kind) {
                COUNTER -> item["value"] = e.sum
                GAUGE -> {
                    item["value"] = e.last
                    item.putSummary(e)
                }
                DISTRIBUTION -> {
                    item["values"] = e.values
                    item.putSummary(e)
                }
                else -> item["values"] = ArrayList(e.members!!)
            }
            item
        }
    }

    private fun MutableMap<String, Any?>.putSummary(e: Entry) {
        put("count", e.count)
        put("sum", e.sum)
        put("min", e.min)
        put("max", e.max)
    }

    private fun warn(msg: String) {
        if (warned) return
        warned = true
        log.warn(msg)
    }

    companion object {
        const val COUNTER = "counter"
        const val GAUGE = "gauge"
        const val DISTRIBUTION = "distribution"
        const val SET = "set"
        const val MAX_SAMPLES = 1000
        const val MAX_KEYS = 2000
        private const val MAX_TAGS = 20
        private const val MAX_TAG_VALUE = 200
        private val NAME = Regex("^[A-Za-z0-9_.\\-/:]{1,200}$")

        private fun normTags(tags: Map<String, Any?>?): Map<String, String>? {
            if (tags.isNullOrEmpty()) return null
            val out = LinkedHashMap<String, String>()
            for ((k, v) in tags.entries.filter { it.value != null }.sortedBy { it.key }) {
                if (out.size >= MAX_TAGS) break
                out[k] = v.toString().take(MAX_TAG_VALUE)
            }
            return out.takeIf { it.isNotEmpty() }
        }

        private fun memberString(value: Any): String {
            if (value is Double || value is Float) {
                val d = (value as Number).toDouble()
                if (d == Math.rint(d) && Math.abs(d) < 1e15) return d.toLong().toString()
            }
            return value.toString()
        }

        // java.time needs API 26; minSdk is 21.
        private fun iso(millis: Long): String =
            SimpleDateFormat("yyyy-MM-dd'T'HH:mm:ss.SSS'Z'", Locale.US).apply { timeZone = TimeZone.getTimeZone("UTC") }.format(Date(millis))
    }
}
