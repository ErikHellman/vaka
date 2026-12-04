import { Session } from 'node:inspector';
import { gzipSync } from 'node:zlib';
import { randomUUID } from 'node:crypto';
import { context, SpanKind, type Context } from '@opentelemetry/api';
import { suppressTracing } from '@opentelemetry/core';
import type { Span, ReadableSpan, SpanProcessor } from '@opentelemetry/sdk-trace';

/** V8 CPU profile, as returned by the inspector's `Profiler.stop`. */
interface CpuProfile {
  nodes: { id: number; callFrame: { functionName: string; url: string; lineNumber: number; columnNumber: number }; children?: number[] }[];
  startTime: number;
  endTime: number;
  samples?: number[];
  timeDeltas?: number[];
}

export interface ProfilerConfig {
  endpoint: string;
  key: string;
  sdk: { name: string; version: string };
  release?: string;
  environment?: string;
  serviceName?: string;
  /** Sampling interval in ms (default 10). */
  intervalMs: number;
  /** How long each profile records before it is sent (default 30000 ms). */
  chunkMs: number;
  log: (...a: unknown[]) => void;
}

interface Root {
  traceId: string;
  spanId: string;
  start: number; // µs, process.hrtime base (same clock as V8 profiles)
  end?: number;
}

const nowUs = () => Number(process.hrtime.bigint() / 1000n);
/** Root spans that ended long ago are forgotten; open ones are kept at most this long. */
const MAX_ROOT_AGE_US = 10 * 60 * 1e6;

let roots: Root[] = [];
let active = false;

/**
 * Remembers when root (server) spans run, so CPU samples can be tied to the trace that was the
 * only one running at that moment. Samples taken while requests overlap stay unattributed.
 */
export class VakaProfilerSpanProcessor implements SpanProcessor {
  onStart(span: Span, _ctx: Context): void {
    if (!active) return;
    const s = span as unknown as { parentSpanContext?: unknown; parentSpanId?: string; kind?: SpanKind };
    const isRoot = !s.parentSpanContext && !s.parentSpanId;
    if (!isRoot && s.kind !== SpanKind.SERVER) return;
    const sc = span.spanContext();
    roots.push({ traceId: sc.traceId, spanId: sc.spanId, start: nowUs() });
  }
  onEnd(span: ReadableSpan): void {
    if (!active) return;
    const sc = span.spanContext();
    const r = roots.find((x) => x.spanId === sc.spanId && x.end === undefined);
    if (r) r.end = nowUs();
  }
  forceFlush(): Promise<void> {
    return Promise.resolve();
  }
  shutdown(): Promise<void> {
    return Promise.resolve();
  }
}

function post(session: Session, method: string, params?: object): Promise<any> {
  return new Promise((resolve, reject) => session.post(method, params ?? {}, (err, res) => (err ? reject(err) : resolve(res))));
}

const SKIP = new Set(['(root)', '(program)', '(idle)']);

/** Convert a V8 CPU profile to Vaka's profile item (frames once, stacks leaf first). */
export function toProfileItem(p: CpuProfile, windows: Root[], meta: { release?: string; environment?: string; serviceName?: string; intervalMs: number }) {
  const byId = new Map(p.nodes.map((n) => [n.id, n]));
  const parent = new Map<number, number>();
  for (const n of p.nodes) for (const c of n.children || []) parent.set(c, n.id);
  const frames: Record<string, unknown>[] = [];
  const frameIdx = new Map<string, number>();
  const nodeFrame = new Map<number, number>();
  const frameOf = (id: number): number => {
    const cached = nodeFrame.get(id);
    if (cached !== undefined) return cached;
    const cf = byId.get(id)!.callFrame;
    const key = `${cf.functionName}|${cf.url}|${cf.lineNumber}|${cf.columnNumber}`;
    let idx = frameIdx.get(key);
    if (idx === undefined) {
      idx = frames.length;
      frameIdx.set(key, idx);
      const file = cf.url.startsWith('file://') ? decodeURIComponent(cf.url.slice(7)) : cf.url;
      const f: Record<string, unknown> = { function: cf.functionName || '<anonymous>' };
      if (file) f.filename = file;
      if (cf.lineNumber >= 0 && file) f.lineno = cf.lineNumber + 1;
      if (cf.columnNumber >= 0 && file) f.colno = cf.columnNumber + 1;
      f.in_app = !!file && !file.startsWith('node:') && !file.includes('/node_modules/') && !cf.functionName.startsWith('(');
      if (cf.functionName === '(garbage collector)') {
        f.function = '(garbage collector)';
        f.in_app = false;
      }
      frames.push(f);
    }
    nodeFrame.set(id, idx);
    return idx;
  };
  const stacks: number[][] = [];
  const stackOf = new Map<number, number>();
  const samples: Record<string, unknown>[] = [];
  const folded = new Map<string, Record<string, unknown>>();
  let t = p.startTime;
  const ids = p.samples || [];
  const deltas = p.timeDeltas || [];
  for (let i = 0; i < ids.length; i++) {
    t += deltas[i] || 0;
    const node = byId.get(ids[i]);
    if (!node || SKIP.has(node.callFrame.functionName)) continue;
    let sid = stackOf.get(node.id);
    if (sid === undefined) {
      const st: number[] = [];
      for (let n: number | undefined = node.id; n !== undefined && st.length < 128; n = parent.get(n)) {
        if (byId.get(n)!.callFrame.functionName === '(root)') break;
        st.push(frameOf(n));
      }
      sid = stacks.length;
      stacks.push(st);
      stackOf.set(node.id, sid);
    }
    const running = windows.filter((w) => w.start <= t && (w.end === undefined || w.end >= t));
    const trace = running.length === 1 ? running[0] : undefined;
    const key = `${sid}|${trace?.spanId || ''}`;
    const s = folded.get(key);
    if (s) {
      s.count = (s.count as number) + 1;
      continue;
    }
    const sample: Record<string, unknown> = { stack_id: sid, elapsed_ms: Math.max(0, (t - p.startTime) / 1000), count: 1 };
    if (trace) {
      sample.trace_id = trace.traceId;
      sample.span_id = trace.spanId;
    }
    folded.set(key, sample);
    samples.push(sample);
  }
  return {
    type: 'profile',
    profile_id: randomUUID(),
    timestamp: new Date(Date.now() - (nowUs() - p.startTime) / 1000).toISOString(),
    duration_ms: (p.endTime - p.startTime) / 1000,
    interval_ms: meta.intervalMs,
    platform: 'node',
    release: meta.release,
    environment: meta.environment,
    service: meta.serviceName,
    frames,
    stacks,
    samples,
    threads: { main: { name: 'main' } },
  };
}

