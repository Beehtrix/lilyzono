import { pixelBox } from '../core/geometry.js';
import { pictureBlob } from '../core/picture-blob.js';
import { editorCore } from '../core/wasm.js';
import { requireOffscreen2d } from '../types/dom.js';
import { asPixelBox, type BlockRaster, type CleanupRegionInput } from '../types/domain.js';
import { wasmU8 } from '../types/wasm.js';
import { traceMask } from './cleanup-mask.js';

export type PaperPatch = { mask: BlockRaster; cleanup: BlockRaster };

/** Covers the text of each region with the colour around it, as the Companion's Fast preview does. No model runs. */
export async function paperPatches(image: Blob, regions: readonly CleanupRegionInput[]): Promise<Array<PaperPatch | undefined>> {
  const core = await editorCore();
  const bitmap = await createImageBitmap(image);
  const { width, height } = bitmap;
  const page = new OffscreenCanvas(width, height);
  const context = requireOffscreen2d(page, { willReadFrequently: true });
  context.drawImage(bitmap, 0, 0);
  bitmap.close();
  const { data } = context.getImageData(0, 0, width, height);
  page.width = page.height = 0;
  // No await until every region is done: the core holds one picture for all of Studio.
  wasmU8(core, core.prepare_rgba(width * height), data.length).set(data);
  const found = regions.map(({ source }) => {
    const { left, top, right, bottom } = pixelBox(source, width, height);
    const length = core.paper_patch(width, height, left, top, right, bottom);
    return length ? wasmU8(core, core.paper_patch_output(), length).slice() : undefined;
  });
  return Promise.all(found.map(async (packed, index) => {
    if (!packed) return undefined;
    const numbers = new DataView(packed.buffer);
    const [left, top, right, bottom] = [0, 4, 8, 12].map(at => numbers.getUint32(at, true));
    const box = asPixelBox({ left, top, right, bottom });
    const size = (packed.length - 16) / 2;
    const raster = async (from: number): Promise<BlockRaster> => {
      const canvas = new OffscreenCanvas(right - left, bottom - top);
      try {
        const ctx = requireOffscreen2d(canvas);
        ctx.putImageData(new ImageData(new Uint8ClampedArray(packed.buffer, from, size), canvas.width), 0, 0);
        const { polygon } = regions[index];
        if (polygon) {
          ctx.globalCompositeOperation = 'destination-in';
          ctx.translate(-left, -top);
          traceMask(ctx, polygon, width, height);
          ctx.fill();
        }
        return { box, blob: await pictureBlob(canvas) };
      } finally { canvas.width = canvas.height = 0; }
    };
    const [cleanup, mask] = await Promise.all([raster(16), raster(16 + size)]);
    return { cleanup, mask };
  }));
}
