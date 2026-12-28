import {
  AutoModel,
  AutoProcessor,
  AutoTokenizer,
  type PreTrainedModel,
  type PreTrainedTokenizer,
  type Processor,
  RawImage,
  Tensor,
  env,
} from '@huggingface/transformers';
import { isolatedSceneInk } from '../cleanup/automatic-mask.js';
import { pixelBox } from '../core/geometry.js';
import { sampleAround } from '../cleanup/paper-sample.js';
import { editorCore } from '../core/wasm.js';
import { requireOffscreen2d } from '../types/dom.js';
import {
  type DetectedLayoutEntry,
  type DrawMask,
  type NormalizedBox,
  type OcrEvidenceRead,
  type PixelBox,
  type ProgressCallback,
} from '../types/domain.js';
import { wasmF32 } from '../types/wasm.js';
import {
  cleanOcrText,
  darkenLightInk,
  effectFitsOcr,
  effectOnSquare,
  inkOnPaper,
  maskedOcrMargin,
  ocrCropLayout,
  outlinedOcrCrop,
  plainOcrPadding,
  type OcrCropLayout,
  type OcrPixels,
} from './ocr-crops.js';
import { whiteCanvas } from './ocr-image.js';
import { engineReadCrops, engineReads, stopEngineReads } from '../models/native-engine.js';
import { modelSaved, pinnedFetch } from '../models/pinned-fetch.js';

const OCR = 'kimchireader/manga-ocr-onnx-q8';
const OCR_REVISION = '8e15f1319f1ed70b9560a39f42340dd19ee49f92';
export const JAPANESE = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}]/u;

interface OnnxSessionLike {
  run(feeds: Record<string, unknown>): Promise<Record<string, { dims: readonly number[]; data: Float32Array; ort_tensor?: unknown }>>;
}

interface OcrPipeline {
  processor: Processor;
  tokenizer: PreTrainedTokenizer;
  encoder: OnnxSessionLike;
  decoder: OnnxSessionLike;
}

let ocr: OcrPipeline | undefined;

/** Whether the browser has downloaded its own copy before. */
const ocrSaved = (): Promise<boolean> => ocr ? Promise.resolve(true) : modelSaved(OCR);

async function loadOCR(): Promise<OcrPipeline> {
  env.fetch = pinnedFetch(OCR, OCR_REVISION, env.cacheKey);
  const files = { revision: OCR_REVISION };
  const [processor, tokenizer, model] = await Promise.all([
    AutoProcessor.from_pretrained(OCR, files),
    AutoTokenizer.from_pretrained(OCR, files),
    AutoModel.from_pretrained(OCR, { ...files, device: 'wasm', dtype: 'q8' }),
  ]);
  const sessions = (model as PreTrainedModel & { sessions: { model: OnnxSessionLike; decoder_model_merged: OnnxSessionLike } }).sessions;
  return { processor, tokenizer, encoder: sessions.model, decoder: sessions.decoder_model_merged };
}

async function recognizeCrop(image: RawImage): Promise<OcrEvidenceRead> {
  const activeOcr = ocr!;
  const { pixel_values: pixels } = (await activeOcr.processor(image.grayscale().rgb())) as {
    pixel_values: Tensor & { ort_tensor?: unknown };
  };
  const { last_hidden_state: encoded } = await activeOcr.encoder.run({ pixel_values: pixels.ort_tensor });
  // The exported decoder expects the entire token prefix on each step.
  const core = await editorCore();
  const tokens = [BigInt(2)];
  let logConfidence = 0;
  let looped = 0;
  while (tokens.length < 192) {
    const ids = new Tensor('int64', tokens, [1, tokens.length]) as Tensor & { ort_tensor?: unknown };
    const { logits } = await activeOcr.decoder.run({
      input_ids: ids.ort_tensor,
      encoder_hidden_states: encoded,
    });
    const vocabSize = logits.dims[logits.dims.length - 1];
    const last = logits.data.subarray(logits.data.length - vocabSize);
    const ptr = core.ocr_token_input(vocabSize);
    wasmF32(core, ptr, vocabSize).set(last);
    const best = core.ocr_best_token();
    if (best === 3) break;
    let total = 0;
    for (const value of last) total += Math.exp(value - last[best]);
    logConfidence -= Math.log(total);
    tokens.push(BigInt(best));
    wasmF32(core, core.ocr_token_input(tokens.length), tokens.length).set(tokens.map(Number));
    const kept = core.ocr_before_loop();
    if (kept < tokens.length) {
      looped = tokens.length - kept;
      break;
    }
  }
  const read = tokens.slice(0, tokens.length - looped).map(Number);
  const text = cleanOcrText(activeOcr.tokenizer.decode(read, { skip_special_tokens: true }));
  return { text, confidence: tokens.length > 1 ? Math.exp(logConfidence / (tokens.length - 1)) : 0 };
}

