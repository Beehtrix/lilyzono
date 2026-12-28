// The comics in the folder the user chose. The Windows app reads it
// (desktop/src/library.rs): a page cannot look into folders by itself.
import { t, tf } from '../i18n.js';

export const LIBRARY_ORIGIN = 'https://lilyzono-library.localhost';

export interface LibraryChapter {
  name: string;
  path: string;
  /** null for a CBZ, ZIP or PDF: its pages are counted when it is opened. */
  pages: number | null;
  translated: boolean;
  /** When it came on the shelf, in seconds. */
  added: number;
}

export interface LibrarySeries {
  name: string;
  cover: string | null;
  chapters: LibraryChapter[];
}

export interface Library {
  /** null until the user has chosen one. */
  folder: string | null;
  series?: LibrarySeries[];
  /** Folders Windows did not let the app read. */
  unreadable?: number;
  tooMany?: boolean;
  /** Why the folder cannot be read, such as a disk that is not plugged in. */
  problem?: string;
}

/** A comic site on the web: Pepper&Carrot, or an OPDS catalog the user added. */
export interface LibrarySource {
  id: string;
  name: string;
  /** Only of a catalog the user added. */
  url?: string;
}

/** A series to open, a chapter to download, or both. */
export interface WebEntry {
  title: string;
  author: string;
  cover: string | null;
  /** How many chapters, when the source says so. */
  count: number | null;
  open: string | null;
  get: string | null;
  /** Only in a format the app does not open. */
  unsupported: boolean;
  /** Where it is on the shelf, once downloaded. */
  path: string | null;
}

export interface WebFeed {
  title: string;
  entries: WebEntry[];
  next: string | null;
  total: number | null;
}

export interface WebTitle {
  id: string;
  title: string;
  /** The one it was written in. */
  language: string;
  /** Its name in that language. */
  original: string;
  authors: string[];
  genres: string[];
  status: string;
  year: number | null;
  /** How many there are, once it is over. */
  chapters: string | null;
}

export interface WebTitleAbout {
  title: WebTitle;
  summary: { text: string; url: string } | null;
  /** Official sites: with chapters, selling volumes, or only telling about it. */
  places: Array<{ kind: 'read' | 'volumes' | 'about'; language: string; site: string; url: string }>;
  chapters: Array<{ number: string | null; title: string; language: string; site: string; url: string }>;
}

interface Problem {
  problem: string;
  detail: string;
}

export interface LibraryDownload {
  id: number;
  source: string;
  get: string;
  series: string;
  chapter: string;
  state: 'waiting' | 'running' | 'done' | 'failed' | 'cancelled';
  received: number;
  total: number;
  problem: Problem | null;
  path: string | null;
}

export function problemText({ problem, detail }: Problem): string {
  switch (problem) {
    case 'address': return t('dyn.library.badAddress', 'Địa chỉ này không dùng được. Hãy dán cả địa chỉ, bắt đầu bằng https://.');
    case 'login': return t('dyn.library.badLogin', 'Máy chủ đòi đăng nhập, hoặc tên và mật khẩu chưa đúng.');
    case 'gone': return t('dyn.library.webGone', 'Không còn ở địa chỉ này.');
    case 'server': return tf('dyn.library.badServer', 'Máy chủ báo lỗi {code}.', { code: detail });
    case 'network': return tf('dyn.library.noNetwork', 'Không nối được tới máy chủ: {reason}', { reason: detail });
    case 'page': return t('dyn.library.webPage', 'Đây là một trang web, không phải tệp truyện hay danh mục OPDS. App không lấy ảnh từ trang web.');
    case 'feed': return t('dyn.library.badFeed', 'Địa chỉ này không phải danh mục OPDS.');
    case 'search': return t('dyn.library.noSearch', 'Nguồn này không có chức năng tìm.');
    case 'format': return t('dyn.library.badFormat', 'Không có trang truyện nào trong tệp này.');
    case 'rar': return t('dyn.library.rar', 'App chưa mở được CBR và RAR. Hãy đổi sang CBZ.');
    case 'large': return t('dyn.library.large', 'Tệp lớn hơn 384 MB.');
    case 'name': return t('dyn.library.badName', 'Windows không nhận tên này. Hãy đặt tên khác.');
    case 'disk': return tf('dyn.library.disk', 'Không ghi được vào thư mục truyện: {reason}', { reason: detail });
    default: return tf('dyn.library.failed', 'Không đọc được: {reason}', { reason: detail || problem });
  }
}

async function call(action: string, query: Record<string, string> = {}, body?: BodyInit): Promise<Response> {
  let response: Response;
  try {
    response = await fetch(`${LIBRARY_ORIGIN}/${action}?${new URLSearchParams(query)}`, { method: 'POST', body });
  } catch {
    throw new Error(t('dyn.library.noApp', 'Tủ truyện chỉ dùng được trong app Lilyzono cho Windows.'));
  }
  if (!response.ok) throw new Error(tf('dyn.library.failed', 'Không đọc được: {reason}', { reason: await response.text() }));
  return response;
}

/** Like `call`, for what can go wrong in a way the app knows. */
async function ask<T>(action: string, query: Record<string, string> = {}, body?: BodyInit): Promise<T> {
  const reply = await (await call(action, query, body)).json() as T | Problem | null;
  if (reply && typeof reply === 'object' && 'problem' in reply && typeof reply.problem === 'string') throw new Error(problemText(reply));
  return reply as T;
}

