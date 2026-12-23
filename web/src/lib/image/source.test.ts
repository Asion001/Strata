import { describe, expect, it } from 'vitest';
import { needsOriginal, previewable, viewerSource, ORIGINAL_MAX } from './source';

const it_ = (name: string, size: number, poster?: string) => ({ name, size, src: `/o/${name}`, poster });

describe('viewerSource', () => {
  it('shows big photos through the preview, with the original for zooming', () => {
    expect(viewerSource(it_('a.jpg', 12_000_000, '/m/a'))).toEqual({ src: '/m/a', original: '/o/a.jpg' });
  });
  it('shows small images, animations and SVG as they are', () => {
    expect(viewerSource(it_('a.jpg', ORIGINAL_MAX, '/m/a'))).toEqual({ src: '/o/a.jpg', original: null });
    expect(viewerSource(it_('a.GIF', 9_000_000, '/m/a'))).toEqual({ src: '/o/a.GIF', original: null });
    expect(viewerSource(it_('a.svg', 9_000_000, '/m/a'))).toEqual({ src: '/o/a.svg', original: null });
    expect(viewerSource(it_('a.png', 9_000_000))).toEqual({ src: '/o/a.png', original: null });
  });
  it('shows RAW and TIFF only through the preview', () => {
    expect(viewerSource(it_('a.CR3', 40_000_000, '/m/a'))).toEqual({ src: '/m/a', original: null });
    expect(viewerSource(it_('a.tiff', 100, '/m/a'))).toEqual({ src: '/m/a', original: null });
    expect(viewerSource(it_('a.nef', 100))).toEqual({ src: null, original: null });
    expect(viewerSource(it_('a.heic', 100, '/m/a'))).toEqual({ src: null, original: null });
  });
});

describe('previews the server refuses', () => {
  const MiB = 1024 ** 2;
  it('knows the size limits', () => {
    expect(previewable('a.png', 64 * MiB)).toBe(true);
    expect(previewable('a.png', 64 * MiB + 1)).toBe(false);
    expect(previewable('a.ARW', 2048 * MiB)).toBe(true);
    expect(previewable('a.ARW', 2048 * MiB + 1)).toBe(false);
    expect(previewable('a.txt', 1)).toBe(false);
  });
  it('shows a huge browser image as itself, and nothing for a huge TIFF', () => {
    expect(viewerSource(it_('a.png', 70 * MiB, '/m/a'))).toEqual({ src: '/o/a.png', original: null });
    expect(viewerSource(it_('a.tif', 70 * MiB, '/m/a'))).toEqual({ src: null, original: null });
  });
});

describe('needsOriginal', () => {
  it('fetches the original once the preview would be stretched', () => {
    expect(needsOriginal(1000, 1, 2, 2048)).toBe(false);
    expect(needsOriginal(1000, 2, 1, 2048)).toBe(false);
    expect(needsOriginal(1000, 2.5, 1, 2048)).toBe(true);
    expect(needsOriginal(1000, 1.5, 2, 2048)).toBe(true);
    expect(needsOriginal(1000, 8, 2, 0)).toBe(false);
  });
});