const rawImage = ({ data, width, height }: OcrPixels): RawImage => new RawImage(data, width, height, 4);

/** Draws part of the page on white paper, leaving a border around it. */
function drawCrop(
  canvas: OffscreenCanvas,
  image: OffscreenCanvas,
  { left, top, sourceWidth, sourceHeight, width, height, padX, padY }: Omit<OcrCropLayout, 'lightInk'>,
): OcrPixels {
  const context = whiteCanvas(canvas, width + 2 * padX, height + 2 * padY);
  context.drawImage(image, left, top, sourceWidth, sourceHeight, padX, padY, width, height);
  return context.getImageData(0, 0, canvas.width, canvas.height);
}

function cleanupCrop(image: OffscreenCanvas, source: NormalizedBox, view: number): RawImage | null {
  const layout = ocrCropLayout(pixelBox(source, image.width, image.height), view);
  if (!layout) return null;
  const crop = drawCrop(new OffscreenCanvas(1, 1), image, layout);
  return rawImage(layout.lightInk ? darkenLightInk(crop, layout.padX, layout.padY) : crop);
}

async function outlinedCleanupCrop(image: OffscreenCanvas, source: NormalizedBox): Promise<RawImage | null> {
  const box = pixelBox(source, image.width, image.height, 4);
  const { left, top, right, bottom } = box;
  const width = right - left, height = bottom - top;
  const original = requireOffscreen2d(image);
  const outline = await isolatedSceneInk(original, box, 'outlined');
  if (!outline) return null;
  const mask = requireOffscreen2d(new OffscreenCanvas(width, height), { willReadFrequently: true });
  mask.translate(-left, -top);
  outline(mask);
  return rawImage(outlinedOcrCrop(
    original.getImageData(left, top, width, height).data,
    mask.getImageData(0, 0, width, height).data,
    width,
    height,
  ));
}

export async function readCleanupRegion(
  image: OffscreenCanvas,
  source: NormalizedBox,
  progress: ProgressCallback,
  view = 0,
): Promise<OcrEvidenceRead> {
  await editorCore();
  const crop = view === 3 ? await outlinedCleanupCrop(image, source) : cleanupCrop(image, source, view);
  if (!crop) return { text: '', confidence: 0 };
  if (!ocr) {
    progress('Đang tải MangaOCR để xác nhận chữ Nhật…');
    ocr = await loadOCR();
  }
  return recognizeCrop(crop);
}

// OCR a text detector's pixels on paper instead of reading the surrounding art.
// White and black lettering need opposite polarity on a grayscale scan.
export async function readMaskedCleanupRegion(
  image: OffscreenCanvas,
  box: PixelBox,
  drawMask: DrawMask,
  progress: ProgressCallback,
  lightInk = false,
): Promise<OcrEvidenceRead> {
  const { left, top, right, bottom } = box;
  const w = right - left, h = bottom - top;
  await editorCore();
  const margin = maskedOcrMargin(w, h);
  if (!margin) return { text: '', confidence: 0 };
  const mask = requireOffscreen2d(new OffscreenCanvas(w, h), { willReadFrequently: true });
  mask.translate(-left, -top);
  drawMask(mask);
  const selected = mask.getImageData(0, 0, w, h).data;
  const source = requireOffscreen2d(image).getImageData(left, top, w, h).data;
  const crop = inkOnPaper(source, selected, w, h, margin, lightInk);
  if (!ocr) {
    progress('Đang tải MangaOCR để xác nhận chữ Nhật…');
    ocr = await loadOCR();
  }
  return recognizeCrop(rawImage(crop));
}

