const assert = require('node:assert/strict');
const { test } = require('node:test');
const { runInNewContext } = require('node:vm');
const { bundleFrontend } = require('../helpers/bundle-frontend.cts');

const bundle = bundleFrontend(
  "export { callCompanion, readWithCompanion } from './companion/companion.js';",
  ['../i18n.js', './live-pixels.js', './window-follow.js', './window-translation.js', './scan-import.js'],
);
const settle = async () => { for (let i = 0; i < 5; i++) await new Promise(resolve => setImmediate(resolve)); };

async function harness({ settingsError, start = ui => ui.callCompanion() } = {}) {
  const calls = [], translations = [], steps = [], waits = [];
  const reports = [];
  const entry = runInNewContext(bundle + ';frontend', {
    Error, AbortController,
    setTimeout: (go, ms) => { waits.push(ms); go(); },
    require: name => ({
      '../i18n.js': { t: key => key, localize: text => text, getUiLanguage: () => 'vi' },
      './scan-import.js': { reviewScan: async (pages, review) => { calls.push(['review', ...pages, ...review]); } },
      './live-pixels.js': { changesOf: async (frame, picture) => `${picture} on ${frame.session}-${frame.job}` },
      './window-follow.js': {
        pictureName: (session, job) => `${session}-${job}`,
        scanPage: async (session, i) => `${session}/${i}`,
        releaseScan: async session => { calls.push(['release', session]); },
        showCompanion: async lang => { calls.push(['show', lang]); },
        openToRead: async (...page) => {
          calls.push(['open', ...page]);
          if (page[0].includes('refused')) throw new Error('/read 409');
        },
        nextStep: session => {
          const step = { session, ...Promise.withResolvers() };
          steps.push(step);
          return step.promise;
        },
        framePicture: async (session, job) => {
          if (job === 99) throw new Error('410');
          return { session, job };
        },
        reportStep: (...report) => {
          const sent = Promise.withResolvers();
          reports.push([report, sent.resolve]);
          return sent.promise;
        },
        finishFrame: async (session, job, frame, stats) => { calls.push(['finish', session, job, frame, ...(stats ? [stats] : [])]); },
        failFrame: async (...args) => { calls.push(['fail', ...args]); },
      },
      './window-translation.js': {
        resetLiveSession() {},
        windowTranslator() {
          if (settingsError) throw new Error(settingsError);
          return { translationModel: 'local', sourceLang: 'ja', readingOrder: 'rtl' };
        },
        translateWindowFrame(frame, settings, signal, report, live) {
          const pending = Promise.withResolvers();
          translations.push({ frame, settings, signal, report, live, ...pending });
          return pending.promise;
        },
      },
    })[name],
  });
  await start(entry);
  return {
    callCompanion: entry.callCompanion, calls, translations, steps, waits, reports,
    async step(next) {
      steps.at(-1).resolve({ session: 1, moved: false, cancel: null, start: null, ...next });
      await settle();
    },
  };
}

test('the companion is called in the language of Studio, and one worker serves it however often', async () => {
  const ui = await harness();
  await ui.callCompanion();
  assert.deepEqual(ui.calls, [['show', 'vi'], ['show', 'vi']]);
  assert.deepEqual(ui.steps.map(({ session }) => session), [0]);
  await ui.step({});
  assert.deepEqual(ui.steps.map(({ session }) => session), [0, 1]);
});

test('scrolling aborts the old translation and the next still frame is translated', async () => {
  const ui = await harness();
  await ui.step({ start: 1 });
  assert.deepEqual({ ...ui.translations[0].frame }, { session: 1, job: 1 });
  await ui.step({ moved: true, cancel: 1 });
  assert.equal(ui.translations[0].signal.aborted, true);
  ui.translations[0].resolve('late');
  await ui.step({ start: 2 });
  ui.translations[1].resolve('picture');
  await settle();
  assert.deepEqual(ui.calls.slice(1), [['finish', 1, 1, undefined], ['finish', 1, 2, 'picture on 1-2']]);
  assert.deepEqual(ui.translations.map(({ live }) => live.picture), ['1-1', '1-2']);
});

