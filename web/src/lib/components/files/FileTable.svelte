<script lang="ts">
  import { untrack } from 'svelte';
  import type { Entry } from '$lib/api';
  import { thumbUrl } from '$lib/api';
  import { placeholderStyle } from '$lib/image/placeholders';
  import { bytes, when, join, isImage } from '$lib/format';
  import { cn } from '$lib/utils';
  import VirtualList from '$lib/VirtualList.svelte';
  import ArrowUpIcon from '@lucide/svelte/icons/arrow-up';
  import ArrowDownIcon from '@lucide/svelte/icons/arrow-down';
  import FileIcon from './FileIcon.svelte';
  import SelectAll from './SelectAll.svelte';
  import EmptyState from './EmptyState.svelte';
  import SortMenu from './SortMenu.svelte';
  import EntryCheck from './EntryCheck.svelte';
  import MoreButton from './MoreButton.svelte';
  import type { SortKey } from './listing';
  import type { FilesController } from './files.svelte';
  import { longPress } from './press';

  let { c }: { c: FilesController } = $props();
  let list = $state<VirtualList<Entry>>();
  let first = $state(0);
  let last = $state(0);
  let shown = $state(0);
  let perScreen = $state(1);
  $effect(() => {
    c.pageRows = perScreen;
  });
  const rendered = $derived(c.order.slice(first, last));
  $effect(() => {
    c.cols = 1;
    c.scrollTo = (i) => list?.scrollToIndex(i);
    return () => (c.scrollTo = null);
  });
  const menuAt = (e: Entry | null, ev: MouseEvent) => c.onContextMenu(e, ev);
  $effect.pre(() => {
    void c.sorted;
    void c.cols;
    c.noteFocus();
  });
  $effect(() => c.keepFocus());
  // A folder opens where it was left.
  // (Once it has rows: an empty list can't hold the offset.)
  const filled = $derived(c.entries.length > 0);
  $effect(() => {
    const at = c.scrollKey;
    if (filled)
      untrack(() => {
        const y = c.scrolls.get(at) ?? 0;
        list?.setScroll(y);
        c.scrolledTo(Math.ceil(y / 52));
      });
  });
</script>

<svelte:document onpointerdown={c.onPointerDown} />

