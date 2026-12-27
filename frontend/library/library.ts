import type { BatchSource } from '../batch/batch-queue.js';
import { onStudioExported, onStudioProcessingChange } from '../editor/form.js';
import { editorState as state } from '../editor/state.js';
import { onUiLanguageChange, t, tf } from '../i18n.js';
import { maybeById } from '../types/dom.js';
import {
  chapterFiles, chooseLibrary, coverUrl, findChapters, markTranslated, readLibrary,
  type Library, type LibraryChapter, type LibrarySeries,
} from './library-client.js';

interface LibraryActions {
  /** Opens a chapter in place of the pages in Studio. */
  openChapter(files: File[]): Promise<void>;
  /** Puts chapters in the Batch queue and shows it. */
  addToBatch(sources: BatchSource[]): void;
}

function make<K extends keyof HTMLElementTagNameMap>(
  tag: K, properties: Partial<HTMLElementTagNameMap[K]> = {}, ...children: (Node | string)[]
): HTMLElementTagNameMap[K] {
  const element = Object.assign(document.createElement(tag), properties);
  element.append(...children);
  return element;
}

const button = (id: string, kind: 'primary' | 'secondary' = 'secondary'): HTMLButtonElement =>
  make('button', { type: 'button', id: `studio-library-${id}`, className: `btn btn-${kind}` });

const message = (error: unknown): string => error instanceof Error ? error.message : String(error);

