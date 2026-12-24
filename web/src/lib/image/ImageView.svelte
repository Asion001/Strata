<script lang="ts">
  // One image in the viewer: its thumbnail at once (the list already loaded
  // it), the full image over it when that has loaded, both filling the same
  // box so nothing moves. Pinch, wheel and double-tap zoom; drag to pan when
  // zoomed; a horizontal swipe at fit size moves to the next or previous.
  import { clamp, fit, toggle, zoomAt, MAX, MIN, type View } from './zoom';

  import { needsOriginal } from './source';

  let {
    src,
    original = null,
    thumb = null,
    name,
    view = $bindable(fit),
    onswipe,
    onsize,
    saver = false
  }: {
    /** The full image (or, for a format the browser can't show, a large thumbnail). */
    src: string;
    /** The original, fetched once zoomed past `src`'s resolution. */
    original?: string | null;
    /** The small thumbnail shown until `src` has loaded. */
    thumb?: string | null;
    name: string;
    view?: View;
    onswipe?: (dir: 1 | -1) => void;
    /** The image's natural size, once known. */
    onsize?: (w: number, h: number) => void;
    /** Data saver: offer the original instead of fetching it on zoom. */
    saver?: boolean;
  } = $props();

  let stage: HTMLDivElement;
  let loaded = $state(false);
  let failed = $state(false);
  let natural = $state<{ w: number; h: number } | null>(null);
  // Animate only discrete changes (a double tap, the buttons), not gestures.
  let gesturing = $state(false);

  /** The image's size on screen at scale 1 (contained in the stage). */
  function shown() {
    const r = stage.getBoundingClientRect();
    // (An SVG without a size reports 0 × 0: then the stage's size.)
    if (!natural?.w || !natural.h) return { w: r.width, h: r.height };
    // (object-fit: contain, so a small image is scaled up to fit too.)
    const k = Math.min((r.width - 16) / natural.w, (r.height - 16) / natural.h);
    return { w: natural.w * k, h: natural.h * k };
  }
  function set(v: View) {
    const { w, h } = shown();
    view = clamp(v, w, h);
  }
  const bound = (s: number) => Math.min(MAX, Math.max(MIN, s));
  // A view set from outside (the zoom buttons and keys) is kept in bounds too.
  let stageW = $state(0), stageH = $state(0);
  $effect(() => {
    const v = view;
    void stageW, stageH; // (and again when the stage changes size)
    if (!stage) return;
    const { w, h } = shown();
    if (!(w > 0 && h > 0)) return; // not laid out yet
    const c = clamp(v, w, h);
    if (c.s !== v.s || c.x !== v.x || c.y !== v.y) view = c;
  });
  /** A point from the stage's centre. */
  function rel(x: number, y: number) {
    const r = stage.getBoundingClientRect();
    return { px: x - (r.left + r.width / 2), py: y - (r.top + r.height / 2) };
  }

  const pointers = new Map<number, { x: number; y: number }>();
  let pinch: { d: number; v: View; px: number; py: number } | null = null;
  let down: { x: number; y: number; t: number } | null = null;
  let lastTap: { x: number; y: number; t: number } | null = null;

  const dist = () => {
    const [a, b] = [...pointers.values()];
    return Math.hypot(a.x - b.x, a.y - b.y);
  };
  const mid = () => {
    const [a, b] = [...pointers.values()];
    return rel((a.x + b.x) / 2, (a.y + b.y) / 2);
  };

  let lastType = 'mouse';
  function pointerdown(e: PointerEvent) {
    lastType = e.pointerType;
    if (e.button !== 0) return;
    stage.setPointerCapture?.(e.pointerId);
    pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
    gesturing = true;
    if (pointers.size === 1) down = { x: e.clientX, y: e.clientY, t: e.timeStamp };
    if (pointers.size === 2) {
      down = null; // a pinch is never a swipe or a tap
      pinch = { d: dist(), v: view, ...mid() };
    }
  }
  function pointermove(e: PointerEvent) {
    const p = pointers.get(e.pointerId);
    if (!p) return;
    const dx = e.clientX - p.x, dy = e.clientY - p.y;
    pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
    if (pinch && pointers.size === 2) {
      const s = bound(pinch.v.s * (dist() / Math.max(1, pinch.d)));
      const m = mid();
      // Zoom about where the pinch started, and follow the fingers' midpoint.
      const z = zoomAt(pinch.v, s, pinch.px, pinch.py);
      set({ s: z.s, x: z.x + m.px - pinch.px, y: z.y + m.py - pinch.py });
    } else if (pointers.size === 1 && view.s > 1) {
      set({ ...view, x: view.x + dx, y: view.y + dy });
    }
  }
  function pointerup(e: PointerEvent) {
    if (!pointers.delete(e.pointerId)) return;
    if (pointers.size < 2) pinch = null;
    if (pointers.size === 0) gesturing = false;
    const d = down;
    if (!d || pointers.size > 0) return;
    down = null;
    const dx = e.clientX - d.x, dy = e.clientY - d.y;
    // A swipe: only at fit size (zoomed, a drag pans).
    if (view.s <= 1.01 && Math.abs(dx) > 60 && Math.abs(dx) > 1.5 * Math.abs(dy)) {
      onswipe?.(dx < 0 ? 1 : -1);
      return;
    }
    // A double tap (touch and pen; a mouse has dblclick).
    if (e.pointerType !== 'mouse' && Math.hypot(dx, dy) < 10) {
      const t = { x: e.clientX, y: e.clientY, t: e.timeStamp };
      if (lastTap && t.t - lastTap.t < 300 && Math.hypot(t.x - lastTap.x, t.y - lastTap.y) < 30) {
        const { px, py } = rel(t.x, t.y);
        set(toggle(view, px, py));
        lastTap = null;
      } else lastTap = t;
    }
  }
  // A cancelled touch (palm, a system gesture) is never a swipe or a tap.
  function pointercancel(e: PointerEvent) {
    pointers.delete(e.pointerId);
    if (pointers.size < 2) pinch = null;
    if (pointers.size === 0) gesturing = false;
    down = null;
    lastTap = null;
  }
  function dblclick(e: MouseEvent) {
    // Touch double taps are handled above; browsers send a dblclick for
    // them too, which would undo the zoom.
    if (lastType !== 'mouse') return;
    const { px, py } = rel(e.clientX, e.clientY);
    set(toggle(view, px, py));
  }
  // Wheel (and trackpad pinch, which arrives as a wheel with ctrlKey).
  // Not passive: the page itself must not scroll or zoom.
  function wheel(node: HTMLElement) {
    let idle: ReturnType<typeof setTimeout>;
    const on = (e: WheelEvent) => {
      e.preventDefault();
      // A wheel or trackpad pinch is a gesture: follow it without easing.
      gesturing = true;
      clearTimeout(idle);
      idle = setTimeout(() => (gesturing = false), 150);
      const { px, py } = rel(e.clientX, e.clientY);
      const k = Math.exp(-e.deltaY * (e.ctrlKey ? 0.02 : 0.002));
      set(zoomAt(view, bound(view.s * k), px, py));
    };
    node.addEventListener('wheel', on, { passive: false });
    return {
      destroy: () => {
        clearTimeout(idle);
        node.removeEventListener('wheel', on);
      }
    };
  }

  // Zoomed in past the preview's pixels: fetch the original and lay it over
  // the preview once decoded (same proportions, same box). Once asked for,
  // it stays.
  let wantOriginal = $state(false);
  let originalLoaded = $state(false);
  // (With data saver on, it is offered instead: a button fetches it.)
  let offerOriginal = $state(false);
  $effect(() => {
    if (!original || wantOriginal || !loaded || !natural || !stage) return;
    const s = view.s;
    void stageW;
    if (needsOriginal(shown().w, s, window.devicePixelRatio || 1, natural.w)) {
      if (saver) offerOriginal = true;
      else wantOriginal = true;
    }
  });

  function full(e: Event) {
    const img = e.currentTarget as HTMLImageElement;
    natural = { w: img.naturalWidth, h: img.naturalHeight };
    onsize?.(natural.w, natural.h);
    loaded = true;
  }
