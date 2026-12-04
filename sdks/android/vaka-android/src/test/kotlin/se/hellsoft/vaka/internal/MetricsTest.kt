package se.hellsoft.vaka.internal

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import se.hellsoft.vaka.VakaConfig
import se.hellsoft.vaka.VakaMetrics
import java.util.concurrent.Executors

class MetricsTest {
    @get:Rule val tmp = TemporaryFolder()

    private class FakeTransport : Transport {
        val bodies = ArrayList<String>()
        override fun send(body: String): SendResult = synchronized(this) { bodies.add(body); SendResult.Done }
    }

    private val config = VakaConfig(
        key = "vk_test", endpoint = "http://localhost", release = "1.2.3", environment = "test",
        flushIntervalMillis = 60_000, metricsFlushIntervalMillis = 60_000, sessionTracking = false,
    )

    private fun client(t: Transport) = Client(config, tmp.root.resolve("queue"), MemoryStore(), emptyMap(), emptyMap(), t,
        executor = Executors.newSingleThreadScheduledExecutor())

    /** Each metric item as its JSON text (the SDK only writes JSON; items are flat enough to split). */
    private fun metricItems(t: FakeTransport): List<String> = synchronized(t) {
        t.bodies.flatMap { b -> Regex("\\{\"type\":\"metric\".*?\\}(?=,\\{\"type\"|]\\})").findAll(b).map { it.value }.toList() }
    }

    private fun item(items: List<String>, name: String, extra: String = ""): String =
        items.single { it.contains("\"name\":\"$name\"") && it.contains(extra) }

    @Test fun aggregatedPerSeriesAndSentAsMetricItemsOnFlush() {
        val t = FakeTransport()
        val c = client(t)
        val m = VakaMetrics { c }
        m.count("checkout.completed", 1.0, mapOf("region" to "eu"))
        m.count("checkout.completed", 2.0, mapOf("region" to "eu"))
        m.count("checkout.completed", 1.0, mapOf("region" to "us"))
        for (v in listOf(10.0, 20.0, 30.0)) m.distribution("db.query", v, unit = "millisecond")
        m.gauge("queue.depth", 5.0)
        m.gauge("queue.depth", 3.0)
        m.set("active.accounts", "a")
        m.set("active.accounts", "a")
        m.set("active.accounts", "b")
        m.count("bad name!")
        val r = m.timing("job.run") { 7 }
        assertEquals(7, r)
        c.flush(); c.awaitIdle()

        val items = metricItems(t)
        assertEquals(items.toString(), 6, items.size)
        val eu = item(items, "checkout.completed", "\"region\":\"eu\"")
        assertTrue(eu, eu.contains("\"kind\":\"counter\""))
        assertTrue(eu, eu.contains("\"value\":3.0"))
        assertTrue(item(items, "checkout.completed", "\"region\":\"us\"").contains("\"value\":1.0"))
        val d = item(items, "db.query")
        assertTrue(d, d.contains("\"kind\":\"distribution\""))
        assertTrue(d, d.contains("\"unit\":\"millisecond\""))
        assertTrue(d, d.contains("\"values\":[10.0,20.0,30.0],\"count\":3,\"sum\":60.0,\"min\":10.0,\"max\":30.0"))
        assertTrue(d, d.contains("\"release\":\"1.2.3\""))
        assertTrue(d, d.contains("\"environment\":\"test\""))
        assertTrue(d, Regex("\"timestamp\":\"\\d{4}-\\d\\d-\\d\\dT\\d\\d:\\d\\d:\\d\\d\\.\\d{3}Z\"").containsMatchIn(d))
        val g = item(items, "queue.depth")
        assertTrue(g, g.contains("\"kind\":\"gauge\",") && g.contains("\"value\":3.0,\"count\":2,\"sum\":8.0,\"min\":3.0,\"max\":5.0"))
        val s = item(items, "active.accounts")
        assertTrue(s, s.contains("\"kind\":\"set\"") && s.contains("\"values\":[\"a\",\"b\"]"))
        val job = item(items, "job.run")
        assertTrue(job, job.contains("\"kind\":\"distribution\"") && job.contains("\"unit\":\"millisecond\""))
        assertTrue(items.none { it.contains("bad name!") })

        // Drained: the next flush sends nothing new.
        c.flush(); c.awaitIdle()
        assertEquals(6, metricItems(t).size)
    }

    @Test fun tagsAreSortedStringifiedAndCapped() {
        val agg = MetricsAggregator(Logger.NONE)
        val tags = (1..25).associate { "k%02d".format(it) to it } + ("z" to "x".repeat(300))
        agg.add(MetricsAggregator.COUNTER, "c", 1, tags, null)
        val item = agg.drain(null, null, 0).single()
        @Suppress("UNCHECKED_CAST")
        val t = item["tags"] as Map<String, String>
        assertEquals(20, t.size)
        assertEquals("k01", t.keys.first())
        assertEquals("1", t["k01"])
        assertEquals("1970-01-01T00:00:00.000Z", item["timestamp"])
        assertTrue(!item.containsKey("release"))
    }

    @Test fun noOpWithoutClient() {
        val m = VakaMetrics { null }
        m.count("x")
        assertEquals(5, m.timing("t") { 5 })
    }
}
