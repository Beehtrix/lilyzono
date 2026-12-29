// Downloads the text reader Studio carries for English into dist/app-models/, for the
// copy of Studio in the Windows app. desktop/offline/files.json pins every file by its
// commit and SHA-256; `xtask studio-pack` checks them again when it packs them.
import { readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fetchPinned } from './fetch_pinned.ts';

const root = resolve(import.meta.dirname, '..');
const { models } = JSON.parse(readFileSync(join(root, 'desktop/offline/files.json'), 'utf8')) as { models: Record<string, { url: string; sha256: string }> };

await Promise.all(Object.entries(models).map(([address, { url, sha256 }]) => fetchPinned(url, join(root, 'dist/app-models', address), sha256)));
console.log(`dist/app-models/: ${Object.keys(models).length} files.`);
