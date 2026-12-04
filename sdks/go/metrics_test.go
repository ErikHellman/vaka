package vaka_test

import (
	"context"
	"reflect"
	"sort"
	"testing"
	"time"

	vaka "github.com/ErikHellman/vaka/sdks/go"
	"go.opentelemetry.io/otel/trace"
)

func TestMetricsAggregated(t *testing.T) {
	f := newFake(t)
	c := initClient(t, f, func(cfg *vaka.Config) {
		cfg.DisableSessions = true
		cfg.DisableTracing = true
		cfg.DisableLogs = true
		cfg.MetricsFlushInterval = time.Minute
	})
	ctx := context.Background()
	eu := vaka.WithTags(map[string]string{"region": "eu"})
	c.Count(ctx, "checkout.completed", 1, eu)
	vaka.Count(ctx, "checkout.completed", 2, eu) // package-level helper, same client
	c.Count(ctx, "checkout.completed", 1, vaka.WithTags(map[string]string{"region": "us"}))
	for _, v := range []float64{10, 20, 30} {
		c.Distribution(ctx, "db.query", v, vaka.WithUnit("millisecond"))
	}
	c.Gauge(ctx, "queue.depth", 5)
	c.Gauge(ctx, "queue.depth", 3)
	c.Set(ctx, "active.accounts", "a")
	c.Set(ctx, "active.accounts", "a")
	c.Set(ctx, "active.accounts", "b")
	c.Count(ctx, "bad name!", 1)
	ran := false
	c.Timing(ctx, "job.run", func() { ran = true })
	tid, _ := trace.TraceIDFromHex("0af7651916cd43dd8448eb211c80319c")
	sid, _ := trace.SpanIDFromHex("b7ad6b7169203331")
	traced := trace.ContextWithSpanContext(ctx, trace.NewSpanContext(trace.SpanContextConfig{TraceID: tid, SpanID: sid}))
	c.Count(traced, "traced", 1)

	if got := f.byType("metric"); len(got) != 0 {
		t.Fatalf("metrics sent before flush: %v", got)
	}
	flush(t, c)
	if !ran {
		t.Error("Timing did not run fn")
	}

	m := f.byType("metric")
	by := func(name, region string) map[string]any {
		t.Helper()
		for _, it := range m {
			tags, _ := it["tags"].(map[string]any)
			if it["name"] == name && (region == "" || tags["region"] == region) {
				return it
			}
		}
		return nil
	}
	if e := by("checkout.completed", "eu"); e == nil || e["value"] != 3.0 || e["kind"] != "counter" {
		t.Errorf("eu counter = %v", e)
	}
	if e := by("checkout.completed", "us"); e == nil || e["value"] != 1.0 {
		t.Errorf("us counter = %v", e)
	}
	d := by("db.query", "")
	if d == nil {
		t.Fatalf("no distribution in %v", m)
	}
	if got := []any{d["kind"], d["unit"], d["count"], d["sum"], d["min"], d["max"], d["values"]}; !reflect.DeepEqual(got,
		[]any{"distribution", "millisecond", 3.0, 60.0, 10.0, 30.0, []any{10.0, 20.0, 30.0}}) {
		t.Errorf("distribution = %v", got)
	}
	if _, ok := d["tags"]; ok {
		t.Errorf("empty tags sent: %v", d)
	}
	g := by("queue.depth", "")
	if got := []any{g["kind"], g["value"], g["count"], g["sum"], g["min"], g["max"]}; !reflect.DeepEqual(got,
		[]any{"gauge", 3.0, 2.0, 8.0, 3.0, 5.0}) {
		t.Errorf("gauge = %v", got)
	}
	var members []string
	for _, v := range by("active.accounts", "")["values"].([]any) {
		members = append(members, v.(string))
	}
	sort.Strings(members)
	if !reflect.DeepEqual(members, []string{"a", "b"}) {
		t.Errorf("set = %v", members)
	}
	if j := by("job.run", ""); j == nil || j["unit"] != "millisecond" || j["kind"] != "distribution" || j["count"] != 1.0 {
		t.Errorf("timing = %v", j)
	}
	if by("bad name!", "") != nil {
		t.Error("invalid name was sent")
	}
	if tr := by("traced", ""); tr == nil || tr["trace_id"] != "0af7651916cd43dd8448eb211c80319c" {
		t.Errorf("trace id = %v", tr)
	}
	if d["release"] != "1.2.3" || d["environment"] != "staging" {
		t.Errorf("release/environment = %v / %v", d["release"], d["environment"])
	}
	if ts, _ := d["timestamp"].(string); ts == "" {
		t.Errorf("timestamp = %v", d["timestamp"])
	} else if _, err := time.Parse(time.RFC3339, ts); err != nil {
		t.Errorf("timestamp %q: %v", ts, err)
	}

	// Drained: a second flush sends nothing new.
	n := len(m)
	flush(t, c)
	if got := len(f.byType("metric")); got != n {
		t.Errorf("second flush sent %d more metrics", got-n)
	}
}

func TestMetricsOnShutdownAndInterval(t *testing.T) {
	f := newFake(t)
	var seen []string
	c := initClient(t, f, func(cfg *vaka.Config) {
		cfg.DisableSessions = true
		cfg.DisableTracing = true
		cfg.DisableLogs = true
		cfg.FlushInterval = 50 * time.Millisecond
		cfg.MetricsFlushInterval = 50 * time.Millisecond
		cfg.BeforeSend = func(item map[string]any) map[string]any {
			if item["type"] == "metric" {
				seen = append(seen, item["name"].(string))
				if item["name"] == "drop.me" {
					return nil
				}
			}
			return item
		}
	})
	ctx := context.Background()
	c.Gauge(ctx, "mem.used", 42, vaka.WithUnit("byte"))
	deadline := time.Now().Add(3 * time.Second)
	for len(f.byType("metric")) == 0 && time.Now().Before(deadline) {
		time.Sleep(20 * time.Millisecond)
	}
	if m := f.byType("metric"); len(m) != 1 || m[0]["value"] != 42.0 || m[0]["unit"] != "byte" {
		t.Fatalf("interval flush = %v", m)
	}
	c.Count(ctx, "kept", 1)
	c.Count(ctx, "drop.me", 1)
	if err := c.Shutdown(ctx); err != nil {
		t.Fatal(err)
	}
	var names []string
	for _, it := range f.byType("metric") {
		names = append(names, it["name"].(string))
	}
	if !reflect.DeepEqual(names, []string{"mem.used", "kept"}) {
		t.Errorf("sent = %v (before_send saw %v)", names, seen)
	}
	// After shutdown everything is a no-op.
	c.Count(ctx, "late", 1)
}

func TestMetricsDisabled(t *testing.T) {
	var nilClient *vaka.Client
	nilClient.Count(context.Background(), "x", 1)
	ran := false
	nilClient.Timing(context.Background(), "x", func() { ran = true })
	if !ran {
		t.Error("Timing on a nil client must still run fn")
	}
	c, _ := vaka.Init(vaka.Config{})
	c.Distribution(context.Background(), "x", 1)
	vaka.Set(context.Background(), "x", "a")
}
