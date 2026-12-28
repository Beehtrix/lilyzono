import { AutoModel, Tensor, type PreTrainedModel } from '@huggingface/transformers';
import { isolatedSceneInk } from '../cleanup/automatic-mask.js';
import { detectRectangularPanels } from '../cleanup/cleanup-boundaries.js';
import { letteringRooms, relativeBox } from '../core/geometry.js';
import { tensors, uploadPixels } from '../core/imaging.js';
import { isNonTextLineRegion } from '../cleanup/line-filter.js';
import { spreadSlices } from './spread-split.js';
import { editorCore } from '../core/wasm.js';
import { engineReadHeld, engineReads, engineReadViews, stopEngineReads } from '../models/native-engine.js';
import { modelSaved } from '../models/pinned-fetch.js';
import { requireOffscreen2d } from '../types/dom.js';
import { asPixelBox, type DetectedLayoutEntry, type PixelBox, type ProgressCallback } from '../types/domain.js';
import { wasmF64 } from '../types/wasm.js';
import {
  confirmedZoomEffect,
  type DetectionBoxTuple,
  type DetectorView,
  effectViews,
  nextFaintEffect,
  regionTraits,
  supplementalEffects,
  uncertainEffects,
  wholeDetections,
  zoomView,
} from './comic-detections.js';

const DETECTOR = 'ogkalu/comic-text-and-bubble-detector';
const DETECTOR_SIZE = 640;

type DetectorModel = PreTrainedModel & ((inputs: {
  images: Tensor;
  orig_target_sizes: Tensor;
}) => Promise<{ labels: Tensor; boxes: Tensor; scores: Tensor }>);

let detector: DetectorModel | undefined;

const edges = ([left, top, right, bottom]: DetectionBoxTuple): PixelBox => asPixelBox({ left, top, right, bottom });

/** Whether the browser has downloaded its own copy before. */
const detectorSaved = (): Promise<boolean> => detector ? Promise.resolve(true) : modelSaved(DETECTOR);

/** What the detector finds in each view, in the app's engine or else here. */
async function detectViews(
  image: OffscreenCanvas,
  views: readonly DetectorView[],
  progress: ProgressCallback,
  cpuOnly: boolean,
  picture?: string,
): Promise<DetectionBoxTuple[][]> {
  if (!views.length) return [];
  if (await engineReads(detectorSaved, progress)) {
    try {
      const { width, height } = image;
      const pixels = (): Uint8ClampedArray<ArrayBuffer> => requireOffscreen2d(image).getImageData(0, 0, width, height).data;
      const known = picture && await engineReadHeld(picture, width, height, views, cpuOnly);
      const found = known || await engineReadViews(pixels(), width, height, views, cpuOnly);
      return found.map(rows => Array.from({ length: rows.length / 6 }, (_, i) =>
        Array.from(rows.subarray(i * 6, i * 6 + 6)) as DetectionBoxTuple));
    } catch (error) {
      stopEngineReads(error);
    }
  }
  if (!detector) {
    progress('Đang tải bộ nhận diện vùng chữ…');
    detector = (await AutoModel.from_pretrained(DETECTOR, {
      revision: '16e8a622f91fabc6b5b65c96d32d1183f8843546',
      model_file_name: 'detector-v4-s_int8',
      subfolder: '',
      device: 'wasm',
      dtype: 'fp32',
    })) as DetectorModel;
    progress('Đang tìm vùng chữ…');
  }
  const context = requireOffscreen2d(new OffscreenCanvas(DETECTOR_SIZE, DETECTOR_SIZE), { willReadFrequently: true });
  const found: DetectionBoxTuple[][] = [];
  for (const [index, view] of views.entries()) {
    if (index) progress(`Đang tìm vùng chữ ${index + 1}/${views.length}…`);
    found.push(await detect(image, context, view));
  }
  return found;
}

async function detect(
  image: OffscreenCanvas,
  context: OffscreenCanvasRenderingContext2D,
  { left: x, top: y, width, height }: DetectorView,
): Promise<DetectionBoxTuple[]> {
  context.drawImage(image, x, y, width, height, 0, 0, DETECTOR_SIZE, DETECTOR_SIZE);
  const { data } = context.getImageData(0, 0, DETECTOR_SIZE, DETECTOR_SIZE);
  const plane = DETECTOR_SIZE ** 2;
  const core = await uploadPixels(data);
  const { rgb: pixels } = tensors(core, DETECTOR_SIZE, plane);
  const { labels, boxes, scores } = await detector!({
    images: new Tensor('float32', pixels, [1, 3, DETECTOR_SIZE, DETECTOR_SIZE]),
    orig_target_sizes: new Tensor('int64', [BigInt(width), BigInt(height)], [1, 2]),
  });
  try {
    const scoreData = scores.data as Float32Array;
    const boxData = boxes.data as Float32Array;
    const labelData = labels.data as BigInt64Array | Int32Array | Float32Array;
    return Array.from(scoreData, (score, i): DetectionBoxTuple => {
      const [left, top, right, bottom] = boxData.subarray(i * 4, i * 4 + 4);
      return [x + left, y + top, x + right, y + bottom, score, Number(labelData[i])];
    });
  } finally {
    for (const output of [labels, boxes, scores]) output.dispose();
  }
}

