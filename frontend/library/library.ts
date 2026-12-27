import { groupStudioBatch, type BatchSource } from '../batch/batch-queue.js';
import { isLibraryShown, setStudioReading, showLibrary } from '../app-mode.js';
import { onStudioExported, onStudioProcessingChange, uploadTypeset } from '../editor/form.js';
import { editorState as state } from '../editor/state.js';
import { onUiLanguageChange, t, tf } from '../i18n.js';
import { maybeById } from '../types/dom.js';
import { askFor, make, messageOf } from './dialog.js';
import {
  addChapter, chapterFiles, chooseLibrary, coverUrl, findChapters, markTranslated, readLibrary, seriesOf, showInExplorer,
  type Library, type LibraryChapter, type LibrarySeries,
} from './library-client.js';
import { createLibraryWeb } from './library-web.js';

interface LibraryActions {
  /** Opens a chapter in place of the pages in Studio. */
  openChapter(files: File[]): Promise<void>;
  /** Puts chapters in the Batch queue and shows it. */
  addToBatch(sources: BatchSource[]): void;
}

const button = (id: string, kind: 'primary' | 'secondary' = 'secondary'): HTMLButtonElement =>
  make('button', { type: 'button', id: `studio-library-${id}`, className: `btn btn-${kind}` });

/** The files of what was dropped, those in folders with their path. */
async function droppedFiles(items: DataTransferItemList): Promise<Array<{ file: File; path: string }>> {
  // The list is empty after the first wait.
  const entries = Array.from(items, item => item.webkitGetAsEntry()).filter(entry => entry !== null);
  const found: Array<{ file: File; path: string }> = [];
  async function walk(entry: FileSystemEntry): Promise<void> {
    if (entry.isFile) {
      const file = await new Promise<File>((done, failed) => (entry as FileSystemFileEntry).file(done, failed));
      found.push({ file, path: entry.fullPath.slice(1) });
      return;
    }
    const reader = (entry as FileSystemDirectoryEntry).createReader();
    for (;;) {
      // A hundred at a time.
      const part = await new Promise<FileSystemEntry[]>((done, failed) => reader.readEntries(done, failed));
      if (!part.length) return;
      for (const inner of part) await walk(inner);
    }
  }
  for (const entry of entries) await walk(entry);
  return found;
}

