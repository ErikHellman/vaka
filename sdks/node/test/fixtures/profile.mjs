import * as Vaka from '../../dist/index.mjs';
import { trace } from '@opentelemetry/api';
Vaka.init({ serviceName: 'reports', profilesSampleRate: 1, profileChunkMs: 150 });
await new Promise((r) => setTimeout(r, 50));

function busyReport(ms) {
  const end = Date.now() + ms;
  let x = 0;
  while (Date.now() < end) x += Math.sqrt(x + 1);
  return x;
}

const tracer = trace.getTracer('test');
await tracer.startActiveSpan('nightly-report', async (span) => {
  busyReport(250);
  span.end();
});
busyReport(100);
await Vaka.close();
