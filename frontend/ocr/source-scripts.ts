import { requireEditorCore } from '../core/wasm.js';
import { type OcrEvidenceRead, type SourceLanguage } from '../types/domain.js';
import { wasmU8 } from '../types/wasm.js';
import { loadReads } from './japanese-evidence.js';

/** The language a page turns out to be in, when the user leaves it to the app. */
export type PageLanguage = Exclude<SourceLanguage, 'auto'>;

/** By the numbers of `SourceLang` in crates/pipeline. */
const LANGUAGES: readonly SourceLanguage[] = ['ja', 'ko', 'zh', 'auto', 'en'];
export const languageCode = (language: SourceLanguage): number => LANGUAGES.indexOf(language);

/** Whether a text has a character of the language's script. */
export function hasSourceScript(text: string, sourceLang: SourceLanguage = 'ja'): boolean {
  const core = requireEditorCore();
  const bytes = new TextEncoder().encode(text);
  wasmU8(core, core.ocr_text_input(bytes.length), bytes.length).set(bytes);
  return Boolean(core.ocr_has_script(languageCode(sourceLang)));
}

const sure = (texts: readonly string[]): OcrEvidenceRead[] => texts.map(text => ({ text, confidence: 1 }));

/** The language chosen for a page, or for Auto the one its lines are in. It stays Auto when they do not tell. */
export function languageOfPage(sourceLang: SourceLanguage | undefined, entries: ReadonlyArray<{ ja?: string }>): SourceLanguage {
  if (sourceLang !== 'auto') return sourceLang ?? 'ja';
  const core = loadReads(requireEditorCore(), sure(entries.map(entry => entry.ja ?? '')));
  return LANGUAGES[core.language_of_lines()] ?? 'auto';
}

/** The language a page seems to be in from what the reader for Japanese made of it, or Auto when that does not tell. */
export function likelyLanguage(reads: readonly OcrEvidenceRead[]): SourceLanguage {
  return LANGUAGES[loadReads(requireEditorCore(), reads).language_of_japanese_reads()] ?? 'auto';
}

/** The lines of a region as one text. */
export function joinTextLines(lines: readonly string[], language: SourceLanguage): string {
  const core = loadReads(requireEditorCore(), sure(lines));
  const length = core.join_text_lines(languageCode(language));
  return new TextDecoder('utf-8', { ignoreBOM: true }).decode(wasmU8(core, core.ocr_text_output(), length));
}

/** Whether these balloons, read with the reader for Japanese, are on a Japanese page. */
export function japanesePage(reads: readonly OcrEvidenceRead[], afterJapanese: boolean): boolean {
  return Boolean(loadReads(requireEditorCore(), reads).japanese_page(afterJapanese));
}

/** Whether these regions, read with the reader for English, are on a page in English. */
export function englishPage(reads: readonly OcrEvidenceRead[]): boolean {
  return Boolean(loadReads(requireEditorCore(), reads).english_page());
}

/** Whether a region of an English page holds English to translate. */
export function readableEnglish(read: OcrEvidenceRead): boolean {
  return Boolean(loadReads(requireEditorCore(), [read]).readable_english());
}

/** Whether a line of an English region is a stroke of the drawing read as a letter. */
export function strayEnglishLine(read: OcrEvidenceRead): boolean {
  return Boolean(loadReads(requireEditorCore(), [read]).stray_english_line());
}

/** Whether English outside a balloon is a line someone says or thinks rather than a sound effect. */
export function spokenEnglish(read: OcrEvidenceRead): boolean {
  return Boolean(loadReads(requireEditorCore(), [read]).spoken_english());
}