/** The bookshelf, a tab beside Read and Edit: the comics on this computer, and those found on the web. */
export function setupLibrary({ openChapter, addToBatch }: LibraryActions): void {
  const root = maybeById('library');
  if (!root) return;

  const here = button('here');
  const online = button('online');
  const search = make('input', { type: 'search', id: 'studio-library-search' });
  const filter = make('select', { id: 'studio-library-filter' }, ...['all', 'raw', 'done'].map(value => make('option', { value })));
  const sort = make('select', { id: 'studio-library-sort' }, ...['name', 'new'].map(value => make('option', { value })));
  const source = make('select', { id: 'studio-library-source' });
  const add = button('add', 'primary');
  const addFolder = button('add-folder');
  const addSource = button('add-source');
  const addLink = button('add-link');
  const files = make('input', { type: 'file', multiple: true, hidden: true, accept: '.cbz,.zip,.pdf,.png,.jpg,.jpeg,.webp,.gif,.avif' });
  const folders = make('input', { type: 'file', multiple: true, hidden: true });
  folders.setAttribute('webkitdirectory', '');

  const back = button('back');
  const title = make('h2', { id: 'studio-library-title' });
  const note = make('small', { id: 'studio-library-note' });
  const explore = button('explore');
  const choose = button('choose');
  const status = make('p', { id: 'studio-library-status' });
  status.setAttribute('role', 'status');
  const findOnline = button('find-online');
  const shelf = make('ul', { id: 'studio-library-shelf', className: 'studio-library-grid studio-library-scroll' });
  const list = make('ol', { id: 'studio-library-chapters', className: 'studio-library-list studio-library-scroll' });
  const pick = button('pick');
  const batch = button('batch', 'primary');
  const footer = make('div', { className: 'studio-library-bar studio-library-foot' }, pick, batch);

  let library: Library = { folder: null };
  /** Series of the web instead of the folder's. */
  let onWeb = false;
  /** The name of the series whose chapters are shown. */
  let shown: string | undefined;
  const picked = new Set<string>();
  let busy = '';
  let problem = '';
  let reading = 0;
  /** The chapter open in Studio, for as long as its pages are. */
  let opened: { path: string; files: File[] } | undefined;
  const covers = new Map<string, HTMLElement>();

  const web = createLibraryWeb({
    ensureFolder,
    open: (path, name, read) => openInStudio(path, name, read),
    refresh,
    seriesNames: () => library.series?.map(series => series.name) ?? [],
    cover,
    changed: render,
  });
  root.append(
    make('div', { className: 'studio-library-bar studio-library-head' },
      make('div', { className: 'studio-library-views' }, here, online), search, filter, sort, source, add, addFolder, addSource, addLink, files, folders),
    make('div', { className: 'studio-library-bar' }, back, title, note, explore, choose),
    make('div', { className: 'studio-library-bar' }, status, findOnline), shelf, list, web.view, web.queue, footer);

  const current = (): LibrarySeries | undefined => library.series?.find(series => series.name === shown);

  /** One element for each picture, so a list drawn again does not load it again. */
  function cover(name: string, address: string | null): HTMLElement {
    const key = `${name}\n${address}`;
    const kept = covers.get(key);
    if (kept) return kept;
    const letter = make('span', { className: 'studio-library-cover', textContent: Array.from(name)[0] ?? '' });
    letter.setAttribute('aria-hidden', 'true');
    let element: HTMLElement = letter;
    if (address) {
      // The app answers only requests that say they come from Studio.
      const image = make('img', { className: 'studio-library-cover', alt: '', loading: 'lazy', crossOrigin: 'anonymous' });
      image.addEventListener('error', () => {
        covers.delete(key);
        image.replaceWith(letter);
      });
      image.src = address;
      element = image;
    }
    covers.set(key, element);
    return element;
  }

  const wantedChapters = (series: LibrarySeries): LibraryChapter[] => findChapters(series, search.value)
    .filter(chapter => filter.value === 'all' || chapter.translated === (filter.value === 'done'));
  const newest = (series: LibrarySeries): number => Math.max(...series.chapters.map(chapter => chapter.added));

  function card(series: LibrarySeries): HTMLLIElement {
    const done = series.chapters.filter(chapter => chapter.translated).length;
    const count = tf('dyn.library.count', '{count} chương', { count: series.chapters.length })
      + (done ? ` · ${tf('dyn.library.done', '{count} đã dịch', { count: done })}` : '');
    const open = make('button', { type: 'button', className: 'studio-library-series', title: series.name },
      cover(series.name, series.cover && `${coverUrl(series.cover)}&at=${newest(series)}`), make('strong', { textContent: series.name }), make('small', { textContent: count }));
    open.dataset.key = series.name;
    open.addEventListener('click', () => {
      shown = series.name;
      picked.clear();
      render();
      back.focus();
    });
    return make('li', {}, open);
  }

  function line(chapter: LibraryChapter): HTMLLIElement {
    const box = make('input', { type: 'checkbox', checked: picked.has(chapter.path) });
    box.dataset.key = `box ${chapter.path}`;
    box.addEventListener('change', () => {
      if (box.checked) picked.add(chapter.path);
      else picked.delete(chapter.path);
      renderFooter();
    });
    const pages = chapter.pages === null ? chapter.path.split('.').at(-1)!.toUpperCase()
      : tf('dyn.library.pages', '{count} trang', { count: chapter.pages });
    const mark = make('button', {
      type: 'button', className: 'studio-library-mark', textContent: chapter.translated ? t('dyn.library.translated', 'Đã dịch') : t('dyn.library.untranslated', 'Chưa dịch'),
      title: t('dyn.library.markTitle', 'Bấm để đánh dấu hoặc bỏ dấu đã dịch'),
    });
    mark.dataset.translated = String(chapter.translated);
    mark.dataset.key = `mark ${chapter.path}`;
    mark.addEventListener('click', () => void setMark(chapter.path, !chapter.translated));
    const open = (read: boolean): HTMLButtonElement => {
      const press = make('button', {
        type: 'button', className: 'btn btn-secondary studio-library-open', textContent: read ? t('nav.read', 'Đọc') : t('nav.edit', 'Chỉnh sửa'),
        disabled: state.processing || Boolean(busy),
      });
      press.dataset.key = `${read ? 'read' : 'edit'} ${chapter.path}`;
      press.addEventListener('click', () => void openInStudio(chapter.path, chapter.name, read));
      return press;
    };
    return make('li', {},
      make('label', {}, box, make('span', { textContent: chapter.name }), make('small', { textContent: pages })), mark, open(true), open(false));
  }

  function renderFooter(): void {
    const choice = onWeb ? web.choice : current() && { picked: picked.size, open: current()!.chapters.length };
    footer.hidden = !choice;
    if (!choice) return;
    pick.textContent = onWeb ? t('dyn.library.pickMissing', 'Chọn các chương chưa có') : t('dyn.library.pick', 'Chọn các chương chưa dịch');
    pick.disabled = !choice.open;
    batch.textContent = onWeb ? tf('dyn.library.downloadPicked', 'Tải {count} chương', { count: choice.picked })
      : tf('dyn.library.batch', 'Đưa {count} chương vào Theo lô', { count: choice.picked });
    batch.disabled = !choice.picked || (!onWeb && (state.processing || Boolean(busy)));
  }

  function renderShelf(): string {
    const series = current();
    const found = (library.series ?? []).filter(item => wantedChapters(item).length);
    if (sort.value === 'new') found.sort((a, b) => newest(b) - newest(a));
    const chapters = series ? wantedChapters(series) : [];
    if (sort.value === 'new') chapters.sort((a, b) => b.added - a.added);
    shelf.hidden = Boolean(series) || !found.length;
    list.hidden = !chapters.length;
    shelf.replaceChildren(...(series ? [] : found.map(card)));
    list.replaceChildren(...chapters.map(line));
    const nothing = Boolean(library.series?.length) && !(series ? chapters : found).length;
    findOnline.hidden = !nothing || !search.value.trim();
    findOnline.textContent = tf('dyn.library.findOnline', 'Tìm “{words}” trên mạng', { words: search.value.trim() });
    if (library.problem) return tf('dyn.library.gone', 'Không mở được thư mục này: {reason}', { reason: library.problem });
    if (library.tooMany) return t('dyn.library.tooMany', 'Thư mục này có quá nhiều tệp. Hãy chọn đúng thư mục chứa truyện.');
    if (!library.folder) {
      return t('dyn.library.empty', 'Chọn thư mục chứa truyện trên máy. Mỗi thư mục con là một bộ; chương là thư mục ảnh hoặc tệp CBZ, ZIP, PDF.');
    }
    if (!library.series?.length) return t('dyn.library.none', 'Tủ chưa có truyện. Kéo thư mục ảnh hoặc tệp CBZ, ZIP, PDF thả vào đây, hoặc tìm trên mạng.');
    if (nothing) return t('dyn.library.noMatch', 'Không có kết quả.');
    if (library.unreadable) return tf('dyn.library.unreadable', 'Windows không cho đọc {count} thư mục con.', { count: library.unreadable });
    return '';
  }

  function render(): void {
    const at = document.activeElement;
    const focused = at instanceof HTMLElement && root!.contains(at) ? at.dataset.key : undefined;
    const series = onWeb ? undefined : current();
    const place = onWeb ? web.place : series && { title: series.name, count: series.chapters.length };
    here.textContent = t('dyn.library.here', 'Trong máy');
    online.textContent = t('dyn.library.online', 'Tìm trên mạng');
    here.setAttribute('aria-pressed', String(!onWeb));
    online.setAttribute('aria-pressed', String(onWeb));
    search.placeholder = onWeb ? t('dyn.library.searchWeb', 'Gõ tên truyện rồi bấm Enter') : t('dyn.library.search', 'Tìm bộ hoặc chương');
    search.setAttribute('aria-label', search.placeholder);
    for (const [select, label, names] of [
      [filter, t('dyn.library.filter', 'Lọc'), [t('dyn.library.all', 'Tất cả'), t('dyn.library.untranslated', 'Chưa dịch'), t('dyn.library.translated', 'Đã dịch')]],
      [sort, t('dyn.library.sort', 'Sắp xếp'), [t('dyn.library.byName', 'Theo tên'), t('dyn.library.byNew', 'Mới thêm')]],
    ] as const) {
      select.setAttribute('aria-label', label);
      select.hidden = onWeb;
      Array.from(select.options).forEach((option, index) => { option.textContent = names[index]; });
    }
    source.hidden = !onWeb;
    source.setAttribute('aria-label', t('dyn.library.source', 'Nguồn'));
    source.replaceChildren(make('option', { value: '', textContent: t('dyn.library.allSources', 'Mọi nguồn') }),
      ...web.sources.map(({ id, name }) => make('option', { value: id, textContent: name })));
    source.value = web.only;
    add.textContent = t('dyn.library.addFiles', 'Thêm tệp…');
    addFolder.textContent = t('dyn.library.addFolder', 'Thêm thư mục…');
    add.hidden = addFolder.hidden = onWeb || !library.folder;
    add.disabled = addFolder.disabled = Boolean(busy);
    addSource.textContent = t('dyn.library.addSourceButton', 'Thêm nguồn…');
    addLink.textContent = t('dyn.library.addLinkButton', 'Tải từ link…');
    addSource.hidden = addLink.hidden = !onWeb;

    back.textContent = t('dyn.library.back', '← Quay lại');
    back.hidden = !place;
    title.textContent = place?.title ?? (onWeb ? '' : library.folder ?? '');
    title.classList.toggle('is-folder', !place);
    note.textContent = place?.count === undefined ? '' : tf('dyn.library.count', '{count} chương', { count: place.count });
    explore.textContent = t('dyn.library.explore', 'Mở thư mục');
    explore.hidden = !series;
    choose.textContent = library.folder ? t('dyn.library.change', 'Đổi thư mục…') : t('dyn.library.choose', 'Chọn thư mục truyện…');
    choose.className = `btn btn-${library.folder ? 'secondary' : 'primary'}`;
    choose.disabled = Boolean(busy);
    choose.hidden = onWeb || Boolean(series);

    let text = '';
    web.view.hidden = !onWeb;
    if (onWeb) {
      shelf.hidden = list.hidden = findOnline.hidden = true;
      web.render();
      text = web.problem;
    } else text = renderShelf();
    renderFooter();
    status.textContent = busy || problem || text;
    status.hidden = !status.textContent;
    if (focused) root!.querySelector<HTMLElement>(`[data-key="${CSS.escape(focused)}"]`)?.focus();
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
      problem = messageOf(error);
    }
    busy = '';
    render();
  }

  async function chooseFolder(): Promise<boolean> {
    try {
      if (!await chooseLibrary()) return false;
      library = { folder: null };
      shown = undefined;
      picked.clear();
      await refresh();
      return Boolean(library.folder);
    } catch (error) {
      problem = messageOf(error);
      render();
      return false;
    }
  }

  async function ensureFolder(): Promise<boolean> {
    if (!library.folder) await refresh();
    return Boolean(library.folder) || chooseFolder();
  }

  async function setMark(path: string, translated: boolean): Promise<void> {
    try {
      await markTranslated(path, translated);
      for (const series of library.series ?? []) {
        for (const chapter of series.chapters) if (chapter.path === path) chapter.translated = translated;
      }
      problem = '';
    } catch (error) {
      problem = messageOf(error);
    }
    render();
  }

  async function openInStudio(path: string, name: string, read: boolean): Promise<void> {
    if (state.processing || busy) return;
    // Already open: going on in the other tab loses nothing.
    if (opened?.path === path && opened.files === state.files) {
      setStudioReading(read);
      return;
    }
    // A chapter that was only read has nothing to lose.
    const untouched = opened?.files === state.files && !uploadTypeset.completed;
    if (state.files.length && !untouched && !window.confirm(tf('dyn.library.replace',
      'Studio đang mở {count} trang. Mở chương này thay vào đó? Phần chưa lưu sẽ mất.', { count: state.files.length }))) return;
    busy = tf('dyn.library.opening', 'Đang mở {name}…', { name });
    problem = '';
    render();
    try {
      const pages = await chapterFiles(path);
      // Leaving the shelf meanwhile calls it off.
      if (!isLibraryShown()) return;
      const before = state.files;
      await openChapter(pages);
      if (state.files !== before) {
        opened = { path, files: state.files };
        setStudioReading(read);
      }
    } catch (error) {
      problem = messageOf(error);
    } finally {
      busy = '';
      render();
    }
  }

  /** Asks which series the files are of, and copies them to the shelf. */
  async function addFiles(all: Array<{ file: File; path: string }>): Promise<void> {
    if (busy || !all.length || !await ensureFolder()) return;
    const paths = new Map(all.map(({ file, path }) => [file, path]));
    const found = groupStudioBatch(paths.keys(), file => paths.get(file)!);
    if (!found.length) {
      problem = t('dyn.library.nothingToAdd', 'Không có ảnh hay tệp CBZ, ZIP, PDF nào để thêm.');
      render();
      return;
    }
    // "Series/Chapter 1/1.png" names both; "Chapter 1.cbz" only itself.
    const chapters = found.map(({ label, path, input }) => {
      const above = path.split('/').slice(0, -1);
      return { label, series: above[0] ?? (label && seriesOf(label)), input: input as { archive: File } | { images: File[] } };
    });
    const guesses = [...new Set(chapters.map(({ series }) => series))];
    const several = chapters.length > 1;
    askFor({
      title: t('dyn.library.addTitle', 'Thêm vào tủ'),
      text: several ? tf('dyn.library.addSeveral', '{count} chương: {names}', {
        count: chapters.length, names: chapters.slice(0, 6).map(({ label }) => label).join(', ') + (chapters.length > 6 ? '…' : ''),
      }) : t('dyn.library.addOne', 'App chép truyện vào thư mục truyện; tệp gốc giữ nguyên.'),
      fields: [
        {
          name: 'series', value: current()?.name ?? (guesses.length === 1 ? guesses[0] : ''), names: library.series?.map(series => series.name),
          required: guesses.length === 1, label: guesses.length === 1 ? t('dyn.library.series', 'Bộ truyện') : t('dyn.library.seriesOptional', 'Bộ truyện (để trống thì lấy tên thư mục)'),
        },
        ...(several ? [] : [{ name: 'chapter', value: chapters[0].label || t('dyn.library.firstChapter', 'Chương 1'), label: t('dyn.library.chapter', 'Chương'), required: true }]),
      ],
      submit: t('dyn.library.add', 'Thêm'),
      async act({ series, chapter }) {
        try {
          for (const [index, item] of chapters.entries()) {
            busy = tf('dyn.library.adding', 'Đang thêm {number}/{count}…', { number: index + 1, count: chapters.length });
            render();
            const input = 'archive' in item.input ? [item.input.archive] : item.input.images;
            await addChapter(input, series || item.series || item.label, chapter || item.label);
          }
        } finally {
          busy = '';
          await refresh();
        }
      },
    });
  }

  function showView(next: boolean): void {
    onWeb = next;
    problem = '';
    render();
    if (onWeb && (!web.started || web.words !== search.value.trim())) void web.search(search.value);
    search.focus();
  }

  document.addEventListener('librarychange', () => {
    if (isLibraryShown() === !root.dataset.shown) {
      root.dataset.shown = isLibraryShown() ? 'true' : '';
      if (isLibraryShown()) void refresh();
    }
  });
  maybeById('welcome-library-btn')?.addEventListener('click', () => showLibrary({ focusTab: true }));
  here.addEventListener('click', () => showView(false));
  online.addEventListener('click', () => showView(true));
  findOnline.addEventListener('click', () => showView(true));
  back.addEventListener('click', () => {
    if (onWeb) web.back();
    else {
      shown = undefined;
      picked.clear();
      render();
    }
    search.focus();
  });
  search.addEventListener('input', () => { if (!onWeb) render(); });
  search.addEventListener('keydown', event => {
    if (onWeb && event.key === 'Enter' && !event.isComposing) void web.search(search.value);
  });
  // The cross in the field.
  search.addEventListener('search', () => { if (onWeb && !search.value && web.words) void web.search(''); });
  filter.addEventListener('change', render);
  sort.addEventListener('change', render);
  source.addEventListener('change', () => {
    web.only = source.value;
    void web.search(search.value);
  });
  add.addEventListener('click', () => files.click());
  addFolder.addEventListener('click', () => folders.click());
  for (const input of [files, folders]) {
    input.addEventListener('change', () => {
      const chosen = Array.from(input.files ?? [], file => ({ file, path: file.webkitRelativePath || file.name }));
      input.value = '';
      void addFiles(chosen);
    });
  }
  addSource.addEventListener('click', () => web.askSource());
  addLink.addEventListener('click', () => web.askLink());
  explore.addEventListener('click', () => {
    const chapter = current()?.chapters[0];
    if (!chapter) return;
    // The folder of the series, which is not named for a file that lies loose in the library.
    showInExplorer(chapter.path.includes('/') ? chapter.path.split('/')[0] : chapter.path).catch(error => {
      problem = messageOf(error);
      render();
    });
  });
  choose.addEventListener('click', () => void chooseFolder());
  root.addEventListener('dragover', event => {
    if (!event.dataTransfer?.types.includes('Files')) return;
    event.preventDefault();
    root.classList.add('dragover');
  });
  root.addEventListener('dragleave', event => {
    if (!root.contains(event.relatedTarget as Node | null)) root.classList.remove('dragover');
  });
  root.addEventListener('drop', event => {
    event.preventDefault();
    root.classList.remove('dragover');
    if (!event.dataTransfer) return;
    onWeb = false;
    droppedFiles(event.dataTransfer.items).then(addFiles).catch(error => {
      problem = messageOf(error);
      render();
    });
  });
  pick.addEventListener('click', () => {
    if (onWeb) return web.pickAll('');
    const series = current();
    if (!series) return;
    picked.clear();
    for (const chapter of wantedChapters(series)) if (!chapter.translated) picked.add(chapter.path);
    render();
  });
  batch.addEventListener('click', () => {
    if (onWeb) return web.downloadPicked();
    const series = current();
    if (!series || state.processing || busy) return;
    const chapters = series.chapters.filter(chapter => picked.has(chapter.path));
    picked.clear();
    render();
    addToBatch(chapters.map(({ name, path, pages }) => ({
      label: `${series.name} ${name.replaceAll('/', ' ')}`,
      path,
      pageCount: pages ?? 0,
      // Read when its turn comes, so a long queue does not fill the memory.
      input: { load: async () => {
        const input = await chapterFiles(path);
        return pages === null ? { archive: input[0] } : { images: input };
      } },
      saved: () => void setMark(path, true),
    })));
  });
  onStudioExported(() => {
    if (opened && state.files === opened.files) void setMark(opened.path, true);
  });
  onStudioProcessingChange(() => { if (isLibraryShown()) render(); });
  onUiLanguageChange(render);
  render();
}
