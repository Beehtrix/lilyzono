import { type LocalTranslationMode, type SourceLanguage } from '../types/domain.js';

const NAMES: Partial<Record<LocalTranslationMode, string>> = {
  jvr: 'JVR 7',
  'jvr-lite': 'JVR 7 Lite',
  'jvr-9-quality': 'JVR 9 Quality',
  'hy-mt3': 'Hy-MT3',
  'hy-mt3-vi': 'Hy-MT3',
};

/** Stops before anything is loaded when an on-device translator does not know the language of the page. */
export function refuseLanguage(model: LocalTranslationMode, sourceLang: SourceLanguage): void {
  const name = NAMES[model];
  if (!name || sourceLang === 'ja' || sourceLang === 'auto') return;
  // The second half of this translator, English to Vietnamese, does it alone.
  if (model === 'hy-mt3-vi' && sourceLang === 'en') return;
  throw new Error(
    `${name} chỉ hỗ trợ truyện tiếng Nhật (Manga). Với truyện Hàn, Trung hoặc Anh, hãy chọn Google Dịch, API Key hoặc Index-Translate 9B.`,
  );
}
