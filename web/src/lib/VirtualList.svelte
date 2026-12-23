<script lang="ts" generics="T">
  // Renders only the rows in view, so folders with 100k entries stay fast.
  import type { Snippet } from 'svelte';

  let {
    items,
    rowHeight = 52,
    row,
    first = $bindable(0),
    last = $bindable(0),
    shown = $bindable(0),
    perScreen = $bindable(1),
    key,
    onscrolled,
    class: className = ''
  }: {
    items: T[];
    rowHeight?: number;
    row: Snippet<[T, number]>;
    /** The rendered rows, from `first` up to (not including) `last`. */
    first?: number;
    last?: number;
    /** The first row in view (rendered rows above it are out of sight). */
    shown?: number;
    /** How many rows fit in view (a page for PageUp/PageDown). */
    perScreen?: number;
    /** What identifies a row, so its element (and focus) follows it when rows
     *  shift. Default: its index. */
    key?: (item: T) => unknown;
    /** After each scroll, with the new offset. */
    onscrolled?: (top: number) => void;
    /** For the scrolling element (room at the end, say). */
    class?: string;
  } = $props();
  let viewport: HTMLDivElement;
  let scrollTop = $state(0);
  let height = $state(600);
  const overscan = 8;
  let start = $derived(Math.max(0, Math.floor(scrollTop / rowHeight) - overscan));
  let end = $derived(Math.min(items.length, Math.ceil((scrollTop + height) / rowHeight) + overscan));
  $effect(() => {
    first = start;
    last = end;
    shown = Math.min(Math.max(0, items.length - 1), Math.round(scrollTop / rowHeight));
    perScreen = Math.max(1, Math.floor(height / rowHeight));
  });

  /** Scroll just enough to show the row at `i` (rendered on the next tick). */
  export function scrollToIndex(i: number) {
    const top = i * rowHeight;
    if (top < viewport.scrollTop) viewport.scrollTop = top;
    else if (top + rowHeight > viewport.scrollTop + height) viewport.scrollTop = top + rowHeight - height;
    scrollTop = viewport.scrollTop;
  }

  /** Scroll to an offset (one saved from `onscrolled`). */
  export function setScroll(top: number) {
    viewport.scrollTop = top;
    scrollTop = viewport.scrollTop;
  }
</script>

<div class="viewport {className}" bind:this={viewport} bind:clientHeight={height} onscroll={(e) => { scrollTop = e.currentTarget.scrollTop; onscrolled?.(scrollTop); }}>
  <div style="height: {items.length * rowHeight}px; position: relative;">
    {#each items.slice(start, end) as item, i (key ? key(item) : start + i)}
      <div class="slot" style="top: {(start + i) * rowHeight}px; height: {rowHeight}px">
        {@render row(item, start + i)}
      </div>
    {/each}
  </div>
</div>

<style>
  .viewport { overflow-y: auto; height: 100%; contain: strict; -webkit-overflow-scrolling: touch; }
  .slot { position: absolute; left: 0; right: 0; }
</style>