/** `keep` leaves out all text outside balloons, `speech` lets the caller tell it from sound effects by reading it. */
export type EffectSearch = 'keep' | 'remove' | 'speech';

async function findRegions(
  image: OffscreenCanvas,
  rtl: boolean,
  progress: ProgressCallback,
  reviewStartedAt?: number,
  sfxMode: EffectSearch = 'remove',
  cpuOnly = false,
  picture?: string,
): Promise<{ regions: DetectionBoxTuple[]; balloons: DetectionBoxTuple[] }> {
  progress('Đang tìm vùng chữ…');
  const core = await editorCore();
  const { width, height } = image;
  // The page, the halves of a spread, and closer views for small sound effects.
  const spread = spreadSlices(width, height);
  const slices = spread.length > 1 ? spread : [];
  const views = sfxMode === 'remove' ? effectViews(width, height) : [];
  const [primary, ...parts] = await detectViews(image, [{ left: 0, top: 0, width, height }, ...slices, ...views], progress, cpuOnly, picture);
  const whole = (view: DetectorView, index: number): DetectionBoxTuple[] => wholeDetections(parts[index], view, width, height);
  primary.push(...slices.flatMap(whole));
  const crops = views.map((view, index) => whole(view, slices.length + index));

  const reviewing = Number.isFinite(reviewStartedAt);
  const all = [...primary, ...supplementalEffects(primary, crops, reviewing)];
  if (sfxMode === 'remove') {
    const imageContext = requireOffscreen2d(image);
    for (let faint = nextFaintEffect(primary, all, 0, width, height); faint;
      faint = nextFaintEffect(primary, all, faint.index + 1, width, height)) {
      if (await isolatedSceneInk(imageContext, faint.crop, 'repeated')) {
        const [left, top, right, bottom] = primary[faint.index];
        all.push([left, top, right, bottom, 0.30, 2]);
      }
    }
  }
  if (sfxMode === 'remove' && reviewing) {
    const pending = uncertainEffects([primary, ...crops], all);
    if (pending.length) progress('Đang phóng vùng nghi có SFX để kiểm tra lại…');
    const enlarged = await detectViews(image, pending.map(proposal => zoomView(proposal, width, height)), progress, cpuOnly);
    pending.forEach((proposal, index) => {
      const confirmed = confirmedZoomEffect(proposal, enlarged[index]);
      if (confirmed) all.push(confirmed);
    });
  }
  const ptr = core.prepare_detections(all.length);
  const input = wasmF64(core, ptr, all.length * 6);
  all.forEach((box, index) => input.set(box, index * 6));
  const kept = core.order_detections_in_direction(width, height, true, rtl);
  const result = wasmF64(core, ptr, kept * 6);
  const regions: DetectionBoxTuple[] = [];
  const balloons: DetectionBoxTuple[] = [];
  for (let i = 0; i < kept; i++) {
    const box = Array.from(result.subarray(i * 6, i * 6 + 6)) as DetectionBoxTuple;
    (box[5] === 0 ? balloons : regions).push(box);
  }
  const text: DetectionBoxTuple[] = [];
  for (const region of regions) {
    if (sfxMode === 'keep' && region[5] !== 1) continue;
    if (region[5] !== 2 || !(await isNonTextLineRegion(image, edges(region)))) text.push(region);
  }
  return { regions: text, balloons };
}

export async function comicLayout(
  image: OffscreenCanvas,
  rtl: boolean,
  progress: ProgressCallback,
  reviewStartedAt?: number,
  sfxMode: EffectSearch = 'remove',
  cpuOnly = false,
  picture?: string,
  onFound?: (regions: Array<Pick<DetectedLayoutEntry, 'kind' | 'source'>>) => Promise<void>,
): Promise<DetectedLayoutEntry[]> {
  const { regions, balloons } = await findRegions(image, rtl, progress, reviewStartedAt, sfxMode, cpuOnly, picture);
  const found = regions.map(region => ({
    kind: region[5] === 1 ? 'dialogue' as const : 'free_text' as const,
    source: relativeBox(edges(region), image.width, image.height),
  }));
  // Whoever reads them can begin while their surroundings are looked at.
  await onFound?.(found);
  const rooms = await letteringRooms(
    regions.map(region => ({ ...edges(region), label: region[5] })),
    balloons.map(edges),
  );
  const panels: Array<PixelBox | null> =
    regions.length && reviewStartedAt === undefined
      ? await detectRectangularPanels(requireOffscreen2d(image), regions.map(edges))
      : [];
  const traits = regionTraits(regions, balloons);
  return regions.map((_, index) => {
    const { support, balloon } = traits[index];
    const panel = panels[index];
    return {
      ...found[index],
      ...(panel ? { panel: relativeBox(panel, image.width, image.height) } : {}),
      // Supplemental detections promoted by corroborating views or stroke shape.
      ...(support === 'detected' ? {} : { outlinedEffect: true }),
      ...(support === 'small' ? { corroboratedSmall: true } : {}),
      ...(balloon ? { balloon: relativeBox(edges(balloon), image.width, image.height) } : {}),
      ja: '',
      room: relativeBox(rooms[index], image.width, image.height),
    };
  });
}
