import { maybeById } from './types/dom.js';

/** What Studio does with its canvas when Read is switched on or off. */
interface StudioReading {
  changed(reading: boolean): void;
}

let studioReading = false;
let library = false;
let studio: StudioReading | undefined;

export function connectStudioReading(next: StudioReading): void {
  studio = next;
}

/** The bookshelf is shown in place of the pages. */
export function isLibraryShown(): boolean {
  return library;
}

/** Shows the bookshelf. Whatever turns to Read or Edit leaves it again. */
export function showLibrary({ focusTab = false }: { focusTab?: boolean } = {}): void {
  library = true;
  syncTabs();
  if (focusTab) maybeById('mode-library-tab')?.focus?.();
}

/** Read is pressed: the page alone, or the open-file panel, without the editing panels. */
export function isStudioReading(): boolean {
  return studioReading;
}

export function setStudioReading(reading: boolean, { focusTab = false }: { focusTab?: boolean } = {}): void {
  const changed = reading !== studioReading;
  studioReading = reading;
  library = false;
  syncTabs();
  if (focusTab) maybeById(reading ? 'mode-read-tab' : 'mode-edit-tab')?.focus?.();
  if (!changed) return;
  studio?.changed(reading);
}

function syncTabs(): void {
  for (const [id, selected] of [
    ['mode-read-tab', studioReading && !library], ['mode-edit-tab', !studioReading && !library], ['mode-library-tab', library],
  ] as const) {
    const tab = maybeById(id);
    if (!tab) continue;
    tab.setAttribute('aria-selected', String(selected));
    tab.tabIndex = selected ? 0 : -1;
  }
  // The classes belong to the pages, which are hidden behind the bookshelf.
  document.body?.classList?.toggle?.('is-studio-reading', studioReading && !library);
  for (const [id, hidden] of [['workspace', library], ['library', !library]] as const) {
    const panel = maybeById(id);
    if (panel) panel.hidden = hidden;
  }
  document.dispatchEvent?.(new Event('librarychange'));
}

export function setupAppMode(): void {
  setStudioReading(false);
  const readTab = maybeById('mode-read-tab');
  const editTab = maybeById('mode-edit-tab');
  const libraryTab = maybeById('mode-library-tab');
  readTab?.addEventListener('click', () => setStudioReading(true));
  editTab?.addEventListener('click', () => setStudioReading(false));
  libraryTab?.addEventListener('click', () => showLibrary());
  const show = [
    () => setStudioReading(true, { focusTab: true }), () => setStudioReading(false, { focusTab: true }), () => showLibrary({ focusTab: true }),
  ];
  for (const [index, tab] of [readTab, editTab, libraryTab].entries()) {
    tab?.addEventListener('keydown', (event: KeyboardEvent) => {
      if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) return;
      event.preventDefault();
      const step = event.key === 'ArrowRight' ? 1 : -1;
      show[event.key === 'Home' ? 0 : event.key === 'End' ? 2 : (index + step + 3) % 3]();
    });
  }
  maybeById('brand-home')?.addEventListener('click', event => {
    event.preventDefault?.();
    setStudioReading(false);
  });
}