test('pausing or another window aborts the work of the session before', async () => {
  const ui = await harness();
  await ui.step({ start: 1 });
  await ui.step({ session: 2 });
  assert.equal(ui.translations[0].signal.aborted, true);
  ui.translations[0].reject(new Error('aborted'));
  await ui.step({ session: 3, start: 1 });
  assert.equal(ui.translations[1].signal.aborted, false);
  assert.deepEqual(ui.calls.slice(1), [['finish', 1, 1, undefined]]);
});

test('a page without text or a failed one is told and following goes on', async () => {
  const ui = await harness();
  await ui.step({ start: 1 });
  ui.translations[0].resolve(null);
  await ui.step({ start: 2 });
  ui.translations[1].reject(new Error('no network'));
  await ui.step({ start: 99 }); // its picture is gone already
  await ui.step({ start: 3 });
  assert.equal(ui.translations.length, 3);
  assert.deepEqual(ui.calls.slice(1), [['finish', 1, 1, undefined], ['fail', 1, 2, 'no network'], ['finish', 1, 99, undefined]]);

  const script = await harness({ settingsError: 'Choose a translator' });
  await script.step({ start: 1 });
  assert.deepEqual(script.calls.slice(1), [['fail', 1, 1, 'Choose a translator']]);
});

test('progress is sent one at a time, and only its latest', async () => {
  const ui = await harness();
  await ui.step({ start: 1 });
  const { report } = ui.translations[0];
  report('reading', 'a');
  report('reading', 'b');
  report('translating', 'c');
  assert.deepEqual(ui.reports.map(([args]) => args), [[1, 1, 'reading', 'a']]);
  ui.reports[0][1]();
  await settle();
  assert.deepEqual(ui.reports[1][0], [1, 1, 'translating', 'c']);
  ui.reports[1][1]();
  await settle();
  report('translating', 'd');
  assert.equal(ui.reports.length, 3);
});

test('an app that does not answer is asked again after a second', async () => {
  const ui = await harness();
  ui.steps[0].reject(new Error('503'));
  await settle();
  assert.deepEqual(ui.waits, [1000]);
  assert.equal(ui.steps.length, 2);
});

test('a chapter is handed to Studio in order without OCR, translation settings or live jobs', async () => {
  const ui = await harness({ settingsError: 'must not read translator' });
  await ui.step({ session: 7, mode: 'auto', start: 1 });
  await ui.step({ session: 7, mode: 'auto', chapter: { session: 7, review: [false, true] } });
  assert.deepEqual(ui.calls.slice(1), [['review', '7/0', '7/1', false, true], ['release', 7]]);
  assert.equal(ui.translations.length, 0);
});

test('quality selection and actual token counts reach the companion', async () => {
  const ui = await harness();
  await ui.step({ start: 2, mode: 'quality' });
  const { live, resolve } = ui.translations[0];
  assert.equal(live.mode, 'quality');
  live.onStats({ readMs: 10, translateMs: 20, renderMs: 30, reused: 4, input: 71, output: 18 });
  resolve('result');
  await settle();
  assert.match(ui.calls.at(-1)[4], /71 \/ 18/);
});

test('a comic opened from the bookshelf is translated from its own language', async () => {
  const page = ['https://comic.naver.com/1', 'ko'];
  const ui = await harness({ start: entry => entry.readWithCompanion(...page) });
  assert.deepEqual(ui.calls, [['open', ...page, 'vi']]);
  await ui.step({ start: 1, mode: 'fast', language: 'ko' });
  await ui.step({ start: 2, mode: 'fast', language: 'zh' });
  await ui.step({ start: 3, mode: 'fast', language: null });
  assert.deepEqual(ui.translations.map(({ settings }) => `${settings.sourceLang} ${settings.readingOrder}`), ['ko ltr', 'zh rtl', 'ja rtl']);
});

test('a page that could not be opened is told to the caller', async () => {
  await assert.rejects(harness({ start: entry => entry.readWithCompanion('https://refused.jp', 'ja') }), /409/);
});
