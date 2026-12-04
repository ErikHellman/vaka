package vaka

import (
	"bytes"
	"context"
	"fmt"
	"io"
	"math/rand/v2"
	"net/http"
	"net/url"
	"runtime/pprof"
	"sync"
	"sync/atomic"
	"time"

	"go.opentelemetry.io/otel/trace"
)

// ProfilerOptions configures StartProfiler.
type ProfilerOptions struct {
	// SampleRate is the chance (0 to 1) that this process profiles at all. Default 1.
	// Profiling costs a few percent of CPU; for large fleets 0.1 is plenty.
	SampleRate float64
	// ChunkDuration is how long each CPU profile records before it is uploaded. Default 30 s.
	ChunkDuration time.Duration
}

var (
	profilerMu sync.Mutex
	profiling  atomic.Bool
)

// StartProfiler records CPU profiles with runtime/pprof in chunks and uploads them to
// Vaka (/ingest/v1/profiles/pprof), where profile_hotspots shows the functions and lines
// that use the CPU. Requests through Middleware carry their trace as profiler labels, so
// Vaka ties samples to the transaction; label your own work with
// pprof.Do(ctx, pprof.Labels("transaction", "nightly-report"), ...).
//
// It returns a function that stops profiling and uploads the last chunk. Only one CPU
// profile can run per process: if another one is running, StartProfiler returns an error.
func (c *Client) StartProfiler(opts ProfilerOptions) (stop func(), err error) {
	noop := func() {}
	if !c.enabled() {
		return noop, nil
	}
	rate := opts.SampleRate
	if rate == 0 {
		rate = 1
	}
	if rand.Float64() >= rate {
		c.logf("profiler not sampled for this process (rate %v)", rate)
		return noop, nil
	}
	chunk := opts.ChunkDuration
	if chunk <= 0 {
		chunk = 30 * time.Second
	}
	if !profilerMu.TryLock() {
		return noop, fmt.Errorf("vaka: the profiler is already running")
	}
	var buf bytes.Buffer
	if err := pprof.StartCPUProfile(&buf); err != nil {
		profilerMu.Unlock()
		return noop, fmt.Errorf("vaka: start CPU profile: %w", err)
	}
	profiling.Store(true)
	done := make(chan struct{})
	finished := make(chan struct{})
	go func() {
		defer close(finished)
		defer profilerMu.Unlock()
		defer profiling.Store(false)
		t := time.NewTicker(chunk)
		defer t.Stop()
		for {
			var stopping bool
			select {
			case <-t.C:
			case <-done:
				stopping = true
			}
			pprof.StopCPUProfile()
			data := append([]byte(nil), buf.Bytes()...)
			buf.Reset()
			if !stopping {
				if err := pprof.StartCPUProfile(&buf); err != nil {
					c.logf("restart CPU profile: %v", err)
					stopping = true
				}
			}
			c.uploadProfile(data)
			if stopping {
				return
			}
		}
	}()
	var once sync.Once
	return func() {
		once.Do(func() {
			close(done)
			<-finished
		})
	}, nil
}

// StartProfiler starts the profiler of the current client. See Client.StartProfiler.
func StartProfiler(opts ProfilerOptions) (stop func(), err error) {
	return CurrentClient().StartProfiler(opts)
}

func (c *Client) uploadProfile(data []byte) {
	if len(data) == 0 || !c.enabled() {
		return
	}
	q := url.Values{}
	q.Set("platform", "go")
	for k, v := range map[string]string{"release": c.cfg.Release, "environment": c.cfg.Environment, "service": c.cfg.ServiceName} {
		if v != "" {
			q.Set(k, v)
		}
	}
	req, err := http.NewRequest(http.MethodPost, c.cfg.Endpoint+"/ingest/v1/profiles/pprof?"+q.Encode(), bytes.NewReader(data))
	if err != nil {
		return
	}
	req.Header.Set("Content-Type", "application/octet-stream")
	req.Header.Set("X-Vaka-Key", c.cfg.Key)
	req.Header.Set("X-Vaka-Sdk", sdkName+"/"+Version)
	resp, err := c.cfg.HTTPClient.Do(req)
	if err != nil {
		c.logf("profile upload failed: %v", err)
		return
	}
	defer resp.Body.Close()
	b, _ := io.ReadAll(io.LimitReader(resp.Body, 4<<10))
	if resp.StatusCode >= 300 {
		c.logf("profile upload returned %d: %s", resp.StatusCode, bytes.TrimSpace(b))
	} else {
		c.logf("uploaded CPU profile (%d bytes)", len(data))
	}
}

// withProfileLabels runs fn with the span's trace and span id as pprof labels, so CPU
// samples taken while it runs (also in goroutines it starts) belong to the trace.
func withProfileLabels(ctx context.Context, fn func(ctx context.Context)) {
	sc := trace.SpanContextFromContext(ctx)
	if !profiling.Load() || !sc.IsValid() {
		fn(ctx)
		return
	}
	pprof.Do(ctx, pprof.Labels("trace_id", sc.TraceID().String(), "span_id", sc.SpanID().String()), fn)
}
