export function bytes(n: number): string {
  if (n < 1024) return `${n} B`;
  const u = ['KB', 'MB', 'GB', 'TB', 'PB'];
  let i = -1;
  do {
    n /= 1024;
    i++;
  } while (n >= 1024 && i < u.length - 1);
  return `${n.toFixed(n < 10 ? 1 : 0)} ${u[i]}`;
}

export function when(iso: string): string {
  const d = new Date(iso);
  const now = new Date();
  if (d.toDateString() === now.toDateString())
    return d.toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' });
  return d.toLocaleDateString(undefined, { year: d.getFullYear() === now.getFullYear() ? undefined : 'numeric', month: 'short', day: 'numeric' });
}

export function join(a: string, b: string) {
  return a ? (b ? `${a}/${b}` : a) : b;
}

export function parent(p: string) {
  const i = p.lastIndexOf('/');
  return i < 0 ? '' : p.slice(0, i);
}

/** Camera RAW formats the server makes previews of (crates/server/src/previews). */
export const RAW = /\.(cr2|cr3|nef|nrw|arw|srf|sr2|raf|orf|rw2|rwl|pef|dng|srw)$/i;
const IMG = /\.(jpe?g|png|gif|webp|bmp|tiff?|cr2|cr3|nef|nrw|arw|srf|sr2|raf|orf|rw2|rwl|pef|dng|srw)$/i;
export const isImage = (n: string) => IMG.test(n);
/** Images every current browser decodes itself (SVG only through the image
 *  route, as a plain picture). The rest of `isImage` shows a thumbnail. */
export const isBrowserImage = (n: string) => /\.(jpe?g|png|gif|webp|avif|bmp|ico|svg)$/i.test(n);
export const isPdf = (n: string) => /\.pdf$/i.test(n);
export const isVideo = (n: string) => /\.(mp4|webm|mov|m4v)$/i.test(n);
/** Files the text editor opens (by name; content is checked on open). */
export const isTextName = (n: string) =>
  /\.(txt|md|markdown|json|ya?ml|toml|ini|cfg|conf|log|csv|tsv|xml|html?|css|scss|js|mjs|cjs|ts|mts|tsx|jsx|svelte|vue|rs|go|py|rb|php|java|kt|swift|c|h|cpp|hpp|cs|sh|bash|zsh|fish|sql|env|gitignore|dockerfile|editorconfig|properties)$/i.test(n) ||
  /^(dockerfile|makefile|readme|license|changelog)$/i.test(n);

export const isSvg = (n: string) => /\.svg$/i.test(n);
export const isAudio = (n: string) => /\.(mp3|m4a|flac|ogg|wav|opus)$/i.test(n);

export type Kind = 'mount' | 'dir' | 'image' | 'video' | 'audio' | 'archive' | 'pdf' | 'text' | 'file';

/** What an entry is, for icons. One table for every place that shows one. */
export function kindOf(e: { name: string; is_dir: boolean; mount_id?: number | null }): Kind {
  if (e.mount_id) return 'mount';
  if (e.is_dir) return 'dir';
  if (isImage(e.name)) return 'image';
  if (isVideo(e.name)) return 'video';
  if (isAudio(e.name)) return 'audio';
  if (/\.(zip|tar|gz|7z|rar|zst)$/i.test(e.name)) return 'archive';
  if (isPdf(e.name)) return 'pdf';
  if (isTextName(e.name)) return 'text';
  return 'file';
}

const EMOJI: Record<Kind, string> = {
  mount: '🗄️', dir: '📁', image: '🖼️', video: '🎞️', audio: '🎵', archive: '🗜️', pdf: '📕', text: '📄', file: '📄'
};
export function icon(e: { name: string; is_dir: boolean; mount_id?: number | null }): string {
  return EMOJI[kindOf(e)];
}
