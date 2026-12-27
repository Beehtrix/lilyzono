const assert = require('node:assert/strict');
const { test } = require('node:test');
const { runInNewContext } = require('node:vm');
const { bundleFrontend } = require('../helpers/bundle-frontend.cts');

const bundle = bundleFrontend(`export * from './library/library-client.js';`);
/** `answers`: what the app (desktop/src/library.rs) replies to each action. */
function client(answers) {
  const calls = [];
  const app = runInNewContext(`${bundle}\nfrontend;`, {
    File, URL, URLSearchParams, document: { addEventListener() {} }, window: { location: { href: 'http://localhost/' } },
    async fetch(address, { method, body }) {
      const url = new URL(address);
      assert.equal(url.origin, 'https://lilyzono-library.localhost');
      assert.equal(method, 'POST');
      const action = url.pathname.slice(1), query = Object.fromEntries(url.searchParams);
      calls.push([action, query]);
      return answers[action](query, body);
    },
  });
  return { app, calls };
}
const chapter = (name, path = name) => ({ name, path, pages: 1, translated: false });

test('series and chapters are in natural Vietnamese order', async () => {
  const { app } = client({ list: () => Response.json({ folder: 'D:\\Truyện', series: [
    { name: 'Zeta', chapters: [chapter('Chương 10'), chapter('Chương 2')] }, { name: 'Ánh trăng', chapters: [] }, { name: 'Bão 10', chapters: [] }, { name: 'Bão 9', chapters: [] },
  ] }) });
  const { series } = await app.readLibrary();
  assert.deepEqual(Array.from(series, item => item.name), ['Ánh trăng', 'Bão 9', 'Bão 10', 'Zeta']);
  assert.deepEqual(Array.from(series[3].chapters, item => item.name), ['Chương 2', 'Chương 10']);
});

test('a search takes words of the series and the chapter, with or without accents', () => {
  const { app } = client({});
  const series = { name: 'Đêm trăng', chapters: [chapter('Tập 1/Chương 1'), chapter('Tập 2/Chương 5')] };
  const found = search => Array.from(app.findChapters(series, search), item => item.name);
  assert.deepEqual(found(''), ['Tập 1/Chương 1', 'Tập 2/Chương 5']);
  assert.deepEqual(found('dem trang'), ['Tập 1/Chương 1', 'Tập 2/Chương 5']);
  assert.deepEqual(found('  ĐÊM  chuong 5 '), ['Tập 2/Chương 5']);
  assert.deepEqual(found('mặt trời'), []);
});

test('a chapter comes as its files in the order the app gives, and a refusal gives its reason', async () => {
  const { app, calls } = client({
    files: () => Response.json(['A/1/part 1/2.png', 'A/1/part 2/1.png']),
    file: ({ path }) => new Response(path, { headers: { 'Content-Type': 'image/png' } }),
    mark: () => new Response('The disk is full.', { status: 500 }),
  });
  const files = await app.chapterFiles('A/1');
  assert.deepEqual(Array.from(files, file => [file.name, file.type]), [['2.png', 'image/png'], ['1.png', 'image/png']]);
  assert.equal(await files[1].text(), 'A/1/part 2/1.png');
  await assert.rejects(app.markTranslated('A/1', true), { message: 'Không đọc được: The disk is full.' });
  await assert.rejects(app.markTranslated('A/1', false));
  assert.deepEqual(calls.slice(-2), [['mark', { path: 'A/1', translated: '1' }], ['mark', { path: 'A/1' }]]);
});

test('a new chapter goes over page by page and leaves nothing behind when it fails', async () => {
  const received = [];
  const answers = {
    add: () => Response.json({ add: 4 }),
    part: ({ page = '', type = '' }, body) => { received.push(`${page}${type}:${body.byteLength}`); return Response.json(null); },
    keep: () => Response.json({ path: 'A/1' }),
    drop: () => Response.json(null),
  };
  const { app, calls } = client(answers);
  assert.equal(await app.addChapter([new File(['abc'], 'b.png'), new File(['de'], 'a.JPG')], 'A', '1'), 'A/1');
  assert.equal(await app.addChapter([new File([new Uint8Array(9 * 1024 * 1024)], '1.cbz')], 'A', '2'), 'A/1');
  assert.deepEqual(received, ['1png:3', '2JPG:2', `:${8 * 1024 * 1024}`, `:${1024 * 1024}`]);
  answers.keep = () => Response.json({ problem: 'format', detail: '' });
  await assert.rejects(app.addChapter([new File(['x'], '1.zip')], 'A', '1'), { message: 'Không có trang truyện nào trong tệp này.' });
  assert.deepEqual(calls.at(-1), ['drop', { add: '4' }]);
});

test('the series of a file is guessed from its name', () => {
  const { app } = client({});
  for (const [name, series] of [['One Piece 12', 'One Piece'], ['Đêm trăng - Chương 3.5', 'Đêm trăng'], ['Moon_vol.02', 'Moon'], ['月 第10話', '月'], ['1984', '1984'], ['Extra', 'Extra']]) {
    assert.equal(app.seriesOf(name), series);
  }
});
