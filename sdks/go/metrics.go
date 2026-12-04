package vaka

import (
	"context"
	"math"
	"math/rand/v2"
	"regexp"
	"sort"
	"strings"
	"sync"
	"time"

	"go.opentelemetry.io/otel/trace"
)

// Custom metrics: counters, gauges, distributions and sets, aggregated in memory and sent as
// `metric` items every Config.MetricsFlushInterval (default 10 s) and on Flush and Shutdown.
//
// One series per (kind, name, unit, tags): counters add up, gauges keep count/sum/min/max/last,
// distributions keep count/sum/min/max plus up to 1000 samples (reservoir sampled) for
// percentiles, sets keep up to 1000 unique members. See docs/metrics.md for the wire format.

const (
	maxMetricSamples = 1000
	maxMetricSeries  = 2000
	maxMetricTags    = 20
	maxTagValueLen   = 200
)

var metricName = regexp.MustCompile(`^[A-Za-z0-9_.\-/:]{1,200}$`)

type metricKind string

const (
	kindCounter      metricKind = "counter"
	kindGauge        metricKind = "gauge"
	kindDistribution metricKind = "distribution"
	kindSet          metricKind = "set"
)

type metricEntry struct {
	kind     metricKind
	name     string
	unit     string
	tags     map[string]string
	count    int64
	sum      float64
	min, max float64
	last     float64
	values   []float64
	offered  int64
	members  map[string]struct{}
	order    []string
	traceID  string
}

type aggregator struct {
	mu      sync.Mutex
	entries map[string]*metricEntry
	warned  bool
	logf    func(format string, args ...any)
}

func newAggregator(logf func(string, ...any)) *aggregator {
	return &aggregator{entries: map[string]*metricEntry{}, logf: logf}
}

func (a *aggregator) warn(format string, args ...any) {
	if a.warned {
		return
	}
	a.warned = true
	a.logf(format, args...)
}

func (a *aggregator) add(kind metricKind, name string, value float64, member string, tags map[string]string, unit, traceID string) {
	a.mu.Lock()
	defer a.mu.Unlock()
	if !metricName.MatchString(name) {
		a.warn("metric name %q is invalid (1-200 of letters, digits, _ . - / :); dropped", name)
		return
	}
	if kind != kindSet && (math.IsNaN(value) || math.IsInf(value, 0)) {
		return
	}
	tags = normTags(tags)
	var key strings.Builder
	key.WriteString(string(kind) + "\x00" + name + "\x00" + unit + "\x00")
	for _, k := range sortedKeys(tags) {
		key.WriteString(k + "\x01" + tags[k] + "\x02")
	}
	e := a.entries[key.String()]
	if e == nil {
		if len(a.entries) >= maxMetricSeries {
			a.warn("more than %d metric series buffered; dropping new ones until the next flush", maxMetricSeries)
			return
		}
		e = &metricEntry{kind: kind, name: name, unit: unit, tags: tags, min: math.Inf(1), max: math.Inf(-1)}
		if kind == kindSet {
			e.members = map[string]struct{}{}
		}
		a.entries[key.String()] = e
	}
	if traceID != "" {
		e.traceID = traceID
	}
	e.count++
	if kind == kindSet {
		if _, ok := e.members[member]; !ok && len(e.members) < maxMetricSamples {
			e.members[member] = struct{}{}
			e.order = append(e.order, member)
		}
		return
	}
	e.sum += value
	e.min = math.Min(e.min, value)
	e.max = math.Max(e.max, value)
	e.last = value
	if kind == kindDistribution {
		e.offered++
		if len(e.values) < maxMetricSamples {
			e.values = append(e.values, value)
		} else if j := rand.Int64N(e.offered); j < maxMetricSamples {
			e.values[j] = value
		}
	}
}

func (a *aggregator) size() int {
	a.mu.Lock()
	defer a.mu.Unlock()
	return len(a.entries)
}

// drain takes everything buffered as ingest items.
func (a *aggregator) drain(release, environment string) []map[string]any {
	a.mu.Lock()
	entries := a.entries
	a.entries = map[string]*metricEntry{}
	a.mu.Unlock()
	ts := time.Now().UTC().Format("2006-01-02T15:04:05.000Z07:00")
	out := make([]map[string]any, 0, len(entries))
	for _, e := range entries {
		item := map[string]any{"type": "metric", "name": e.name, "kind": string(e.kind), "timestamp": ts}
		if release != "" {
			item["release"] = release
		}
		if environment != "" {
			item["environment"] = environment
		}
		if e.unit != "" {
			item["unit"] = e.unit
		}
		if len(e.tags) > 0 {
			item["tags"] = e.tags
		}
		if e.traceID != "" {
			item["trace_id"] = e.traceID
		}
		switch e.kind {
		case kindCounter:
			item["value"] = e.sum
		case kindGauge:
			item["value"], item["count"], item["sum"], item["min"], item["max"] = e.last, e.count, e.sum, e.min, e.max
		case kindDistribution:
			item["values"], item["count"], item["sum"], item["min"], item["max"] = e.values, e.count, e.sum, e.min, e.max
		case kindSet:
			item["values"] = e.order
		}
		out = append(out, item)
	}
	return out
}

