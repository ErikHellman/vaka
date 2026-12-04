package se.hellsoft.vaka.jvm;

import static org.junit.jupiter.api.Assertions.*;

import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;

@SuppressWarnings("unchecked")
class MetricsTest {
    private final FakeTransport transport = new FakeTransport();
    private VakaClient client;

    @AfterEach
    void tearDown() {
        if (client != null) client.close();
    }

    private VakaClient start() {
        client = new VakaClient(VakaOptions.builder().key("vk_test").endpoint("http://127.0.0.1:1").release("1.2.3")
            .environment("test").flushInterval(Duration.ofHours(1)).metricsFlushInterval(Duration.ofHours(1))
            .openTelemetry(false).sessions(false).shutdownHook(false).transport(transport).build());
        return client;
    }

    private List<Map<String, Object>> by(String name, String region) {
        List<Map<String, Object>> out = new ArrayList<>();
        for (Map<String, Object> i : transport.items("metric")) {
            if (!name.equals(i.get("name"))) continue;
            Map<String, Object> tags = (Map<String, Object>) i.get("tags");
            if (region != null && (tags == null || !region.equals(tags.get("region")))) continue;
            out.add(i);
        }
        return out;
    }

    private static double num(Object o) { return ((Number) o).doubleValue(); }

    @Test
    void aggregatedPerSeriesAndSentAsMetricItemsOnFlush() {
        Metrics m = start().metrics();
        m.count("checkout.completed", 1, Map.of("region", "eu"));
        m.count("checkout.completed", 2, Map.of("region", "eu"));
        m.count("checkout.completed", 1, Map.of("region", "us"));
        for (double v : new double[] {10, 20, 30}) m.distribution("db.query", v, null, "millisecond");
        m.gauge("queue.depth", 5);
        m.gauge("queue.depth", 3);
        m.set("active.accounts", "a");
        m.set("active.accounts", "a");
        m.set("active.accounts", "b");
        m.count("bad name!");
        int r = m.timing("job.run", () -> 7);
        assertEquals(7, r);
        assertTrue(client.flush(Duration.ofSeconds(5)));

        assertEquals(3.0, num(by("checkout.completed", "eu").get(0).get("value")));
        assertEquals(1.0, num(by("checkout.completed", "us").get(0).get("value")));
        assertEquals("counter", by("checkout.completed", "eu").get(0).get("kind"));
        Map<String, Object> d = by("db.query", null).get(0);
        assertEquals("distribution", d.get("kind"));
        assertEquals("millisecond", d.get("unit"));
        assertEquals(3.0, num(d.get("count")));
        assertEquals(60.0, num(d.get("sum")));
        assertEquals(10.0, num(d.get("min")));
        assertEquals(30.0, num(d.get("max")));
        assertEquals(List.of(10L, 20L, 30L), d.get("values"));
        assertFalse(d.containsKey("tags"));
        assertFalse(d.containsKey("trace_id"));
        Map<String, Object> g = by("queue.depth", null).get(0);
        assertEquals("gauge", g.get("kind"));
        assertEquals(3.0, num(g.get("value")));
        assertEquals(2.0, num(g.get("count")));
        assertEquals(8.0, num(g.get("sum")));
        assertEquals(3.0, num(g.get("min")));
        assertEquals(5.0, num(g.get("max")));
        List<Object> members = new ArrayList<>((List<Object>) by("active.accounts", null).get(0).get("values"));
        members.sort((a, b) -> a.toString().compareTo(b.toString()));
        assertEquals(List.of("a", "b"), members);
        Map<String, Object> job = by("job.run", null).get(0);
        assertEquals("millisecond", job.get("unit"));
        assertEquals("distribution", job.get("kind"));
        assertEquals(0, by("bad name!", null).size());
        assertEquals("1.2.3", d.get("release"));
        assertEquals("test", d.get("environment"));
        assertTrue(Objects.toString(d.get("timestamp")).endsWith("Z"));

        // Drained: a second flush sends nothing new.
        int before = transport.items("metric").size();
        assertTrue(client.flush(Duration.ofSeconds(5)));
        assertEquals(before, transport.items("metric").size());
    }

    @Test
    void closeSendsBufferedMetrics() {
        start().metrics().count("on.close");
        client.close();
        assertEquals(1.0, num(by("on.close", null).get(0).get("value")));
    }

    @Test
    void noOpWithoutInit() {
        org.junit.jupiter.api.Assumptions.assumeTrue(Vaka.client() == null);
        Vaka.metrics().count("x");
        assertEquals(5, Vaka.metrics().timing("t", () -> 5));
    }
}
