import { test } from 'node:test';
import assert from 'node:assert/strict';
import { init, track, flush, _reset, _detectAutomation } from '../dist/vaka.mjs';
import { startReplay, replayId, _setRecorder } from '../dist/replay.mjs';

const CHROME = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36';

test('detects automated browsers', () => {
  assert.equal(_detectAutomation({ webdriver: true, userAgent: CHROME, languages: ['en'] }, {}), 'webdriver');
  assert.equal(_detectAutomation({ userAgent: CHROME.replace('Chrome/', 'HeadlessChrome/'), languages: ['en'] }, {}), 'headless');
  assert.equal(_detectAutomation({ userAgent: CHROME, languages: ['en'] }, { Cypress: {} }), 'headless');
  assert.equal(_detectAutomation({ userAgent: CHROME, languages: [] }, {}), 'headless');
  assert.equal(_detectAutomation({ webdriver: false, userAgent: CHROME, languages: ['en-US', 'en'] }, {}), '');
  assert.equal(_detectAutomation(undefined, undefined), '');
});

function withNavigator(nav, fn) {
  const desc = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
  Object.defineProperty(globalThis, 'navigator', { value: nav, configurable: true, writable: true });
  return Promise.resolve(fn()).finally(() => {
    if (desc) Object.defineProperty(globalThis, 'navigator', desc);
    else delete globalThis.navigator;
  });
}

test('batches say when the browser is automated', async () => {
  const bodies = [];
  globalThis.fetch = async (_url, req) => {
    bodies.push(JSON.parse(req.body));
    return { status: 202 };
  };
  await withNavigator({ webdriver: true, userAgent: CHROME, languages: ['en'] }, async () => {
    _reset();
    init({ key: 'vk_test', endpoint: 'https://vaka.example.com' });
    track('signup');
    await flush();
  });
  assert.deepEqual(bodies[0].client, { automation: 'webdriver' });

  bodies.length = 0;
  _reset();
  init({ key: 'vk_test', endpoint: 'https://vaka.example.com' });
  track('signup');
  await flush();
  assert.equal(bodies[0].client, undefined, 'normal browsers send no client field');
});

test('replay does not start in an automated browser', async () => {
  await withNavigator({ webdriver: true, userAgent: CHROME, languages: ['en'] }, () => {
    _reset();
    let recorded = false;
    _setRecorder(Object.assign(() => ((recorded = true), () => {}), { addCustomEvent() {}, mirror: { getId: () => 1 } }));
    init({ key: 'vk_test', endpoint: 'https://vaka.example.com' });
    startReplay({ sessionSampleRate: 1 });
    assert.equal(recorded, false);
    assert.equal(replayId(), undefined);
    _setRecorder(undefined);
  });
});