{#snippet sortHead(key: SortKey, label: string, cls: string)}
  <div role="columnheader" class={cls} aria-sort={c.sort.key === key ? (c.sort.desc ? 'descending' : 'ascending') : 'none'}>
    <button type="button" class="inline-flex items-center gap-1 rounded-sm hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring" onclick={() => c.sortBy(key)}>
      {label}
      {#if c.sort.key === key}
        {#if c.sort.desc}<ArrowDownIcon class="size-3.5" />{:else}<ArrowUpIcon class="size-3.5" />{/if}
      {/if}
    </button>
  </div>
{/snippet}

<!-- One tab stop: the focused row (arrows move, Space selects, Enter opens,
     Shift+F10 or a right-click for its menu; see `?`). -->
<div class="flex min-h-0 flex-1 flex-col" role="grid" aria-label="Files" aria-multiselectable="true" aria-rowcount={c.sorted.length + 1}>
  <div role="row" aria-rowindex={1} class="flex h-9 shrink-0 items-center gap-3 border-b border-border px-4 text-xs font-medium text-muted-foreground">
    <div role="columnheader" class={cn('flex w-4 justify-center', !c.selection.size && '[@media(hover:none)]:hidden')}><SelectAll {c} /></div>
    <div class="w-7 max-sm:hidden" aria-hidden="true"></div>
    <!-- (On a phone the sort menu says it, once.) -->
    {@render sortHead('name', 'Name', 'flex-1 max-sm:hidden')}
    <div class="flex-1 sm:hidden" aria-hidden="true"></div>
    {@render sortHead('size', 'Size', 'hidden w-20 justify-end text-right sm:flex')}
    {@render sortHead('mtime', 'Modified', 'hidden w-28 justify-end text-right md:flex')}
    <SortMenu {c} class="sm:hidden" />
    <div class="w-8 max-sm:hidden" aria-hidden="true"></div>
  </div>
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <!-- (Focusable, as the grid is: a click on blank space keeps the keys here.) -->
  <div class="relative min-h-0 flex-1 outline-none" tabindex="-1" onkeydown={c.onListKeys} oncontextmenu={(ev) => menuAt(null, ev)} onfocusin={() => (c.listFocused = true)} onfocusout={c.onListFocusOut}>
    {#if c.entries.length === 0}
      <EmptyState {c} />
    {/if}
    <VirtualList bind:this={list} bind:first bind:last bind:shown bind:perScreen items={c.sorted} key={(e) => e.name} rowHeight={52} class="max-sm:pb-24" onscrolled={(y) => c.scrolls.set(c.scrollKey, y)}>
      {#snippet row(e: Entry, i: number)}
        {@const on = c.selection.has(e.name)}
        <!-- Keys are on the list (onListKeys); this is the mouse's way in. -->
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <div role="row" data-entry={e.name} tabindex={c.isTabStop(e.name, rendered, c.order[shown]) ? 0 : -1} aria-rowindex={i + 2} aria-selected={on}
          class={cn('group flex h-[52px] cursor-default items-center gap-3 border-b border-border px-4 outline-none select-none [-webkit-touch-callout:none] hover:bg-accent/70 focus-visible:bg-accent/70 focus-visible:shadow-[inset_0_0_0_2px_var(--ring)]', on && 'bg-primary/10 hover:bg-primary/15 focus-visible:bg-primary/15', e.offline && 'opacity-50', c.menu?.kind === 'entry' && c.menu.e.name === e.name && 'bg-accent')}
          onfocusin={() => (c.focus = e.name)}
          onclick={(ev) => c.activate(e, ev)}
          oncontextmenu={(ev) => menuAt(e, ev)}
          use:longPress={(x, y) => c.openMenuAt(e, { x, y })}>
          <!-- (On touch, checkboxes show once something is selected: long-press for Select.) -->
          <div role="cell" class={cn('flex w-4 justify-center', !c.selection.size && '[@media(hover:none)]:hidden')}><EntryCheck {c} {e} /></div>
          <div role="cell" class="grid size-7 place-items-center">
            {#if !e.is_dir && isImage(e.name)}
              <img loading="lazy" src={thumbUrl(join(c.listedPath, e.name), e.etag)} alt="" class="size-7 rounded object-cover"
                  style={placeholderStyle(c.placeholders.get(e.name))} />
            {:else}<FileIcon entry={e} class="size-6" />{/if}
          </div>
          <div role="cell" class="flex min-w-0 flex-1 flex-col">
            <button type="button" tabindex="-1" class="truncate rounded-sm text-left text-foreground hover:underline"
              onclick={(ev) => { ev.stopPropagation(); c.activate(e, ev); }}>{e.name}</button>
            <span class="truncate text-xs text-muted-foreground sm:hidden">
              {e.mount_id ? (e.offline ? 'Mount · offline' : 'Mount') : e.is_dir ? 'Folder' : bytes(e.size)} · {when(e.mtime)}
            </span>
            {#if e.mount_id}<span class="hidden text-xs text-muted-foreground sm:block">{e.offline ? 'Mount · offline' : 'Mount'}</span>{/if}
          </div>
          <div role="cell" class="hidden w-20 text-right text-sm text-muted-foreground tabular-nums sm:block">{e.is_dir ? '' : bytes(e.size)}</div>
          <div role="cell" class="hidden w-28 text-right text-sm text-muted-foreground md:block">{when(e.mtime)}</div>
          <div role="cell"><MoreButton {c} {e} /></div>
        </div>
      {/snippet}
    </VirtualList>
  </div>
</div>
