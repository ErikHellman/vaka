/**
 * Custom metrics: counters, gauges, distributions and sets, aggregated in memory and sent as
 * `metric` items every `metricsFlushIntervalMs` (default 10 s) and on flush().
 *
 * One buffer entry per (kind, name, unit, tags): counters add up, gauges keep count/sum/min/max/
 * last, distributions keep count/sum/min/max plus up to 1000 samples (reservoir) for percentiles,
 * sets keep up to 1000 unique members. See docs/metrics.md for the wire format.
 */

export type MetricTags = Record<string, string | number | boolean>;
export interface MetricOptions {
  /** Up to 20 tags. Keep values low-cardinality: no user ids or raw URLs. */
  tags?: MetricTags;
  /** e.g. millisecond, second, byte, percent. */
  unit?: string;
}

type Kind = 'counter' | 'gauge' | 'distribution' | 'set';
interface Entry {
  kind: Kind;
  name: string;
  unit?: string;
  tags?: Record<string, string>;
  count: number;
  sum: number;
  min: number;
  max: number;
  last: number;
  values: (number | string)[];
  offered: number;
  members?: Set<string>;
  traceId?: string;
}

export const MAX_SAMPLES = 1000;
export const MAX_KEYS = 2000;
const NAME = /^[A-Za-z0-9_.\-/:]{1,200}$/;

export class MetricsAggregator {
  private entries = new Map<string, Entry>();
  private warned = false;
  constructor(private log: (...a: unknown[]) => void) {}

  add(kind: Kind, name: string, value: number | string, o: MetricOptions = {}, traceId?: string): void {
    if (!NAME.test(name)) {
      this.warn(`metric name ${JSON.stringify(name)} is invalid (1-200 of letters, digits, _ . - / :); dropped`);
      return;
    }
    const n = typeof value === 'number' ? value : Number(value);
    if (kind !== 'set' && !Number.isFinite(n)) return;
    const tags = normTags(o.tags);
    const key = `${kind}\u0000${name}\u0000${o.unit ?? ''}\u0000${tags ? JSON.stringify(tags) : ''}`;
    let e = this.entries.get(key);
    if (!e) {
      if (this.entries.size >= MAX_KEYS) {
        this.warn(`more than ${MAX_KEYS} metric series buffered; dropping new ones until the next flush`);
        return;
      }
      e = { kind, name, unit: o.unit, tags, count: 0, sum: 0, min: Infinity, max: -Infinity, last: 0, values: [], offered: 0 };
      if (kind === 'set') e.members = new Set();
      this.entries.set(key, e);
    }
    if (traceId) e.traceId = traceId;
    if (kind === 'set') {
      e.count++;
      if (e.members!.size < MAX_SAMPLES) e.members!.add(String(value));
      return;
    }
    e.count++;
    e.sum += n;
    e.min = Math.min(e.min, n);
    e.max = Math.max(e.max, n);
    e.last = n;
    if (kind === 'distribution') {
      e.offered++;
      if (e.values.length < MAX_SAMPLES) e.values.push(n);
      else {
        const j = Math.floor(Math.random() * e.offered);
        if (j < MAX_SAMPLES) e.values[j] = n;
      }
    }
  }

  get size(): number {
    return this.entries.size;
  }

  /** Take everything buffered as ingest items. */
  drain(common: { release?: string; environment?: string }): Record<string, unknown>[] {
    const ts = new Date().toISOString();
    const out: Record<string, unknown>[] = [];
    for (const e of this.entries.values()) {
      const item: Record<string, unknown> = { type: 'metric', name: e.name, kind: e.kind, timestamp: ts, ...common };
      if (e.unit) item.unit = e.unit;
      if (e.tags) item.tags = e.tags;
      if (e.traceId) item.trace_id = e.traceId;
      switch (e.kind) {
        case 'counter':
          item.value = e.sum;
          break;
        case 'gauge':
          Object.assign(item, { value: e.last, count: e.count, sum: e.sum, min: e.min, max: e.max });
          break;
        case 'distribution':
          Object.assign(item, { values: e.values, count: e.count, sum: e.sum, min: e.min, max: e.max });
          break;
        case 'set':
          item.values = [...e.members!];
          break;
      }
      out.push(item);
    }
    this.entries.clear();
    return out;
  }

  private warn(msg: string) {
    if (this.warned) return;
    this.warned = true;
    this.log(msg);
  }
}

function normTags(t?: MetricTags): Record<string, string> | undefined {
  if (!t) return undefined;
  const keys = Object.keys(t).filter((k) => t[k] !== undefined && t[k] !== null).sort().slice(0, 20);
  if (!keys.length) return undefined;
  const out: Record<string, string> = {};
  for (const k of keys) out[k] = String(t[k]).slice(0, 200);
  return out;
}
