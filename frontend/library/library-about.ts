import { getUiLanguage, t, tf } from '../i18n.js';
import { maybeById } from '../types/dom.js';
import { make, messageOf } from './dialog.js';
import { findTitles, tellTitle, type WebTitle, type WebTitleAbout } from './library-client.js';

const languageName = (code: string): string => {
  try {
    return new Intl.DisplayNames([getUiLanguage()], { type: 'language' }).of(code) ?? code;
  } catch {
    return code;
  }
};

/** Opens in the user's browser. */
const outside = (address: string, ...inside: Array<Node | string>): HTMLAnchorElement =>
  make('a', { href: address, target: '_blank', rel: 'noopener noreferrer' }, ...inside);

/** Every site there is, in the user's browser. The app does not see what Google finds. */
const onGoogle = (words: string, label: string): HTMLAnchorElement => {
  const link = outside(`https://www.google.com/search?${new URLSearchParams({ q: words })}`, label);
  link.className = 'btn btn-secondary';
  return link;
};

/** Languages the companion reads. */
const readable = (language: string): boolean => /^(ja|ko|zh|en)\b/.test(language);

/** Tells about comics and leads to where their publishers show them. Nothing is downloaded here. */
export function createLibraryAbout(changed: () => void) {
  let words = '';
  let found: WebTitle[] | undefined;
  let problem = '';
  let shown: { title: WebTitle; about?: WebTitleAbout; problem?: string } | undefined;
  /** The language of the chapters listed. */
  let language = '';
  let turn = 0;

  async function search(next: string): Promise<void> {
    const mine = ++turn;
    words = next;
    found = shown = undefined;
    problem = '';
    if (!words) return;
    try {
      const titles = await findTitles(words);
      if (mine === turn) found = titles;
    } catch (error) {
      if (mine === turn) problem = messageOf(error);
    }
    if (mine === turn) changed();
  }

  async function open(title: WebTitle): Promise<void> {
    const mine = ++turn;
    const at: NonNullable<typeof shown> = shown = { title };
    changed();
    try {
      at.about = await tellTitle(title.id, getUiLanguage());
      const languages = at.about.chapters.map(chapter => chapter.language);
      language = [getUiLanguage(), 'en', languages[0]].find(code => code && languages.includes(code)) ?? '';
    } catch (error) {
      at.problem = messageOf(error);
    }
    if (mine === turn) changed();
  }

  function facts(title: WebTitle): string {
    const status = {
      ongoing: t('dyn.library.ongoing', 'Đang ra'), completed: t('dyn.library.completed', 'Đã hoàn thành'),
      hiatus: t('dyn.library.hiatus', 'Tạm ngưng'), cancelled: t('dyn.library.cancelled', 'Đã dừng'),
    }[title.status];
    return [
      title.original, title.authors.join(', '), title.genres.join(', '), title.year, status,
      title.chapters && tf('dyn.library.count', '{count} chương', { count: title.chapters }),
    ].filter(Boolean).join(' · ');
  }

  function results(): HTMLElement {
    const heading = make('div', { className: 'studio-library-bar' }, make('h3', { textContent: t('dyn.library.about', 'Giới thiệu truyện') }),
      make('small', {}, tf('dyn.library.factsFrom', 'Thông tin từ {source}', { source: 'MangaDex, AniList' })),
      onGoogle(`${words} chapter`, t('dyn.library.google', 'Tìm trên Google')));
    const body = problem ? make('p', { textContent: problem })
      : !found ? make('p', { textContent: t('dyn.library.searching', 'Đang tìm…') })
        : !found.length ? make('p', { textContent: t('dyn.library.noMatch', 'Không có kết quả.') })
          : make('ul', { className: 'studio-library-list' }, ...found.map(title => {
            const press = make('button', { type: 'button', className: 'studio-library-title' },
              make('strong', { textContent: title.title }), make('small', { textContent: facts(title) }));
            press.dataset.key = `title ${title.id}`;
            press.addEventListener('click', () => void open(title));
            return make('li', {}, press);
          }));
    return make('section', { className: 'studio-library-titles' }, heading, body);
  }

  /** Opens the page in the user's browser and has the companion translate it there. */
  function readAndTranslate(address: string, code: string): HTMLButtonElement {
    const press = make('button', { type: 'button', className: 'btn btn-primary', textContent: t('dyn.library.readTranslated', 'Đọc và dịch') });
    press.addEventListener('click', async () => {
      press.disabled = true;
      try {
        const { readWithCompanion } = await import('../companion/companion.js');
        await readWithCompanion(address, code);
      } catch (error) {
        console.warn('Reading with the companion:', error);
        alert(t('dyn.library.readFailed', 'Chưa mở được. Nếu Đồng hành đang quét một chương, hãy kết thúc rồi thử lại.'));
      } finally {
        press.disabled = false;
      }
    });
    return press;
  }

  /** Reading on the publisher's own site goes well with the companion, which translates on the screen. */
  function companionHint({ places }: WebTitleAbout): HTMLElement {
    // The language it was written in comes first.
    const original = places.find(place => place.kind === 'read' && readable(place.language));
    if (original) {
      const read = readAndTranslate(original.url, original.language);
      read.id = 'studio-library-read';
      return make('div', { className: 'studio-library-bar studio-library-hint' }, make('p', {
        textContent: tf('dyn.library.readHint', 'Mở bản gốc ở {site} bằng trình duyệt của bạn. Chọn chương ở đó, Đồng hành dịch chữ ngay trên trang.', { site: original.site }),
      }), read);
    }
    const call = maybeById<HTMLButtonElement>('window-translate');
    const hint = make('div', { className: 'studio-library-bar studio-library-hint' }, make('p', {
      textContent: t('dyn.library.companionHint', 'Mở trang chính thức rồi bật Đồng hành: app dịch chữ ngay trên cửa sổ bạn đang đọc.'),
    }));
    if (call && !call.hidden) {
      const start = make('button', { type: 'button', className: 'btn btn-primary', id: 'studio-library-companion', textContent: t('dyn.library.companion', 'Bật Đồng hành') });
      start.addEventListener('click', () => call.click());
      hint.append(start);
    }
    return hint;
  }

  function details(): HTMLElement[] {
    const { title, about, problem: wrong } = shown!;
    const parts: HTMLElement[] = [make('p', { textContent: facts(about?.title ?? title) })];
    if (!about) return [...parts, make('p', { textContent: wrong ?? t('dyn.library.searching', 'Đang tìm…') })];
    if (about.summary) {
      parts.push(make('p', { className: 'studio-library-summary' }, `${about.summary.text} `,
        outside(about.summary.url, 'Wikipedia'), ', ', outside('https://creativecommons.org/licenses/by-sa/4.0/', 'CC BY-SA 4.0')));
    }
    const reads = about.places.filter(place => place.kind === 'read');
    const others = about.places.filter(place => place.kind !== 'read');
    const named = (place: WebTitleAbout['places'][number]) => [place.language && languageName(place.language), place.site].filter(Boolean).join(' · ');
    if (reads.length) {
      parts.push(make('h3', { textContent: t('dyn.library.haveChapters', 'Trang có chương để đọc') }));
      parts.push(make('div', { className: 'studio-library-places' }, ...reads.map(place => {
        const link = outside(place.url, named(place));
        link.className = 'btn btn-secondary';
        return link;
      })));
    } else if (!about.chapters.length) {
      parts.push(make('p', { textContent: t('dyn.library.noOfficial', 'Chưa tìm thấy trang chính thức có chương để đọc.') }));
    }
    parts.push(companionHint(about));
    const { title: name, original } = about.title;
    parts.push(make('div', { className: 'studio-library-bar studio-library-google' },
      onGoogle(`${name} chapter`, t('dyn.library.google', 'Tìm trên Google')),
      ...(original ? [onGoogle(original, t('dyn.library.googleOriginal', 'Tìm tên gốc trên Google'))] : []),
      make('small', { textContent: t('dyn.library.googleNote', 'Google hiện mọi trang nó biết, app không kiểm tra các trang đó.') })));
    if (others.length) {
      const kinds = { volumes: t('dyn.library.volumes', 'Mua tập'), about: t('dyn.library.telling', 'Giới thiệu') };
      parts.push(make('p', { className: 'studio-library-others' }, make('small', {},
        `${t('dyn.library.withoutChapters', 'Trang không có chương:')} `,
        ...others.flatMap((place, i) => [i ? ', ' : '', outside(place.url, `${place.site} (${kinds[place.kind as keyof typeof kinds]})`)]))));
    }
    if (!about.chapters.length) {
      if (reads.length) parts.push(make('p', { textContent: t('dyn.library.noChapters', 'Chưa có link tới từng chương. Hãy chọn chương trên trang chính thức.') }));
      return parts;
    }
    const select = make('select', { id: 'studio-library-language' }, ...[...new Set(about.chapters.map(chapter => chapter.language))]
      .map(code => make('option', { value: code, textContent: languageName(code) })));
    select.setAttribute('aria-label', t('dyn.library.language', 'Ngôn ngữ'));
    select.value = language;
    select.addEventListener('change', () => { language = select.value; changed(); });
    const chapters = about.chapters.filter(chapter => chapter.language === language);
    parts.push(make('div', { className: 'studio-library-bar' }, make('h3', {
      textContent: tf('dyn.library.officialChapters', '{count} chương trên trang chính thức', { count: chapters.length }),
    }), select));
    parts.push(make('ol', { className: 'studio-library-list' }, ...chapters.map(chapter => {
      const name = chapter.number === null ? chapter.title
        : [tf('dyn.library.chapterNumber', 'Chương {number}', { number: chapter.number }), chapter.title].filter(Boolean).join(': ');
      const link = outside(chapter.url, t('dyn.library.readThere', 'Đọc ở trang chính thức'));
      link.className = 'btn btn-secondary';
      return make('li', {}, make('label', {}, make('span', { textContent: name }), make('small', { textContent: chapter.site })), ...(readable(chapter.language) ? [readAndTranslate(chapter.url, chapter.language)] : []), link);
    })));
    parts.push(make('p', {}, make('small', {
      textContent: t('dyn.library.linkNote', 'Link từ MangaDex và AniList, chỉ hiện trang chính thức. Có chương phải trả phí hoặc không mở được ở một số nước.'),
    })));
    return parts;
  }

  return {
    search,
    /** Leads back to the results. */
    back(): void {
      turn++;
      shown = undefined;
      changed();
    },
    get title(): string | undefined { return shown?.title.title; },
    render: (): HTMLElement[] => shown ? details() : words ? [results()] : [],
  };
}
