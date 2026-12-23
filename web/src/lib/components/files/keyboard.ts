// Pure helpers for moving around the file list and grid from the keyboard.

/** Where focus goes for an arrow, Home/End or PageUp/PageDown key, from
 *  `at` in a list of `count` items laid out `cols` to a row (1 for the
 *  list), `page` rows to a screen. Null for any other key, or no items. */
export function step(key: string, at: number, count: number, cols = 1, page = 10): number | null {
  if (!count) return null;
  const last = count - 1;
  // (Nothing focused yet: any move starts at the first.)
  if (at < 0) return ['ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'Home', 'End', 'PageUp', 'PageDown'].includes(key) ? (key === 'End' ? last : 0) : null;
  const clamp = (i: number) => Math.min(last, Math.max(0, i));
  switch (key) {
    case 'ArrowDown':
      return clamp(at + cols);
    case 'ArrowUp':
      return clamp(at - cols);
    // (Left and right only mean something in the grid.)
    case 'ArrowRight':
      return cols > 1 ? clamp(at + 1) : null;
    case 'ArrowLeft':
      return cols > 1 ? clamp(at - 1) : null;
    case 'Home':
      return 0;
    case 'End':
      return last;
    case 'PageDown':
      return clamp(at + cols * page);
    case 'PageUp':
      return clamp(at - cols * page);
  }
  return null;
}

/** Type-ahead: letters typed in quick succession find the next name that
 *  starts with them, after the focused one and around. Typing the same
 *  letter again cycles through the names that start with it. */
export class TypeAhead {
  #typed = '';
  #at = 0;
  constructor(
    private wait = 700,
    private now = () => Date.now()
  ) {}

  /** The index to focus for `char` typed with `at` focused, or -1. */
  find(char: string, at: number, names: string[]): number {
    const t = this.now();
    if (t - this.#at > this.wait) this.#typed = '';
    this.#at = t;
    const typed = this.#typed + char.toLowerCase();
    // (One letter again and again: the next with that letter.)
    const same = [...typed].every((ch) => ch === typed[0]);
    this.#typed = typed;
    const prefix = same && typed.length > 1 ? typed[0] : typed;
    // A longer prefix may still match the focused name; one letter moves on.
    const from = prefix.length > 1 ? Math.max(at, 0) : at + 1;
    for (let k = 0; k < names.length; k++) {
      const i = (from + k) % names.length;
      if (names[i].toLowerCase().startsWith(prefix)) return i;
    }
    return -1;
  }
}

/** Whether a key press is a printable character for type-ahead (no
 *  modifier but Shift, not a space: that selects). */
export const isTypeAhead = (ev: Pick<KeyboardEvent, 'key' | 'ctrlKey' | 'metaKey' | 'altKey'>) =>
  ev.key.length === 1 && ev.key !== ' ' && !ev.ctrlKey && !ev.metaKey && !ev.altKey;

/** A menu's top-left corner for a point (`x`, `y`), so a menu of `w` by
 *  `h` stays inside a `vw` by `vh` viewport with `margin` to spare:
 *  flipped to the other side of the point where it doesn't fit. */
export function place(x: number, y: number, w: number, h: number, vw: number, vh: number, margin = 8): { left: number; top: number } {
  const left = x + w + margin > vw ? Math.max(margin, x - w) : x;
  const top = y + h + margin > vh ? Math.max(margin, y - h) : y;
  return { left: Math.min(left, Math.max(margin, vw - w - margin)), top: Math.min(top, Math.max(margin, vh - h - margin)) };
}
