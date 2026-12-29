const test = require('node:test');
const assert = require('node:assert/strict');
const { runInNewContext } = require('node:vm');
const { bundleFrontend } = require('../helpers/bundle-frontend.cts');

const bundle = bundleFrontend("export * from './update-check.ts';");

function load(fetch) {
  const toast = { hidden: true, textContent: '' };
  const api = runInNewContext(bundle + ';frontend', {
    fetch, setTimeout: () => 0, clearTimeout() {}, localStorage: { getItem: () => null, setItem() {} },
    document: { getElementById: id => id === 'lilyzono-toast' ? toast : null, documentElement: {}, addEventListener() {} },
  });
  return { api, toast };
}

test('a check says that the version is the latest, and leaves a newer one to the notice of the app', async () => {
  const asked = [];
  let newer = false;
  const { api, toast } = load(async (url, { method }) => {
    asked.push(`${method} ${url}`);
    return Response.json({ current: '0.16.0', latest: newer ? '0.17.0' : '0.16.0', newer });
  });
  await api.checkForUpdate();
  assert.deepEqual([toast.hidden, toast.textContent], [false, 'Bạn đang dùng bản mới nhất (v0.16.0).']);
  newer = true;
  await api.checkForUpdate();
  assert.equal(toast.hidden, true);
  assert.deepEqual(asked, Array(2).fill('POST https://lilyzono-update.localhost/check'));
});

test('one check runs at a time, and a failed one gives its reason and can be repeated', async () => {
  let answer, calls = 0;
  const { api, toast } = load(() => { calls++; return new Promise(resolve => { answer = resolve; }); });
  const first = api.checkForUpdate();
  assert.equal(api.checkingForUpdate(), true);
  assert.equal(toast.textContent, 'Đang kiểm tra bản mới…');
  await api.checkForUpdate();
  assert.equal(calls, 1);
  answer(new Response('timeout: global', { status: 502 }));
  await first;
  assert.equal(toast.textContent, 'Không kiểm tra được bản mới: timeout: global');
  assert.equal(api.checkingForUpdate(), false);
});
