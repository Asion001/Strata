<script lang="ts">
  import { untrack } from 'svelte';
  import type { Entry } from '$lib/api';
  import { thumbUrl } from '$lib/api';
  import { placeholderStyle } from '$lib/image/placeholders';
  import { bytes, join, isImage } from '$lib/format';
  import { cn } from '$lib/utils';
  import VirtualList from '$lib/VirtualList.svelte';
  import FileIcon from './FileIcon.svelte';
  import SelectAll from './SelectAll.svelte';
  import EmptyState from './EmptyState.svelte';
  import SortMenu from './SortMenu.svelte';
  import EntryCheck from './EntryCheck.svelte';
  import MoreButton from './MoreButton.svelte';
  import type { FilesController } from './files.svelte';
  import { longPress } from './press';

  let { c }: { c: FilesController } = $props();
  let list = $state<VirtualList<Entry[]>>();
  let first = $state(0);
  let last = $state(0);
  let shown = $state(0);
  let perScreen = $state(1);
  $effect(() => {
    c.pageRows = perScreen;
  });
  // As many columns as fit, rendered as virtual rows.
  let width = $state(0);
  const cols = $derived(Math.max(2, Math.floor((width - 16) / 172)));
  const rows = $derived(Array.from({ length: Math.ceil(c.sorted.length / cols) }, (_, i) => c.sorted.slice(i * cols, i * cols + cols)));
  const rendered = $derived(c.order.slice(first * cols, last * cols));
  $effect(() => {
    const n = cols;
    c.cols = n;
    c.scrollTo = (i) => list?.scrollToIndex(Math.floor(i / n));
    return () => {
      c.scrollTo = null;
      c.cols = 1;
    };
  });
  const menuAt = (e: Entry | null, ev: MouseEvent) => c.onContextMenu(e, ev);
  $effect.pre(() => {
    void c.sorted;
    // (This view's own columns: c.cols follows them only after the re-render.)
    void cols;
    c.noteFocus();
  });
  $effect(() => c.keepFocus());
  // A folder opens where it was left.
  // (Once the width is known, and there are rows: with the fallback columns
  // the rows, and so the offset, would be wrong; an empty list can't hold it.)
  const ready = $derived(width > 0 && c.entries.length > 0);
  $effect(() => {
    const at = c.scrollKey;
    if (ready)
      untrack(() => {
        const y = c.scrolls.get(at) ?? 0;
        list?.setScroll(y);
        c.scrolledTo(Math.ceil(y / 196) * cols);
      });
  });
</script>

<svelte:document onpointerdown={c.onPointerDown} />

<div class="flex h-9 shrink-0 items-center gap-3 border-b border-border px-4 text-xs font-medium text-muted-foreground">
  <SelectAll {c} class={cn(!c.selection.size && '[@media(hover:none)]:hidden')} />
  <span class="mr-auto">{c.sorted.length} items</span>
  <SortMenu {c} />
</div>
<!-- One tab stop: the focused card (arrows move, Space selects, Enter opens,
     Shift+F10 or a right-click for its menu; see `?`). -->
<div class="relative min-h-0 flex-1 outline-none" bind:clientWidth={width} role="grid" tabindex="-1" aria-label="Files" aria-multiselectable="true" aria-rowcount={rows.length}
  onkeydown={c.onListKeys} oncontextmenu={(ev) => menuAt(null, ev)} onfocusin={() => (c.listFocused = true)} onfocusout={c.onListFocusOut}>
  {#if c.entries.length === 0}
    <EmptyState {c} />
  {/if}
  <VirtualList bind:this={list} bind:first bind:last bind:shown bind:perScreen items={rows} rowHeight={196} class="max-sm:pb-24" onscrolled={(y) => c.scrolls.set(c.scrollKey, y)}>
    {#snippet row(items: Entry[], r: number)}
      <div role="row" aria-rowindex={r + 1} class="grid gap-3 px-4 pt-3" style:grid-template-columns="repeat({cols}, minmax(0, 1fr))">
        {#each items as e (e.name)}
          {@const on = c.selection.has(e.name)}
          <!-- Keys are on the grid (onListKeys); this is the mouse's way in. -->
          <!-- svelte-ignore a11y_click_events_have_key_events -->
          <div role="gridcell" data-entry={e.name} tabindex={c.isTabStop(e.name, rendered, c.order[shown * cols]) ? 0 : -1} aria-selected={on} aria-label={e.name}
            class={cn('group relative flex h-[184px] flex-col overflow-hidden rounded-lg border border-border bg-card outline-none select-none [-webkit-touch-callout:none] hover:border-ring/60 focus-visible:ring-2 focus-visible:ring-ring', on && 'border-primary ring-2 ring-primary/40', c.menu?.kind === 'entry' && c.menu.e.name === e.name && 'border-ring')}
            onfocusin={() => (c.focus = e.name)}
            onclick={(ev) => c.activate(e, ev)}
            oncontextmenu={(ev) => menuAt(e, ev)}
            use:longPress={(x, y) => c.openMenuAt(e, { x, y })}>
            <div class="grid min-h-0 flex-1 place-items-center bg-muted/60">
              {#if !e.is_dir && isImage(e.name)}
                <img loading="lazy" src={thumbUrl(join(c.listedPath, e.name), e.etag)} alt="" class="size-full object-cover"
                  style={placeholderStyle(c.placeholders.get(e.name))} />
              {:else}<FileIcon entry={e} class="size-14" />{/if}
            </div>
            <div class="flex items-center gap-1 px-2.5 py-2">
              <div class="flex min-w-0 flex-1 flex-col">
                <button type="button" tabindex="-1" class="truncate rounded-sm text-left text-sm font-medium text-foreground"
                  onclick={(ev) => { ev.stopPropagation(); c.activate(e, ev); }}>{e.name}</button>
                <span class="truncate text-xs text-muted-foreground">{e.mount_id ? (e.offline ? 'Mount · offline' : 'Mount') : e.is_dir ? 'Folder' : bytes(e.size)}</span>
              </div>
              <MoreButton {c} {e} class="-mr-1" />
            </div>
            <EntryCheck {c} {e} class={cn('absolute top-2 left-2 size-5 rounded opacity-0 group-hover:opacity-100 focus-visible:opacity-100 [@media(hover:none)]:hidden', (on || c.selection.size) && 'opacity-100 [@media(hover:none)]:block')} />
          </div>
        {/each}
      </div>
    {/snippet}
  </VirtualList>
</div>
