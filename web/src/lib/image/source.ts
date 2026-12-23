// Which picture the viewer shows for an image, so a slow connection fetches
// as little as it can: the server's 2048 px preview for big photos and for
// formats the browser can't show (RAW, TIFF), the original only for small
// files, animations and SVG, or once someone zooms in past the preview.
import { RAW, isBrowserImage, isImage } from '../format';

/** Browser images up to this size are shown as they are. */
export const ORIGINAL_MAX = 1_000_000;

/** Whether the server makes a preview of a file this big (64 MiB for
 *  images, 2 GiB for RAW files: crates/server/src/previews). */
export function previewable(name: string, size: number) {
  return isImage(name) && size <= (RAW.test(name) ? 2 * 1024 ** 3 : 64 * 1024 ** 2);
}

export interface Sourced {
  name: string;
  size: number;
  /** The original file (content or image route). */
  src: string;
  /** The large (M) preview, for any previewable image. */
  poster?: string;
}

export interface Source {
  /** What to show first (null: nothing can be shown). */
  src: string | null;
  /** The original, to swap in when zoomed past `src`'s resolution. */
  original: string | null;
}

export function viewerSource(it: Sourced): Source {
  if (isBrowserImage(it.name)) {
    const asIs =
      /\.(gif|svg)$/i.test(it.name) || it.size <= ORIGINAL_MAX || !it.poster || !previewable(it.name, it.size);
    return asIs ? { src: it.src, original: null } : { src: it.poster!, original: it.src };
  }
  if (it.poster && previewable(it.name, it.size)) return { src: it.poster, original: null };
  return { src: null, original: null };
}

/** Whether a picture `naturalW` pixels wide, drawn `shownW` CSS pixels wide
 *  at zoom `scale`, would look soft: then the original is worth fetching. */
export function needsOriginal(shownW: number, scale: number, dpr: number, naturalW: number) {
  return naturalW > 0 && shownW * scale * dpr > naturalW * 1.1;
}
