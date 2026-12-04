// Script-tag entry point for session replay; load it after vaka.js:
// <script defer src="https://vaka.example.com/sdk/vaka-replay.js"></script>
// Attributes: data-session-sample-rate="0.1", data-error-sample-rate="1",
// data-mask-all-text="false", data-block-media="false", data-auto="false" (call VakaReplay.startReplay() yourself).
import { startReplay, stopReplay, flushReplay, replayId } from './replay';

declare global {
  interface Window {
    VakaReplay: { startReplay: typeof startReplay; stopReplay: typeof stopReplay; flushReplay: typeof flushReplay; replayId: typeof replayId };
  }
}

window.VakaReplay = { startReplay, stopReplay, flushReplay, replayId };
const script = document.currentScript as HTMLScriptElement | null;
if (script && script.dataset.auto !== 'false') {
  const d = script.dataset;
  const num = (v: string | undefined) => (v !== undefined && v !== '' && !isNaN(Number(v)) ? Number(v) : undefined);
  const start = () =>
    startReplay({
      sessionSampleRate: num(d.sessionSampleRate),
      errorSampleRate: num(d.errorSampleRate),
      maskAllText: d.maskAllText !== 'false',
      blockMedia: d.blockMedia !== 'false',
    });
  // vaka.js initializes on DOMContentLoaded when loaded with defer; start after it.
  if (window.Vaka && (window.Vaka as { isActive?: () => boolean }).isActive?.()) start();
  else document.addEventListener('DOMContentLoaded', () => setTimeout(start, 0));
}