</script>

<div class="stage" bind:this={stage} bind:clientWidth={stageW} bind:clientHeight={stageH} use:wheel role="group" aria-label="{name}, zoom {Math.round(view.s * 100)}%"
  onpointerdown={pointerdown} onpointermove={pointermove} onpointerup={pointerup} onpointercancel={pointercancel}
  ondblclick={dblclick}>
  <div class="frame" class:still={!gesturing}
    style="transform: translate({view.x}px, {view.y}px) scale({view.s})">
    {#if thumb && !loaded}
      <!-- Decorative: the full image below carries the name. -->
      <img class="thumb" src={thumb} alt="" draggable="false" data-testid="viewer-thumb" />
    {/if}
    {#if !failed}
      <img class="full" class:shown={loaded} {src} alt={name} draggable="false" decoding="async"
        data-testid="viewer-image" onload={full} onerror={() => (failed = true)} />
    {/if}
    {#if original && wantOriginal}
      <img class="full" class:shown={originalLoaded} src={original} alt="" draggable="false" decoding="async"
        data-testid="viewer-original" onload={() => (originalLoaded = true)} />
    {/if}
  </div>
  {#if failed}
    <div class="failed" role="status">This image couldn't be shown.</div>
  {:else if offerOriginal && !wantOriginal}
    <button type="button" class="load-original" onpointerdown={(e) => e.stopPropagation()} onclick={() => (wantOriginal = true)}>Load original</button>
  {/if}
</div>

<style>
  .load-original { position: absolute; left: 50%; bottom: 16px; transform: translateX(-50%); padding: 6px 14px; border-radius: 999px;
    background: rgb(0 0 0 / .6); color: #fff; font-size: .875rem; cursor: pointer; }
  .stage { position: relative; flex: 1; min-height: 0; overflow: hidden; touch-action: none; user-select: none; cursor: zoom-in; }
  .frame { position: absolute; inset: 8px; transform-origin: center; }
  .frame.still { transition: transform .18s ease-out; }
  img { position: absolute; inset: 0; width: 100%; height: 100%; object-fit: contain; -webkit-user-drag: none; }
  /* The thumbnail has the image's proportions, so both fill the same box:
     blurry for a moment, then replaced in place. */
  .full { opacity: 0; transition: opacity .15s; }
  .full.shown { opacity: 1; }
  .failed { position: absolute; inset: auto 0 16px; text-align: center; color: #e5e7eb; text-shadow: 0 1px 2px #000; }
  @media (prefers-reduced-motion: reduce) {
    .frame.still, .full { transition: none; }
  }
</style>
