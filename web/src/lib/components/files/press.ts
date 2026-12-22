// A long press on a touch screen opens the actions menu, as a right-click
// does with a mouse (iOS Safari has no context menu event for it).

const HOLD = 500;
const SLOP = 10;

/** Svelte action: `cb` at the press point after holding still `HOLD` ms. The
 *  click that ends the press is swallowed. */
export function longPress(node: HTMLElement, cb: (x: number, y: number) => void) {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let start: { x: number; y: number } | null = null;
  let fired = false;
  const cancel = () => {
    clearTimeout(timer);
    timer = undefined;
    start = null;
  };
  const down = (e: PointerEvent) => {
    if (e.pointerType !== 'touch') return;
    cancel();
    fired = false;
    start = { x: e.clientX, y: e.clientY };
    timer = setTimeout(() => {
      if (!start) return;
      fired = true;
      cb(start.x, start.y);
      cancel();
    }, HOLD);
  };
  const move = (e: PointerEvent) => {
    if (start && Math.hypot(e.clientX - start.x, e.clientY - start.y) > SLOP) cancel();
  };
  const click = (e: MouseEvent) => {
    if (!fired) return;
    fired = false;
    e.stopPropagation();
    e.preventDefault();
  };
  // (Where the browser has its own long-press menu event, that one wins.)
  const native = () => cancel();
  node.addEventListener('pointerdown', down);
  node.addEventListener('pointermove', move);
  node.addEventListener('pointerup', cancel);
  node.addEventListener('pointercancel', cancel);
  node.addEventListener('contextmenu', native);
  node.addEventListener('click', click, true);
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
      node.removeEventListener('click', click, true);
    }
  };
}
