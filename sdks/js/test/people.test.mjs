import { test } from 'node:test';
import assert from 'node:assert/strict';
import { init, track, flush, identify, setUserProperties, updateUser, group, _reset } from '../dist/vaka.mjs';

test('identify, profiles and groups are sent', async () => {
  const calls = [];
  globalThis.fetch = async (url, req) => {
    calls.push(JSON.parse(req.body));
    return { status: 202 };
  };
  _reset();
  init({ key: 'vk_test', endpoint: 'https://vaka.example.com', autoPageviews: false, captureErrors: false });
  setUserProperties({ plan: 'free' }); // ignored before identify
  identify('u1');
  identify('u1'); // unchanged: no second identify item
  setUserProperties({ plan: 'pro' });
  updateUser({ setOnce: { first_plan: 'free' }, increment: { logins: 1 }, unset: ['trial'] });
  group('company', 'acme', { tier: 'gold' });
  track('invite_sent');
  group('company', null);
  track('after_leave');
  await flush();
  const items = calls.flatMap((c) => c.items || []);
  assert.deepEqual(items.map((i) => i.type), ['identify', 'user', 'user', 'group', 'event', 'event']);
  assert.equal(items[0].user_id, 'u1');
  assert.deepEqual(items[1].set, { plan: 'pro' });
  assert.deepEqual([items[2].set_once, items[2].increment, items[2].unset], [{ first_plan: 'free' }, { logins: 1 }, ['trial']]);
  assert.deepEqual([items[3].group_type, items[3].group_id, items[3].set], ['company', 'acme', { tier: 'gold' }]);
  assert.deepEqual(items[4].groups, { company: 'acme' });
  assert.equal(items[5].groups, undefined);
});
