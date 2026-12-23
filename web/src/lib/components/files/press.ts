// A long press on a touch screen opens the actions menu, as a right-click
// does with a mouse (iOS Safari has no context menu event for it).

const HOLD = 500;
const SLOP = 10;
// (How long after the finger lifts its click may still come: it comes at
// once, so a later tap is the user's own.)
const AFTER = 100;

/** Svelte action: `cb` at the press point after holding still `HOLD` ms. The
 *  click that ends the press is swallowed. */
export function longPress(node: HTMLElement, cb: (x: number, y: number) => void) {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let start: { x: number; y: number } | null = null;
  const cancel = () => {
    clearTimeout(timer);
    timer = undefined;
    start = null;
  };
  const down = (e: PointerEvent) => {
    if (e.pointerType !== 'touch') return;
    cancel();
    start = { x: e.clientX, y: e.clientY };
    timer = setTimeout(() => {
      if (!start) return;
      unswallow?.();
      swallow();
      cb(start.x, start.y);
      cancel();
    }, HOLD);
  };
  const move = (e: PointerEvent) => {
    if (start && Math.hypot(e.clientX - start.x, e.clientY - start.y) > SLOP) cancel();
  };
  // The click that ends the press can land on whatever the callback put
  // under the finger (the menu's backdrop), so it is swallowed page-wide,
  // until a moment after the finger lifts.
  let unswallow: (() => void) | undefined;
  const swallow = () => {
    let t: ReturnType<typeof setTimeout> | undefined;
    const eat = (e: MouseEvent) => {
      e.stopPropagation();
      e.preventDefault();
      done();
    };
    const lifted = () => {
      clearTimeout(t);
      t = setTimeout(done, AFTER);
    };
    const done = () => {
      clearTimeout(t);
      document.removeEventListener('click', eat, true);
      document.removeEventListener('pointerup', lifted, true);
      document.removeEventListener('pointercancel', lifted, true);
      unswallow = undefined;
    };
    document.addEventListener('click', eat, true);
    document.addEventListener('pointerup', lifted, true);
    document.addEventListener('pointercancel', lifted, true);
    unswallow = done;
  };
  // (Where the browser has its own long-press menu event, that one wins.)
  const native = () => cancel();
  node.addEventListener('pointerdown', down);
  node.addEventListener('pointermove', move);
  node.addEventListener('pointerup', cancel);
  node.addEventListener('pointercancel', cancel);
  node.addEventListener('contextmenu', native);
  return {
    update(next: (x: number, y: number) => void) {
      cb = next;
    },
    destroy() {
      cancel();
      node.removeEventListener('pointerdown', down);
      node.removeEventListener('pointermove', move);
      node.removeEventListener('pointerup', cancel);
      node.removeEventListener('pointercancel', cancel);
      node.removeEventListener('contextmenu', native);
      unswallow?.();
    }
  };
}
