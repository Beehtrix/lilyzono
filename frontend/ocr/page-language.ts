import { editorCore, requireEditorCore } from '../core/wasm.js';
import { type DetectedLayoutEntry, type OcrEvidenceRead, type ProgressCallback, type SourceLanguage } from '../types/domain.js';
import { wasmF64, wasmU8 } from '../types/wasm.js';
import { readLines } from './line-ocr.js';
import { type beginReading } from './manga-ocr.js';
import { englishPage, hasSourceScript, japanesePage, likelyLanguage, type PageLanguage, readableEnglish } from './source-scripts.js';

type Region = Pick<DetectedLayoutEntry, 'kind' | 'source'>;
/** Reads the regions with these numbers with the reader for a language. */
export type ReadIn = (language: PageLanguage, regions: readonly number[]) => Promise<OcrEvidenceRead[]>;

/** Of the page before. A chapter is in one language, so its reader goes first. */
let previous: PageLanguage | undefined;

/** Whether the next page is read with the reader for Japanese first. */
export const expectsJapanese = (): boolean => previous !== 'en' && previous !== 'ko';

/** Regions to read first when the language is unknown. */
function languageSample(regions: readonly Region[]): number[] {
  const core = requireEditorCore();
  const ptr = core.ocr_sample_input(regions.length);
  const input = wasmF64(core, ptr, regions.length * 2);
  regions.forEach(({ kind, source }, i) => {
    input.set([kind === 'dialogue' ? 1 : 0, (source.right - source.left) * (source.bottom - source.top)], i * 2);
  });
  return Array.from(wasmF64(core, ptr, core.ocr_language_sample()));
}

function isKorean({ text, confidence }: OcrEvidenceRead): boolean {
  const core = requireEditorCore();
  const bytes = new TextEncoder().encode(text);
  wasmU8(core, core.ocr_text_input(bytes.length), bytes.length).set(bytes);
  return Boolean(core.ocr_is_korean(confidence));
}

/**
 * The language of a page, for the source language Auto. A Japanese page is read as if Japanese had been chosen.
 * The readers for Korean and Chinese are downloaded, so they come last.
 */
export async function findPageLanguage(regions: readonly Region[], read: ReadIn): Promise<PageLanguage> {
  if (!regions.length) return previous ?? 'ja';
  const all = regions.map((_, i) => i);
  const dialogue = all.filter(i => regions[i].kind === 'dialogue');
  const sample = languageSample(regions);
  const tell = {
    en: async () => englishPage(await read('en', sample)),
    ko: async () => (await read('ko', sample)).some(isKorean),
  };
  const first = previous === 'en' || previous === 'ko' ? previous : undefined;
  if (first && await tell[first]()) return first;
  const reads = await read('ja', dialogue.length ? dialogue : all);
  if (japanesePage(reads, previous === 'ja')) return previous = 'ja';
  if (first !== 'en' && await tell.en()) return previous = 'en';
  const likely = likelyLanguage(reads);
  // Sound effects alone do not tell the language, and are not worth a download.
  if (!dialogue.length) return likely === 'ja' ? 'ja' : previous ?? 'ja';
  if (previous === 'zh' && likely === 'zh') return 'zh';
  const korean = first !== 'ko' && await tell.ko().catch(error => {
    if (likely === 'ja') return false;
    throw error;
  });
  if (korean) return previous = 'ko';
  if (likely === 'ja' || likely === 'zh') return previous = likely;
  // Too few characters to tell Japanese from Chinese.
  return previous ?? 'ja';
}

/** A reading as the source text of a region, or nothing when it is not text in this language. */
export const sourceText = (read: OcrEvidenceRead, language: PageLanguage): string =>
  (language === 'en' ? readableEnglish(read) : hasSourceScript(read.text, language)) ? read.text : '';

/** Reads the regions of a page in its language, which Auto finds out first. */
export async function readIn(
  image: OffscreenCanvas,
  regions: readonly DetectedLayoutEntry[],
  sourceLang: SourceLanguage,
  inJapanese: () => ReturnType<typeof beginReading>,
  progress: ProgressCallback,
): Promise<{ language: PageLanguage; reads(): Promise<OcrEvidenceRead[]>; texts(): Promise<string[]> }> {
  await editorCore();
  const known = new Map<string, OcrEvidenceRead>();
  const read: ReadIn = async (language, asked) => {
    if (language === 'ja') {
      const reads = await (await inJapanese()).surest();
      return asked.map(i => reads[i]);
    }
    const missing = asked.filter(i => !known.has(language + i));
    const found = await readLines(image, missing.map(i => regions[i]), language, progress);
    missing.forEach((i, at) => known.set(language + i, found[at]));
    return asked.map(i => known.get(language + i)!);
  };
  const language = sourceLang === 'auto' ? await findPageLanguage(regions, read) : sourceLang;
  const reads = () => read(language, regions.map((_, i) => i));
  return {
    language,
    reads,
    texts: async () => language === 'ja'
      ? (await (await inJapanese()).texts()).map(text => hasSourceScript(text, 'ja') ? text : '')
      : (await reads()).map(found => sourceText(found, language)),
  };
}