/** The bookshelf: series with covers, the chapters of one, and which are translated. */
export function setupLibrary({ openChapter, addToBatch }: LibraryActions): void {
  const anchor = maybeById('add-pages');
  if (!anchor || maybeById('studio-library-open')) return;

  const launch = button('open');
  launch.setAttribute('aria-haspopup', 'dialog');
  const back = button('back');
  const title = make('h2', { id: 'studio-library-title' });
  const close = button('close');
  const search = make('input', { type: 'search', id: 'studio-library-search', autofocus: true });
  const choose = button('choose');
  const folder = make('p', { id: 'studio-library-folder' });
  const status = make('p', { id: 'studio-library-status' });
  status.setAttribute('role', 'status');
  const shelf = make('ul', { id: 'studio-library-shelf' });
  const list = make('ol', { id: 'studio-library-chapters' });
  const pick = button('pick');
  const batch = button('batch', 'primary');
  const footer = make('div', { className: 'studio-library-bar' }, pick, batch);
  const dialog = make('dialog', { id: 'studio-library-dialog' },
    make('header', { className: 'studio-library-bar' }, back, title, close),
    make('div', { className: 'studio-library-bar' }, search, choose), folder, status, shelf, list, footer);
  dialog.setAttribute('aria-labelledby', title.id);
  launch.setAttribute('aria-controls', dialog.id);

  let library: Library = { folder: null };
  /** The name of the series whose chapters are shown. */
  let shown: string | undefined;
  const picked = new Set<string>();
  let busy = '';
  let problem = '';
  let reading = 0;
  /** The chapter open in Studio, for as long as its pages are. */
  let opened: { path: string; files: File[] } | undefined;

  const current = (): LibrarySeries | undefined => library.series?.find(series => series.name === shown);

  function card(series: LibrarySeries): HTMLLIElement {
    const done = series.chapters.filter(chapter => chapter.translated).length;
    const blank = (): HTMLElement => {
      const letter = make('span', { className: 'studio-library-cover', textContent: Array.from(series.name)[0] ?? '' });
      letter.setAttribute('aria-hidden', 'true');
      return letter;
    };
    let cover = blank();
    if (series.cover) {
      // The app answers only requests that say they come from Studio.
      const image = make('img', { className: 'studio-library-cover', alt: '', loading: 'lazy', crossOrigin: 'anonymous' });
      image.addEventListener('error', () => image.replaceWith(blank()));
      image.src = coverUrl(series.cover);
      cover = image;
    }
    const count = tf('dyn.library.count', '{count} chương', { count: series.chapters.length })
      + (done ? ` · ${tf('dyn.library.done', '{count} đã dịch', { count: done })}` : '');
    const open = make('button', { type: 'button', className: 'studio-library-series', title: series.name },
      cover, make('strong', { textContent: series.name }), make('small', { textContent: count }));
    open.addEventListener('click', () => {
      shown = series.name;
      picked.clear();
      render();
      back.focus();
    });
    return make('li', {}, open);
  }

  function line(series: LibrarySeries, chapter: LibraryChapter): HTMLLIElement {
    const box = make('input', { type: 'checkbox', checked: picked.has(chapter.path) });
    box.addEventListener('change', () => {
      if (box.checked) picked.add(chapter.path);
      else picked.delete(chapter.path);
      renderFooter(series);
    });
    const pages = chapter.pages === null ? chapter.path.split('.').at(-1)!.toUpperCase()
      : tf('dyn.library.pages', '{count} trang', { count: chapter.pages });
    const mark = make('button', {
      type: 'button', className: 'studio-library-mark', textContent: chapter.translated ? t('dyn.library.translated', 'Đã dịch') : t('dyn.library.untranslated', 'Chưa dịch'),
      title: t('dyn.library.markTitle', 'Bấm để đánh dấu hoặc bỏ dấu đã dịch'),
    });
    mark.dataset.translated = String(chapter.translated);
    mark.addEventListener('click', () => void setMark(chapter.path, !chapter.translated));
    const open = make('button', {
      type: 'button', className: 'btn btn-secondary', textContent: t('dyn.library.openChapter', 'Mở'),
      disabled: state.processing || Boolean(busy),
    });
    open.addEventListener('click', () => void openInStudio(chapter));
    return make('li', {},
      make('label', {}, box, make('span', { textContent: chapter.name }), make('small', { textContent: pages })), mark, open);
  }

  function renderFooter(series: LibrarySeries | undefined): void {
    footer.hidden = !series;
    pick.textContent = t('dyn.library.pick', 'Chọn các chương chưa dịch');
    batch.textContent = tf('dyn.library.batch', 'Đưa {count} chương vào Theo lô', { count: picked.size });
    batch.disabled = !picked.size || state.processing || Boolean(busy);
  }

  function render(): void {
    const series = current();
    launch.textContent = t('dyn.library.title', 'Tủ truyện');
    title.textContent = series?.name ?? t('dyn.library.title', 'Tủ truyện');
    back.textContent = t('dyn.library.back', '← Tủ truyện');
    back.hidden = !series;
    close.textContent = t('dyn.library.close', 'Đóng');
    search.placeholder = t('dyn.library.search', 'Tìm bộ hoặc chương');
    search.setAttribute('aria-label', search.placeholder);
    choose.textContent = library.folder ? t('dyn.library.change', 'Đổi thư mục…') : t('dyn.library.choose', 'Chọn thư mục truyện…');
    choose.disabled = Boolean(busy);
    folder.textContent = library.folder ?? '';
    folder.hidden = !library.folder;

    const found = (library.series ?? []).filter(item => findChapters(item, search.value).length);
    const chapters = series ? findChapters(series, search.value) : [];
    shelf.hidden = Boolean(series) || !found.length;
    list.hidden = !chapters.length;
    shelf.replaceChildren(...(series ? [] : found.map(card)));
    list.replaceChildren(...chapters.map(chapter => line(series!, chapter)));
    renderFooter(series);

    let text = busy || problem;
    if (!text && library.problem) text = tf('dyn.library.gone', 'Không mở được thư mục này: {reason}', { reason: library.problem });
    else if (!text && library.tooMany) text = t('dyn.library.tooMany', 'Thư mục này có quá nhiều tệp. Hãy chọn đúng thư mục chứa truyện.');
    else if (!text && !library.folder) {
      text = t('dyn.library.empty', 'Chọn thư mục chứa truyện trên máy. Mỗi thư mục con là một bộ; chương là thư mục ảnh hoặc tệp CBZ, ZIP, PDF.');
    } else if (!text && !library.series?.length) text = t('dyn.library.none', 'Thư mục này chưa có truyện.');
    else if (!text && !(series ? chapters : found).length) text = t('dyn.library.noMatch', 'Không có kết quả.');
    else if (!text && library.unreadable) {
      text = tf('dyn.library.unreadable', 'Windows không cho đọc {count} thư mục con.', { count: library.unreadable });
    }
    status.textContent = text;
    status.hidden = !text;
  }

  /** Read again each time the shelf is opened, so new chapters are there. */
  async function refresh(): Promise<void> {
    const turn = ++reading;
    problem = '';
    if (!library.series) busy = t('dyn.library.reading', 'Đang đọc thư mục truyện…');
    render();
    try {
      const next = await readLibrary();
      if (turn !== reading) return;
      library = next;
      const paths = new Set(library.series?.flatMap(series => series.chapters.map(chapter => chapter.path)));
      for (const path of picked) if (!paths.has(path)) picked.delete(path);
    } catch (error) {
      if (turn !== reading) return;
      problem = message(error);
    }
    busy = '';
    render();
  }

  async function setMark(path: string, translated: boolean): Promise<void> {
    try {
      await markTranslated(path, translated);
      for (const series of library.series ?? []) {
        for (const chapter of series.chapters) if (chapter.path === path) chapter.translated = translated;
      }
      problem = '';
    } catch (error) {
      problem = message(error);
    }
    render();
  }

  async function openInStudio(chapter: LibraryChapter): Promise<void> {
    if (state.processing || busy) return;
    if (state.files.length && !window.confirm(tf('dyn.library.replace',
      'Studio đang mở {count} trang. Mở chương này thay vào đó? Phần chưa lưu sẽ mất.', { count: state.files.length }))) return;
    busy = tf('dyn.library.opening', 'Đang mở {name}…', { name: chapter.name });
    problem = '';
    render();
    try {
      const files = await chapterFiles(chapter.path);
      // Closing the shelf meanwhile calls it off.
      if (!dialog.open) return;
      dialog.close();
      const before = state.files;
      await openChapter(files);
      if (state.files !== before) opened = { path: chapter.path, files: state.files };
    } catch (error) {
      problem = message(error);
    } finally {
      busy = '';
      render();
    }
  }

  launch.addEventListener('click', () => {
    if (dialog.open) return;
    dialog.showModal();
    void refresh();
  });
  maybeById('welcome-library-btn')?.addEventListener('click', () => launch.click());
  close.addEventListener('click', () => dialog.close());
  dialog.addEventListener('keydown', event => event.stopPropagation());
  back.addEventListener('click', () => {
    shown = undefined;
    picked.clear();
    render();
    search.focus();
  });
  search.addEventListener('input', render);
  choose.addEventListener('click', async () => {
    try {
      if (!await chooseLibrary()) return;
      library = { folder: null };
      shown = undefined;
      picked.clear();
      search.value = '';
      await refresh();
    } catch (error) {
      problem = message(error);
      render();
    }
  });
  pick.addEventListener('click', () => {
    const series = current();
    if (!series) return;
    picked.clear();
    for (const chapter of findChapters(series, search.value)) if (!chapter.translated) picked.add(chapter.path);
    render();
  });
  batch.addEventListener('click', () => {
    const series = current();
    if (!series || state.processing || busy) return;
    const chapters = series.chapters.filter(chapter => picked.has(chapter.path));
    dialog.close();
    picked.clear();
    addToBatch(chapters.map(({ name, path, pages }) => ({
      label: `${series.name} ${name.replaceAll('/', ' ')}`,
      path,
      pageCount: pages ?? 0,
      // Read when its turn comes, so a long queue does not fill the memory.
      input: { load: async () => {
        const files = await chapterFiles(path);
        return pages === null ? { archive: files[0] } : { images: files };
      } },
      saved: () => void setMark(path, true),
    })));
  });
  onStudioExported(() => {
    if (opened && state.files === opened.files) void setMark(opened.path, true);
  });
  onStudioProcessingChange(() => { if (dialog.open) render(); });
  onUiLanguageChange(render);
  anchor.insertAdjacentElement('afterend', launch);
  document.body.append(dialog);
  render();
}
