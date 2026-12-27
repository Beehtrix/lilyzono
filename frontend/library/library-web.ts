import { onUiLanguageChange, t, tf } from '../i18n.js';
import { askFor, make, messageOf } from './dialog.js';
import { createLibraryAbout } from './library-about.js';
import {
  addSource, browse, cancelDownload, matches, pictureUrl, problemText, readDownloads, readSources, removeSource, seriesOf, startDownload,
  type LibraryDownload, type LibrarySource, type WebEntry, type WebFeed,
} from './library-client.js';

/** What the shelf does for the web side. */
interface Shelf {
  /** False when there is no comic folder and the user chose none. */
  ensureFolder(): Promise<boolean>;
  /** Opens a chapter of the shelf in Read or in Edit. */
  open(path: string, name: string, reading: boolean): Promise<void>;
  /** New chapters have come. */
  refresh(): Promise<void>;
  seriesNames(): string[];
  /** A cover with a letter in its place while there is none. */
  cover(name: string, address: string | null): HTMLElement;
  /** Shows the frame around this view again. */
  changed(): void;
}

interface Level {
  source: string;
  title: string;
  open: string;
  feed?: WebFeed;
  problem?: string;
}

interface Result { feed?: WebFeed; problem?: string }

/** Lists are read to the end to count the chapters, but not without one. */
const MAX_PARTS = 60;
const TICK = 500;

const keyOf = (source: string, get: string): string => `${source} ${get}`;
const running = (download: LibraryDownload): boolean => download.state === 'waiting' || download.state === 'running';

