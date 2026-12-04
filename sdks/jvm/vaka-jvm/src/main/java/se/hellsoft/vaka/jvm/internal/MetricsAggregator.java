package se.hellsoft.vaka.jvm.internal;

import java.time.Instant;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;
import java.util.concurrent.ThreadLocalRandom;
import java.util.regex.Pattern;

/**
 * Custom metrics buffered in memory: one entry per (kind, name, unit, tags). Counters add up,
 * gauges keep count/sum/min/max/last, distributions keep count/sum/min/max plus up to 1000
 * samples (reservoir sampled beyond that), sets keep up to 1000 unique members. {@link #drain}
 * turns everything into {@code metric} ingest items. Thread-safe.
 */
public final class MetricsAggregator {
    public static final int MAX_SAMPLES = 1000;
    public static final int MAX_KEYS = 2000;
    private static final int MAX_TAGS = 20;
    private static final int MAX_TAG_VALUE = 200;
    private static final Pattern NAME = Pattern.compile("^[A-Za-z0-9_.\\-/:]{1,200}$");

    public static final String COUNTER = "counter";
    public static final String GAUGE = "gauge";
    public static final String DISTRIBUTION = "distribution";
    public static final String SET = "set";

    private final Logger log;
    private final Map<String, Entry> entries = new LinkedHashMap<>();
    private boolean warned;

    public MetricsAggregator(Logger log) { this.log = log; }

    private static final class Entry {
        final String kind;
        final String name;
        final String unit;
        final Map<String, String> tags;
        long count;
        double sum;
        double min = Double.POSITIVE_INFINITY;
        double max = Double.NEGATIVE_INFINITY;
        double last;
        final List<Double> values = new ArrayList<>();
        long offered;
        Set<String> members;
        String traceId;

        Entry(String kind, String name, String unit, Map<String, String> tags) {
            this.kind = kind;
            this.name = name;
            this.unit = unit;
            this.tags = tags;
        }
    }

    /**
     * Records one data point. {@code value} is a {@link Number} (or numeric string) for counters,
     * gauges and distributions and anything (stringified) for sets.
     */
    public synchronized void add(String kind, String name, Object value, Map<String, ?> tags, String unit, String traceId) {
        if (name == null || !NAME.matcher(name).matches()) {
            warn("metric name \"" + name + "\" is invalid (1-200 of letters, digits, _ . - / :); dropped");
            return;
        }
        if (value == null) return;
        double n = Double.NaN;
        if (!SET.equals(kind)) {
            if (value instanceof Number) n = ((Number) value).doubleValue();
            else {
                try {
                    n = Double.parseDouble(value.toString().trim());
                } catch (NumberFormatException e) {
                    return;
                }
            }
            if (Double.isNaN(n) || Double.isInfinite(n)) return;
        }
        if (unit != null && unit.isEmpty()) unit = null;
        Map<String, String> t = normTags(tags);
        String key = kind + '\u0000' + name + '\u0000' + (unit == null ? "" : unit) + '\u0000' + (t == null ? "" : t.toString());
        Entry e = entries.get(key);
        if (e == null) {
            if (entries.size() >= MAX_KEYS) {
                warn("more than " + MAX_KEYS + " metric series buffered; dropping new ones until the next flush");
                return;
            }
            e = new Entry(kind, name, unit, t);
            if (SET.equals(kind)) e.members = new LinkedHashSet<>();
            entries.put(key, e);
        }
        if (traceId != null) e.traceId = traceId;
        e.count++;
        if (SET.equals(kind)) {
            if (e.members.size() < MAX_SAMPLES) e.members.add(memberString(value));
            return;
        }
        e.sum += n;
        e.min = Math.min(e.min, n);
        e.max = Math.max(e.max, n);
        e.last = n;
        if (DISTRIBUTION.equals(kind)) {
            e.offered++;
            if (e.values.size() < MAX_SAMPLES) {
                e.values.add(n);
            } else {
                long j = ThreadLocalRandom.current().nextLong(e.offered);
                if (j < MAX_SAMPLES) e.values.set((int) j, n);
            }
        }
    }

    public synchronized int size() { return entries.size(); }

    /** Takes everything buffered as ingest items with {@code release} (if set) and {@code environment}. */
    public List<Map<String, Object>> drain(String release, String environment) {
        List<Entry> taken;
        synchronized (this) {
            taken = new ArrayList<>(entries.values());
            entries.clear();
        }
        String ts = Instant.now().toString();
        List<Map<String, Object>> out = new ArrayList<>(taken.size());
        for (Entry e : taken) {
            Map<String, Object> item = new LinkedHashMap<>();
            item.put("type", "metric");
            item.put("name", e.name);
            item.put("kind", e.kind);
            item.put("timestamp", ts);
            if (release != null) item.put("release", release);
            if (environment != null) item.put("environment", environment);
            if (e.unit != null) item.put("unit", e.unit);
            if (e.tags != null) item.put("tags", e.tags);
            if (e.traceId != null) item.put("trace_id", e.traceId);
            switch (e.kind) {
                case COUNTER:
                    item.put("value", e.sum);
                    break;
                case GAUGE:
                    item.put("value", e.last);
                    putSummary(item, e);
                    break;
                case DISTRIBUTION:
                    item.put("values", e.values);
                    putSummary(item, e);
                    break;
                default:
                    item.put("values", new ArrayList<>(e.members));
                    break;
            }
            out.add(item);
        }
        return out;
    }

    private static void putSummary(Map<String, Object> item, Entry e) {
        item.put("count", e.count);
        item.put("sum", e.sum);
        item.put("min", e.min);
        item.put("max", e.max);
    }

    private static String memberString(Object value) {
        if (value instanceof Double || value instanceof Float) {
            double d = ((Number) value).doubleValue();
            if (d == Math.rint(d) && Math.abs(d) < 1e15) return Long.toString((long) d);
        }
        return value.toString();
    }

    private static Map<String, String> normTags(Map<String, ?> tags) {
        if (tags == null || tags.isEmpty()) return null;
        TreeMap<String, String> sorted = new TreeMap<>();
        for (Map.Entry<String, ?> t : tags.entrySet()) {
            if (t.getKey() == null || t.getValue() == null) continue;
            String v = String.valueOf(t.getValue());
            sorted.put(t.getKey(), v.length() > MAX_TAG_VALUE ? v.substring(0, MAX_TAG_VALUE) : v);
        }
        if (sorted.isEmpty()) return null;
        Map<String, String> out = new LinkedHashMap<>();
        for (Map.Entry<String, String> t : sorted.entrySet()) {
            if (out.size() >= MAX_TAGS) break;
            out.put(t.getKey(), t.getValue());
        }
        return out;
    }

    private void warn(String msg) {
        if (warned) return;
        warned = true;
        log.warn(msg);
    }
}
