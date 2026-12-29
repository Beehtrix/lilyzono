import { env } from '@huggingface/transformers';
import { env as visionEnv } from 'onnxruntime-web';
import { type DetectedLayoutEntry, type SourceLanguage } from '../types/domain.js';
import { type JapaneseWorkerRequest, type JapaneseWorkerResponse, type WorkerScope } from '../types/worker.js';
import { reportModelDownloads } from '../models/model-fetch.js';
import { comicLayout } from '../detection/comic-layout.js';
import { expectLayout, koharuLayout } from '../detection/koharu-layout.js';
import { beginReading } from '../ocr/manga-ocr.js';
import { spokenOutsideBalloon } from '../ocr/japanese-evidence.js';
import { pageCanvas } from '../ocr/ocr-image.js';
import { expectsJapanese, readIn, sourceText } from '../ocr/page-language.js';
import { spokenEnglish } from '../ocr/source-scripts.js';
import { visionThreads } from '../models/vision-runtime.js';

const workerSelf = self as unknown as WorkerScope<JapaneseWorkerRequest, JapaneseWorkerResponse>;

env.allowLocalModels = false;
env.useWasmCache = false;
const onnxWasm = env.backends.onnx.wasm!;
onnxWasm.numThreads = visionThreads;
visionEnv.wasm.numThreads = visionThreads;
const ortVersion = env.backends.onnx.versions!.web;
// Keep both CPU runtimes on the matching binary shipped with this web build.
onnxWasm.wasmPaths = {
  mjs: new URL(`/assets/ort-wasm-simd-threaded.mjs?v=${ortVersion}`, workerSelf.location.origin).href,
  wasm: new URL(`/assets/ort-wasm-simd-threaded.wasm?v=${ortVersion}`, workerSelf.location.origin).href,
};
visionEnv.wasm.wasmPaths = onnxWasm.wasmPaths;

const progress = (message: string): void => workerSelf.postMessage({ progress: message });
// LaMa can go on downloading after the work that asked for it; that says nothing on the page.
let working = 0;
reportModelDownloads(message => { if (working) progress(message); });

async function readPage(
  blob: Blob,
  recognize = true,
  rtl = true,
  reviewStartedAt?: number,
  sfxMode: 'keep' | 'remove' = 'remove',
  sourceLang: SourceLanguage = 'ja',
  detector: 'highres' | 'legacy' = 'highres',
  cpuOnly = false,
  picture?: string,
): Promise<DetectedLayoutEntry[]> {
  const legacy = detector === 'legacy' ? await pageCanvas(blob) : undefined;
  // This detector gives lines without a balloon the label of sound effects.
  const speech = legacy && recognize && sfxMode === 'keep' && sourceLang !== 'ko' && sourceLang !== 'zh';
  const japaneseFirst = sourceLang === 'ja' || (sourceLang === 'auto' && expectsJapanese());
  let reading: ReturnType<typeof beginReading> | undefined;
  const layout = legacy
    ? await comicLayout(legacy, rtl, progress, reviewStartedAt, speech ? 'speech' : sfxMode, cpuOnly, picture,
      recognize && japaneseFirst ? async regions => { await (reading = beginReading(legacy, regions, progress, cpuOnly)); } : undefined)
    : (await koharuLayout(blob, rtl, progress, cpuOnly)).filter(entry => sfxMode !== 'keep' || entry.label !== 1);
  if (!recognize) return layout;
  const image = legacy ?? await pageCanvas(blob);
  const { language, reads, texts } = await readIn(image, layout, sourceLang, () => (reading ??= beginReading(image, layout, progress, cpuOnly)), progress);
  if (!speech) {
    const found = await texts();
    return layout.map((entry, i) => ({ ...entry, ja: found[i] }));
  }
  const spoken = language === 'ja' ? spokenOutsideBalloon : language === 'en' ? spokenEnglish : () => false;
  const found = await reads();
  return layout.flatMap((entry, i) => entry.kind === 'dialogue' || spoken(found[i])
    ? [{ ...entry, kind: 'dialogue' as const, ja: sourceText(found[i], language) }] : []);
}

workerSelf.onmessage = async ({ data }) => {
  working++;
  try {
    let result: unknown;
    if (data.type === 'scene-mask') {
      const { paintSceneMask } = await import('./scene-worker.js');
      result = await paintSceneMask(data.input);
    } else if (data.type === 'scene-ocr') {
      const { recognizeSceneBlocks } = await import('./scene-worker.js');
      result = await recognizeSceneBlocks(data.input, progress);
    } else if (data.type === 'scene-detect' || data.type === 'scene-inpaint') {
      const { detectSceneBlocks, inpaintSceneBlocks } = await import('./scene-worker.js');
      result = await (data.type === 'scene-detect' ? detectSceneBlocks : inpaintSceneBlocks)(data.input, progress, onnxWasm.wasmPaths);
    } else if (data.type === 'clean') {
      const { cleanPage } = await import('../cleanup/cleanup.js');
      result = await cleanPage(data.input, progress, onnxWasm.wasmPaths);
    } else if (data.type === 'detect-mask') {
      const { detectMask } = await import('../cleanup/cleanup.js');
      result = await detectMask(data.input, progress, onnxWasm.wasmPaths);
    } else if (data.type === 'inpaint-mask') {
      const { inpaintMask } = await import('../cleanup/cleanup.js');
      result = await inpaintMask(data.input, progress, onnxWasm.wasmPaths);
    } else if (data.type === 'expect-layout') {
      expectLayout(data.input);
    } else if (data.type === 'ocr-layout') {
      result = await readPage(data.input);
    } else if (data.type === 'layout') {
      if (data.input.prepareCleanup) {
        const { cpuOnly } = data.input;
        void import('../cleanup/cleanup.js').then(({ prepareLaMaForCleanup }) => prepareLaMaForCleanup(cpuOnly)).catch(() => {});
      }
      result = await readPage(
        data.input.image,
        data.input.recognize,
        data.input.rtl,
        data.input.reviewStartedAt,
        data.input.sfxMode,
        data.input.sourceLang,
        data.input.detector,
        data.input.cpuOnly,
        data.input.picture,
      );
    } else if (data.type === 'ocr-regions') {
      const { image: page, regions, sourceLang = 'ja' } = data.input;
      const image = await pageCanvas(page);
      let reading: ReturnType<typeof beginReading> | undefined;
      result = await (await readIn(image, regions, sourceLang, () => (reading ??= beginReading(image, regions, progress)), progress)).texts();
    } else {
      throw new Error('Chế độ xử lý ảnh không hợp lệ.');
    }
    workerSelf.postMessage({ result });
  } catch (error) {
    console.warn('Lilyzono image processing:', error);
    const message = error instanceof Error ? error.message : '';
    workerSelf.postMessage({
      error: /expected magic word|no available backend found/i.test(message)
        ? `Lỗi khởi tạo bộ xử lý ảnh/OCR của Lilyzono. Hãy tải lại trang. ${message}`
        : message || 'Không xử lý được ảnh. Hãy thử lại trang này.',
    });
  } finally {
    working--;
  }
};