function isolatedSoundEffect(image: OffscreenCanvas, source: NormalizedBox): OcrPixels | null {
  const box = pixelBox(source, image.width, image.height, 4);
  if (!effectFitsOcr(box.right - box.left, box.bottom - box.top)) return null;
  const { pixels, bounds } = sampleAround(requireOffscreen2d(image), box);
  return effectOnSquare(pixels, bounds);
}

const NOTHING: OcrEvidenceRead = { text: '', confidence: 0 };

type Region = Pick<DetectedLayoutEntry, 'kind' | 'source'>;
type Readings = Array<[OcrEvidenceRead, OcrEvidenceRead]>;

/** An effect is read from its isolated ink, and from the whole crop only when that says nothing. */
const firstReadings = (found: Readings): string[] => found.map(([alone, whole]) => JAPANESE.test(alone.text) ? alone.text : whole.text);

/** The surer reading of each region: a line of speech on the drawing suffers when only its ink is kept. */
const surestReadings = (found: Readings): OcrEvidenceRead[] =>
  found.map(([alone, whole]) => JAPANESE.test(alone.text) && alone.confidence > whole.confidence ? alone : whole);

export async function recognizeRegions(
  image: OffscreenCanvas, regions: readonly Region[], progress: ProgressCallback, cpuOnly = false,
): Promise<string[]> {
  return (await beginReading(image, regions, progress, cpuOnly)).texts();
}

/**
 * Has each region read from its isolated ink, if it is no dialogue, and as a whole. The app's engine is at work when
 * this returns; without it the reading is done when one of the results is asked for.
 */
export async function beginReading(
  image: OffscreenCanvas, regions: readonly Region[], progress: ProgressCallback, cpuOnly = false,
): Promise<{ texts(): Promise<string[]>; surest(): Promise<OcrEvidenceRead[]> }> {
  const read = await readRegions(image, regions, progress, cpuOnly);
  return { texts: async () => firstReadings(await read(false)), surest: async () => surestReadings(await read(true)) };
}

/** `both` asks for the second reading of an effect even when the first says something. */
async function readRegions(
  image: OffscreenCanvas,
  regions: readonly Region[],
  progress: ProgressCallback,
  cpuOnly: boolean,
): Promise<(both: boolean) => Promise<Readings>> {
  if (!regions.length) return async () => [];
  await editorCore();
  const crop = new OffscreenCanvas(1, 1);
  const isolated = ({ source, kind }: Region): OcrPixels | null =>
    kind === 'free_text' ? isolatedSoundEffect(image, source) : null;
  const plain = ({ source }: Region): OcrPixels | null => {
    const { left, top, right, bottom } = pixelBox(source, image.width, image.height);
    const w = right - left;
    const h = bottom - top;
    const padding = plainOcrPadding(w, h);
    return padding ? drawCrop(crop, image, {
      left, top, sourceWidth: w, sourceHeight: h, width: w, height: h, padX: padding, padY: padding,
    }) : null;
  };
  const readHere = async (both: boolean): Promise<Readings> => {
    if (!ocr) {
      progress('Đang tải MangaOCR dự phòng…');
      ocr = await loadOCR();
    }
    const texts: Readings = [];
    for (const [index, region] of regions.entries()) {
      progress(`Đang đọc vùng chữ ${index + 1}/${regions.length}…`);
      const effect = isolated(region);
      const alone = effect ? await recognizeCrop(rawImage(effect)) : NOTHING;
      const whole = both || !JAPANESE.test(alone.text) ? plain(region) : null;
      texts.push([alone, whole ? await recognizeCrop(rawImage(whole)) : NOTHING]);
    }
    return texts;
  };
  if (!await engineReads(ocrSaved, progress)) return readHere;
  // All at once: a second round for the effects that say nothing on their own would cost more than their crops.
  const found = regions.map(region => [isolated(region), plain(region)]);
  const crops = found.flat().filter(pixels => pixels !== null);
  progress(`Đang đọc ${regions.length} vùng chữ…`);
  const asked = crops.length ? engineReadCrops(crops, cpuOnly) : Promise.resolve([]);
  asked.catch(() => {});
  return async both => {
    try {
      const texts = await asked;
      let next = 0;
      return found.map(([effect, whole]) => [effect ? texts[next++] : NOTHING, whole ? texts[next++] : NOTHING]);
    } catch (error) {
      stopEngineReads(error);
      return readHere(both);
    }
  };
}
