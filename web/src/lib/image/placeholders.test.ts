import { afterEach, describe, expect, it, vi } from 'vitest';
import { rgbaToThumbHash } from 'thumbhash';
import { loadPlaceholders, placeholderStyle } from './placeholders';

const b64 = (b: Uint8Array) => btoa(String.fromCharCode(...b));
const red = () => {
  const px = new Uint8Array(8 * 8 * 4);
  for (let i = 0; i < px.length; i += 4) px.set([220, 30, 30, 255], i);
  return rgbaToThumbHash(8, 8, px);
};

afterEach(() => vi.unstubAllGlobals());

describe('loadPlaceholders', () => {
  it('asks once for the folder and decodes each hash to an image URL', async () => {
    const f = vi.fn(async () => Response.json({ hashes: { 'a.jpg': b64(red()), 'bad.jpg': '!!' } }));
    vi.stubGlobal('fetch', f);
    const ph = await loadPlaceholders('pics/2024');
    expect(f).toHaveBeenCalledTimes(1);
    expect((f.mock.calls[0] as unknown as [string])[0]).toBe('/api/files/placeholders?path=pics%2F2024');
    expect(ph.get('a.jpg')).toMatch(/^data:image\/png;base64,/);
    expect(ph.has('bad.jpg')).toBe(false);
  });
  it('has none when the folder has none, or the request fails', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => Response.json({ hashes: {} })));
    expect((await loadPlaceholders('x')).size).toBe(0);
    vi.stubGlobal('fetch', vi.fn(async () => new Response('{"error":"nope"}', { status: 404 })));
    expect((await loadPlaceholders('x')).size).toBe(0);
  });
});

describe('placeholderStyle', () => {
  it('paints the placeholder behind the tile image, or nothing', () => {
    expect(placeholderStyle('data:image/png;base64,AA')).toContain('background-image:url("data:image/png;base64,AA")');
    expect(placeholderStyle(undefined)).toBeUndefined();
  });
});