/** Finds series in the sources, lists their chapters, and downloads them to the shelf. */
export function createLibraryWeb(shelf: Shelf) {
  const view = make('div', { id: 'studio-library-web', className: 'studio-library-scroll' });
  const queue = make('ul', { id: 'studio-library-downloads', hidden: true });
  let sources: LibrarySource[] = [];
  /** The one source searched, or all. */
  let only = '';
  let words = '';
  let results = new Map<string, Result>();
  /** From the series pressed first to the one shown. */
  let trail: Level[] = [];
  const picked = new Set<string>();
  let turn = 0;
  let downloads: LibraryDownload[] = [];
  const lines = new Map<number, { line: HTMLLIElement; text: HTMLElement; bar: HTMLProgressElement; stop: HTMLButtonElement }>();
  /** Opens as soon as it is on the shelf. */
  let wanted: { key: string; reading: boolean } | undefined;
  let watching = false;
  let problem = '';

  const about = createLibraryAbout(() => shelf.changed());

  const level = (): Level | undefined => trail.at(-1);
  const chapters = (): WebEntry[] => level()?.feed?.entries.filter(entry => entry.get) ?? [];
  const downloadOf = (source: string, entry: WebEntry) => downloads.find(item => item.source === source && item.get === entry.get);

  function told(action: Promise<unknown>): void {
    action.catch(error => {
      problem = messageOf(error);
      shelf.changed();
    });
  }

  async function search(next: string): Promise<void> {
    words = next.trim();
    trail = [];
    picked.clear();
    problem = '';
    const mine = ++turn;
    results = new Map();
    // One source chosen is searched alone.
    void about.search(only ? '' : words);
    shelf.changed();
    try {
      sources = await readSources();
    } catch (error) {
      problem = messageOf(error);
    }
    if (mine !== turn) return;
    if (!sources.some(source => source.id === only)) only = '';
    shelf.changed();
    await Promise.all(sources.filter(source => !only || source.id === only).map(async source => {
      let result: Result;
      try {
        result = { feed: await browse(source.id, words ? { search: words } : {}) };
      } catch (error) {
        result = { problem: messageOf(error) };
      }
      if (mine !== turn) return;
      results.set(source.id, result);
      shelf.changed();
    }));
  }

  /** Adds the next part of a list to it. */
  async function more(source: string, feed: WebFeed): Promise<void> {
    const next = await browse(source, { open: feed.next! });
    feed.entries.push(...next.entries);
    // A server that names the same part again would never end.
    feed.next = next.next === feed.next ? null : next.next;
  }

  async function enter(at: Level): Promise<void> {
    trail.push(at);
    picked.clear();
    const mine = ++turn;
    shelf.changed();
    try {
      at.feed = await browse(at.source, { open: at.open });
      for (let part = 1; mine === turn && at.feed.next && chapters().length && part < MAX_PARTS; part++) {
        shelf.changed();
        await more(at.source, at.feed);
      }
    } catch (error) {
      at.problem = messageOf(error);
    }
    if (mine === turn) shelf.changed();
  }

  function back(): void {
    if (about.title) return about.back();
    trail.pop();
    picked.clear();
    turn++;
    // A list left before it was read to the end is read again.
    const at = level();
    if (at && !at.feed) {
      trail.pop();
      void enter({ source: at.source, title: at.title, open: at.open });
    } else shelf.changed();
  }

  async function download(source: string, items: Array<{ get: string; title: string }>, series: string): Promise<boolean> {
    if (!await shelf.ensureFolder()) return false;
    for (const { get, title } of items) await startDownload(source, get, series || (title ? seriesOf(title) : ''), title);
    problem = '';
    void watch();
    return true;
  }

  async function openEntry(source: string, entry: WebEntry, series: string, reading: boolean): Promise<void> {
    if (entry.path) return shelf.open(entry.path, entry.title, reading);
    wanted = { key: keyOf(source, entry.get!), reading };
    if (!await download(source, [{ get: entry.get!, title: entry.title }], series)) wanted = undefined;
  }

  /** Follows the downloads until all are over. */
  async function watch(): Promise<void> {
    if (watching) return;
    watching = true;
    let failures = 0;
    for (;;) {
      const before = new Map(downloads.map(item => [item.id, item.state]));
      try {
        downloads = await readDownloads();
        failures = 0;
      } catch (error) {
        if (++failures < 5) { await new Promise(done => setTimeout(done, TICK)); continue; }
        problem = messageOf(error);
        break;
      }
      const news = downloads.filter(item => before.get(item.id) !== item.state);
      const come = news.filter(item => item.state === 'done');
      for (const item of come) {
        for (const feed of [...trail.map(at => at.feed), ...Array.from(results.values(), result => result.feed)]) {
          for (const entry of feed?.entries ?? []) if (entry.get === item.get) entry.path = item.path;
        }
      }
      renderQueue();
      if (news.length || before.size !== downloads.length) shelf.changed();
      if (come.length) await shelf.refresh();
      for (const item of news) {
        if (running(item) || wanted?.key !== keyOf(item.source, item.get)) continue;
        const { reading } = wanted;
        wanted = undefined;
        if (item.path) await shelf.open(item.path, item.chapter, reading);
      }
      if (!downloads.some(running)) break;
      await new Promise(done => setTimeout(done, TICK));
    }
    watching = false;
  }

  function renderQueue(): void {
    queue.hidden = !downloads.length;
    for (const [id, { line }] of lines) {
      if (downloads.some(item => item.id === id)) continue;
      line.remove();
      lines.delete(id);
    }
    for (const item of downloads) {
      let row = lines.get(item.id);
      if (!row) {
        const stop = make('button', { type: 'button', className: 'btn btn-secondary' });
        stop.addEventListener('click', () => told(cancelDownload(item.id).then(async () => {
          if (wanted?.key === keyOf(item.source, item.get)) wanted = undefined;
          downloads = (await readDownloads()).filter(other => other.state !== 'cancelled');
          renderQueue();
          shelf.changed();
        })));
        row = { line: make('li'), text: make('small'), bar: make('progress', { max: 1 }), stop };
        row.line.append(make('span', { textContent: [item.series, item.chapter || item.get].filter(Boolean).join(' · ') }), row.text, row.bar, stop);
        lines.set(item.id, row);
        queue.append(row.line);
      }
      row.bar.hidden = !running(item);
      if (item.total) row.bar.value = item.received / item.total;
      else row.bar.removeAttribute('value');
      row.line.dataset.state = item.state;
      row.text.textContent = item.problem ? problemText(item.problem)
        : item.state === 'done' ? t('dyn.library.inShelf', 'Đã có trong tủ')
          : item.state === 'waiting' ? t('dyn.library.waiting', 'Đang chờ')
            : item.total ? `${Math.floor(item.received / item.total * 100)}%` : t('dyn.library.downloading', 'Đang tải…');
      row.stop.textContent = running(item) ? t('dyn.library.cancel', 'Hủy') : t('dyn.library.dismiss', 'Ẩn');
    }
  }

  function card(source: string, entry: WebEntry): HTMLLIElement {
    const note = [entry.author, entry.count === null ? '' : tf('dyn.library.count', '{count} chương', { count: entry.count })].filter(Boolean).join(' · ');
    const open = make('button', { type: 'button', className: 'studio-library-series', title: entry.title },
      shelf.cover(entry.title, entry.cover && pictureUrl(source, entry.cover)), make('strong', { textContent: entry.title }), make('small', { textContent: note }));
    open.dataset.key = entry.open!;
    open.addEventListener('click', () => void enter({ source, title: entry.title, open: entry.open! }));
    return make('li', {}, open);
  }

  function row(source: string, entry: WebEntry, series: string, choose: boolean): HTMLLIElement {
    const loading = entry.get ? downloadOf(source, entry) : undefined;
    const busy = Boolean(loading && running(loading));
    const box = make('input', { type: 'checkbox', checked: Boolean(entry.get && picked.has(entry.get)), disabled: !entry.get || Boolean(entry.path) || busy });
    box.addEventListener('change', () => {
      if (box.checked) picked.add(entry.get!);
      else picked.delete(entry.get!);
      shelf.changed();
    });
    const press = (key: string, label: string, act: () => Promise<unknown>, disabled = false): HTMLButtonElement => {
      const button = make('button', { type: 'button', className: 'btn btn-secondary studio-library-open', textContent: label, disabled });
      button.dataset.key = `${key} ${entry.get}`;
      button.addEventListener('click', () => told(act()));
      return button;
    };
    const name = make('label', {}, ...(choose ? [box] : []), make('span', { textContent: entry.title }),
      make('small', { textContent: entry.unsupported ? t('dyn.library.unsupported', 'Định dạng app chưa mở được') : choose ? '' : entry.author }));
    box.dataset.key = `box ${entry.get}`;
    if (!entry.get) return make('li', {}, name);
    const state = entry.path ? t('dyn.library.inShelf', 'Đã có trong tủ') : busy ? t('dyn.library.downloading', 'Đang tải…') : t('dyn.library.download', 'Tải về');
    return make('li', {}, name,
      press('read', t('nav.read', 'Đọc'), () => openEntry(source, entry, series, true), busy),
      press('get', state, () => download(source, [{ get: entry.get!, title: entry.title }], series), Boolean(entry.path) || busy),
      press('edit', t('nav.edit', 'Chỉnh sửa'), () => openEntry(source, entry, series, false), busy));
  }

  /** Series as cards, then what can be downloaded as it is. */
  function listed(source: string, feed: WebFeed, series: string): HTMLElement[] {
    const cards = feed.entries.filter(entry => entry.open && !entry.get);
    const rows = feed.entries.filter(entry => entry.get || entry.unsupported);
    const parts: HTMLElement[] = [];
    if (cards.length) parts.push(make('ul', { className: 'studio-library-grid' }, ...cards.map(entry => card(source, entry))));
    if (rows.length) parts.push(make('ol', { className: 'studio-library-list' }, ...rows.map(entry => row(source, entry, series, Boolean(series)))));
    if (feed.next) {
      const next = make('button', { type: 'button', className: 'btn btn-secondary', textContent: t('dyn.library.more', 'Xem thêm') });
      next.addEventListener('click', () => {
        next.disabled = true;
        told(more(source, feed).then(shelf.changed));
      });
      parts.push(next);
    }
    if (!parts.length) parts.push(make('p', { textContent: t('dyn.library.noMatch', 'Không có kết quả.') }));
    return parts;
  }

  function render(): void {
    if (about.title) {
      view.replaceChildren(...about.render());
      return;
    }
    const at = level();
    const reading = (): HTMLElement => make('p', { textContent: t('dyn.library.searching', 'Đang tìm…') });
    if (at) {
      view.replaceChildren(...(at.problem ? [make('p', { textContent: at.problem })] : []),
        ...(at.feed ? listed(at.source, at.feed, at.title) : at.problem ? [] : [reading()]));
      return;
    }
    view.replaceChildren(...about.render(), ...sources.filter(source => !only || source.id === only).map(source => {
      const heading = make('div', { className: 'studio-library-bar' }, make('h3', { textContent: source.name }));
      if (source.url) {
        const remove = make('button', { type: 'button', className: 'btn btn-secondary', textContent: t('dyn.library.removeSource', 'Bỏ nguồn') });
        remove.addEventListener('click', () => {
          if (window.confirm(tf('dyn.library.removeSourceAsk', 'Bỏ nguồn {name}? Truyện đã tải vẫn ở trong tủ.', { name: source.name }))) {
            told(removeSource(source.id).then(() => search(words)));
          }
        });
        heading.append(make('small', { textContent: new URL(source.url).host }), remove);
      }
      const result = results.get(source.id);
      return make('section', {}, heading, ...(result?.feed ? listed(source.id, result.feed, '')
        : [result?.problem ? make('p', { textContent: result.problem }) : reading()]));
    }));
  }

  onUiLanguageChange(renderQueue);
  return {
    view, queue, render, search, back,
    get words(): string { return words; },
    get started(): boolean { return turn > 0; },
    get sources(): readonly LibrarySource[] { return sources; },
    get only(): string { return only; },
    set only(id: string) { only = id; },
    get problem(): string { return problem; },
    /** The series shown, and how many chapters it has. */
    get place(): { title: string; count: number | undefined } | undefined {
      if (about.title) return { title: about.title, count: undefined };
      const at = level();
      if (!at) return undefined;
      const count = chapters().length;
      return { title: at.title, count: count ? Math.max(count, at.feed?.total ?? 0) : undefined };
    },
    /** Chapters that can be ticked, and how many are. */
    get choice(): { open: number; picked: number } | undefined {
      const at = level();
      if (about.title || !at || !chapters().length) return undefined;
      return { open: chapters().filter(entry => !entry.path).length, picked: picked.size };
    },
    pickAll(search: string): void {
      picked.clear();
      const at = level();
      if (!at) return;
      for (const entry of chapters()) {
        const loading = downloadOf(at.source, entry);
        if (!entry.path && !(loading && running(loading)) && matches(entry.title, search)) picked.add(entry.get!);
      }
      shelf.changed();
    },
    downloadPicked(): void {
      const at = level();
      if (!at) return;
      const items = chapters().filter(entry => picked.has(entry.get!)).map(entry => ({ get: entry.get!, title: entry.title }));
      told(download(at.source, items, at.title).then(started => {
        if (started) picked.clear();
        shelf.changed();
      }));
    },
    askSource(): void {
      askFor({
        className: 'studio-library-login',
        title: t('dyn.library.addSource', 'Thêm nguồn'),
        text: t('dyn.library.addSourceText', 'Dán địa chỉ danh mục OPDS. Komga, Kavita và Calibre đều có. Tên và mật khẩu chỉ cần khi máy chủ đòi, và được Windows mã hóa trên máy này.'),
        fields: [
          { name: 'url', label: t('dyn.library.address', 'Địa chỉ'), required: true },
          { name: 'user', label: t('dyn.library.user', 'Tên đăng nhập') },
          { name: 'password', label: t('dyn.library.password', 'Mật khẩu'), type: 'password' },
        ],
        submit: t('dyn.library.add', 'Thêm'),
        async act({ url, user, password }) {
          only = await addSource(url, user, password);
          void search('');
        },
      });
    },
    askLink(): void {
      askFor({
        title: t('dyn.library.addLink', 'Tải từ link'),
        text: t('dyn.library.addLinkText', 'Dán link tải thẳng tới một tệp CBZ, ZIP hoặc PDF.'),
        fields: [
          { name: 'url', label: 'Link', required: true },
          { name: 'series', label: t('dyn.library.series', 'Bộ truyện'), names: shelf.seriesNames() },
          { name: 'chapter', label: t('dyn.library.chapterOptional', 'Chương (để trống thì lấy tên tệp)') },
        ],
        submit: t('dyn.library.downloadLink', 'Tải'),
        async act({ url, series, chapter }) {
          await download('', [{ get: url, title: chapter }], series);
        },
      });
    },
  };
}
