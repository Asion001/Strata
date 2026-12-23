// Placeholders: a blurred colour sketch of each image (its ThumbHash, made
// by the server with the small preview), painted under a tile until the
// tile's own image has loaded. One small request per folder; the decoder
// loads only when there is something to decode.
import { api } from '../api';

export type Placeholders = ReadonlyMap<string, string>;

/** No placeholders. */
export const NONE: Placeholders = new Map();

/** The folder's placeholders, as image URLs by file name. Never throws: a
 *  folder without them (or a failed request) just has none. */
export async function loadPlaceholders(folder: string): Promise<Placeholders> {
  try {
    const r = await api<{ hashes: Record<string, string> }>(
      'GET',
      `/api/files/placeholders?path=${encodeURIComponent(folder)}`
    );
    const names = Object.keys(r.hashes ?? {});
    if (!names.length) return NONE;
    const { thumbHashToDataURL } = await import('thumbhash');
    const out = new Map<string, string>();
    for (const n of names) {
      try {
        out.set(n, thumbHashToDataURL(fromBase64(r.hashes[n])));
      } catch {
        // (A damaged hash: no placeholder for that one.)
      }
    }
    return out;
  } catch {
    return NONE;
  }
}

function fromBase64(s: string) {
  const bin = atob(s);
  const b = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) b[i] = bin.charCodeAt(i);
  return b;
}

/** Inline style for a tile image: the placeholder as its background. */
export function placeholderStyle(url: string | undefined) {
  return url ? `background-image:url("${url}");background-size:cover;background-position:center` : undefined;
}