func sortedKeys(m map[string]string) []string {
	keys := make([]string, 0, len(m))
	for k := range m {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	return keys
}

// normTags keeps the first 20 keys in sorted order and truncates values to 200 bytes.
func normTags(tags map[string]string) map[string]string {
	if len(tags) == 0 {
		return nil
	}
	keys := sortedKeys(tags)
	if len(keys) > maxMetricTags {
		keys = keys[:maxMetricTags]
	}
	out := make(map[string]string, len(keys))
	for _, k := range keys {
		v := tags[k]
		if len(v) > maxTagValueLen {
			v = strings.ToValidUTF8(v[:maxTagValueLen], "")
		}
		out[k] = v
	}
	return out
}

// metricsLoop drains the aggregator every MetricsFlushInterval until stop is closed.
func (c *Client) metricsLoop(stop <-chan struct{}) {
	t := time.NewTicker(c.cfg.MetricsFlushInterval)
	defer t.Stop()
	for {
		select {
		case <-t.C:
			c.flushMetrics()
		case <-stop:
			return
		}
	}
}

// flushMetrics enqueues the aggregated metrics (BeforeSend applies).
func (c *Client) flushMetrics() {
	if !c.enabled() || c.metrics == nil || c.metrics.size() == 0 {
		return
	}
	for _, item := range c.metrics.drain(c.cfg.Release, c.cfg.Environment) {
		c.enqueue(item)
	}
}

func (c *Client) record(ctx context.Context, kind metricKind, name string, value float64, member string, opts []EventOption) {
	if !c.enabled() || c.metrics == nil {
		return
	}
	o := map[string]any{}
	for _, opt := range opts {
		opt(o)
	}
	tags, _ := o["tags"].(map[string]string)
	unit, _ := o["unit"].(string)
	var traceID string
	if ctx != nil {
		if sc := trace.SpanContextFromContext(ctx); sc.HasTraceID() {
			traceID = sc.TraceID().String()
		}
	}
	c.metrics.add(kind, name, value, member, tags, unit, traceID)
}

// WithUnit sets the unit of a metric, e.g. "millisecond", "second", "byte" or "percent".
func WithUnit(unit string) EventOption {
	return func(item map[string]any) { item["unit"] = unit }
}

// Count adds value to the counter name. Options: WithTags (up to 20, low-cardinality values:
// no user ids or raw URLs) and WithUnit. The trace id of ctx's span, if any, is attached.
func (c *Client) Count(ctx context.Context, name string, value float64, opts ...EventOption) {
	c.record(ctx, kindCounter, name, value, "", opts)
}

// Gauge records the current value of something (queue depth, memory, connections).
func (c *Client) Gauge(ctx context.Context, name string, value float64, opts ...EventOption) {
	c.record(ctx, kindGauge, name, value, "", opts)
}

// Distribution records one sample of a distribution (latency, size); percentiles are
// computed server-side.
func (c *Client) Distribution(ctx context.Context, name string, value float64, opts ...EventOption) {
	c.record(ctx, kindDistribution, name, value, "", opts)
}

// Set adds member to the set metric name, which counts unique members (account ids,
// tenants). Members are hashed by Vaka, never stored.
func (c *Client) Set(ctx context.Context, name, member string, opts ...EventOption) {
	c.record(ctx, kindSet, name, 0, member, opts)
}

// Timing runs fn and records its duration in milliseconds as a distribution with unit
// "millisecond", also when fn panics.
func (c *Client) Timing(ctx context.Context, name string, fn func(), opts ...EventOption) {
	start := time.Now()
	defer func() {
		ms := float64(time.Since(start).Nanoseconds()) / 1e6
		c.record(ctx, kindDistribution, name, ms, "", append(opts[:len(opts):len(opts)], WithUnit("millisecond")))
	}()
	fn()
}

// Count adds value to a counter on the current client. See Client.Count.
//
//	vaka.Count(ctx, "checkout.completed", 1, vaka.WithTags(map[string]string{"region": "eu"}))
func Count(ctx context.Context, name string, value float64, opts ...EventOption) {
	CurrentClient().Count(ctx, name, value, opts...)
}

// Gauge records a gauge value on the current client. See Client.Gauge.
func Gauge(ctx context.Context, name string, value float64, opts ...EventOption) {
	CurrentClient().Gauge(ctx, name, value, opts...)
}

// Distribution records a distribution sample on the current client. See Client.Distribution.
func Distribution(ctx context.Context, name string, value float64, opts ...EventOption) {
	CurrentClient().Distribution(ctx, name, value, opts...)
}

// Set adds a member to a set metric on the current client. See Client.Set.
func Set(ctx context.Context, name, member string, opts ...EventOption) {
	CurrentClient().Set(ctx, name, member, opts...)
}

// Timing runs fn and records its duration on the current client. See Client.Timing.
func Timing(ctx context.Context, name string, fn func(), opts ...EventOption) {
	CurrentClient().Timing(ctx, name, fn, opts...)
}