/** Runs the V8 CPU profiler in chunks and sends each chunk to `/ingest/v1/profiles`. */
export class Profiler {
  private session = new Session();
  private timer: NodeJS.Timeout | undefined;
  private running = false;
  private chunk: Promise<void> = Promise.resolve();

  constructor(private c: ProfilerConfig) {}

  async start(): Promise<boolean> {
    try {
      this.session.connect();
      await post(this.session, 'Profiler.enable');
      await post(this.session, 'Profiler.setSamplingInterval', { interval: Math.max(1, Math.round(this.c.intervalMs * 1000)) });
      await post(this.session, 'Profiler.start');
    } catch (e) {
      this.c.log('profiler failed to start:', String(e));
      return false;
    }
    this.running = true;
    active = true;
    this.schedule();
    this.c.log('profiler started');
    return true;
  }

  private schedule() {
    this.timer = setTimeout(() => {
      this.chunk = this.rotate(true);
    }, this.c.chunkMs);
    this.timer.unref?.();
  }

  private async rotate(restart: boolean): Promise<void> {
    if (!this.running) return;
    let profile: CpuProfile | undefined;
    try {
      profile = (await post(this.session, 'Profiler.stop')).profile;
      if (restart) await post(this.session, 'Profiler.start');
    } catch (e) {
      this.c.log('profiler error:', String(e));
    }
    if (restart && this.running) this.schedule();
    if (!profile) return;
    const windows = roots;
    // Keep spans that are still open or ended after this chunk started for the next chunk.
    const cutoff = nowUs() - MAX_ROOT_AGE_US;
    roots = roots.filter((r) => (r.end === undefined && r.start > cutoff) || (r.end !== undefined && r.end >= profile!.endTime));
    const item = toProfileItem(profile, windows, this.c);
    if (!item.samples.length) return;
    await this.send(item);
  }

  private async send(item: object): Promise<void> {
    const body = gzipSync(JSON.stringify(item));
    try {
      const r = await context.with(suppressTracing(context.active()), () =>
        fetch(`${this.c.endpoint}/ingest/v1/profiles`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', 'Content-Encoding': 'gzip', 'X-Vaka-Key': this.c.key, 'X-Vaka-Sdk': `${this.c.sdk.name}/${this.c.sdk.version}` },
          body,
          signal: AbortSignal.timeout(15000),
        }),
      );
      if (r.status >= 300) this.c.log('profile dropped', r.status, await r.text().catch(() => ''));
      else this.c.log('sent profile', body.length, 'bytes');
    } catch (e) {
      this.c.log('profile send failed:', String((e as Error)?.message || e));
    }
  }

  /** Stop profiling and send the last chunk. */
  async stop(): Promise<void> {
    if (this.timer) clearTimeout(this.timer);
    await this.chunk;
    await this.rotate(false);
    this.running = false;
    active = false;
    roots = [];
    try {
      this.session.disconnect();
    } catch {
      /* already closed */
    }
  }
}