const byName = new Intl.Collator('vi', { numeric: true, sensitivity: 'base' });

export async function readLibrary(): Promise<Library> {
  const library = await (await call('list')).json() as Library;
  library.series?.sort((a, b) => byName.compare(a.name, b.name));
  for (const { chapters } of library.series ?? []) chapters.sort((a, b) => byName.compare(a.name, b.name));
  return library;
}

/** Opens the Windows dialog. False when no folder was chosen. */
export async function chooseLibrary(): Promise<boolean> {
  return (await (await call('choose')).json() as { chosen: boolean }).chosen;
}

export async function markTranslated(path: string, translated: boolean): Promise<void> {
  await call('mark', { path, ...(translated && { translated: '1' }) });
}

/** The pages of a chapter in reading order, or its one CBZ, ZIP or PDF. */
export async function chapterFiles(path: string): Promise<File[]> {
  const files: File[] = [];
  for (const file of await (await call('files', { path })).json() as string[]) {
    const blob = await (await call('file', { path: file })).blob();
    files.push(new File([blob], file.split('/').at(-1)!, { type: blob.type }));
  }
  if (!files.length) throw new Error(tf('dyn.library.failed', 'Không đọc được: {reason}', { reason: path }));
  return files;
}

export const coverUrl = (path: string): string => `${LIBRARY_ORIGIN}/cover?${new URLSearchParams({ path })}`;

const fold = (text: string): string =>
  text.normalize('NFD').replace(/[\u0300-\u036f]/g, '').toLowerCase().replace(/đ/g, 'd');

/** The chapters with every word of the search in the name of the series or their own. Accents do not matter. */
export function findChapters(series: LibrarySeries, search: string): LibraryChapter[] {
  const words = fold(search).split(/\s+/).filter(Boolean);
  return series.chapters.filter(chapter => {
    const name = fold(`${series.name} ${chapter.name}`);
    return words.every(word => name.includes(word));
  });
}

/** Shows a series or chapter in Explorer. */
export async function showInExplorer(path: string): Promise<void> {
  await call('show', { path });
}

/** A CBZ, ZIP or PDF can be large, so files go over in parts. */
const PART = 8 * 1024 * 1024;

/** Copies a chapter to the shelf: its pages in reading order, or its one CBZ, ZIP or PDF. Nothing is left of one that fails. */
export async function addChapter(files: readonly File[], series: string, chapter: string): Promise<string> {
  const add = String((await ask<{ add: number }>('add')).add);
  try {
    const pages = !/\.(?:cbz|zip|pdf)$/i.test(files[0]?.name ?? '');
    for (const [index, file] of files.entries()) {
      const query = { add, ...(pages && { page: String(index + 1), type: file.name.split('.').at(-1)! }) };
      for (let offset = 0; offset < file.size; offset += PART) {
        await ask('part', query, await file.slice(offset, offset + PART).arrayBuffer());
      }
    }
    return (await ask<{ path: string }>('keep', { add, series, chapter })).path;
  } catch (error) {
    // The reason of the failure is the one to tell.
    await call('drop', { add }).catch(() => {});
    throw error;
  }
}

export const readSources = (): Promise<LibrarySource[]> => ask('sources');

/** Asks the catalog before it is added. */
export async function addSource(url: string, user: string, password: string): Promise<string> {
  return (await ask<{ id: string }>('source', {}, JSON.stringify({ url, user, password }))).id;
}

export async function removeSource(source: string): Promise<void> {
  await call('unsource', { source });
}

/** What a source starts with, what is at `open` in it, or what it finds. */
export const browse = (source: string, at: { open?: string; search?: string } = {}): Promise<WebFeed> => ask('browse', { source, ...at });

/** Comics with this name, told by MangaDex. */
export const findTitles = async (search: string): Promise<WebTitle[]> => (await ask<{ titles: WebTitle[] }>('titles', { search })).titles;

/** What there is to know about a comic, with addresses of its publishers only. */
export const tellTitle = (id: string, language: string): Promise<WebTitleAbout> => ask('title', { id, language });

/** Without a source `get` is the address of a CBZ, ZIP or PDF. */
export async function startDownload(source: string, get: string, series: string, chapter: string): Promise<number> {
  return (await ask<{ id: number }>('download', { source, get, series, chapter })).id;
}

export const readDownloads = (): Promise<LibraryDownload[]> => ask('downloads');

/** Stops a download, or takes one that is over off the list. */
export async function cancelDownload(id: number): Promise<void> {
  await call('cancel', { id: String(id) });
}

export const pictureUrl = (source: string, url: string): string => `${LIBRARY_ORIGIN}/picture?${new URLSearchParams({ source, url })}`;

/** Whether every word is in the name. Accents do not matter. */
export function matches(name: string, search: string): boolean {
  const folded = fold(name);
  return fold(search).split(/\s+/).every(word => folded.includes(word));
}

/** The series a file most likely belongs to: "One Piece 12" is of "One Piece". */
export function seriesOf(name: string): string {
  const series = name.replace(/[\s_#-]*(?:(?:chapter|chương|chap|ch|vol(?:ume)?|tập|ep(?:isode)?|第)\.?\s*)?\d[\d.]*\s*[話话巻卷章]?\s*$/iu, '').trim();
  return series || name;
}
