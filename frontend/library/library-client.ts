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

async function call(action: string, query: Record<string, string> = {}): Promise<Response> {
  let response: Response;
  try {
    response = await fetch(`${LIBRARY_ORIGIN}/${action}?${new URLSearchParams(query)}`, { method: 'POST' });
  } catch {
    throw new Error(t('dyn.library.noApp', 'Tủ truyện chỉ dùng được trong app Lilyzono cho Windows.'));
  }
  if (!response.ok) throw new Error(tf('dyn.library.failed', 'Không đọc được: {reason}', { reason: await response.text() }));
  return response;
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
