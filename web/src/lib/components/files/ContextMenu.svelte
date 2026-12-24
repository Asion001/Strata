<script lang="ts">
  // The actions menu: anchored where it was opened (a right-click, the ⋯
  // button, Shift+F10) on screens with a pointer, a bottom sheet on touch
  // screens. For one item, for the selection, or for the folder itself.
  import { tick } from 'svelte';
  import { contentUrl } from '$lib/api';
  import { join, isTextName } from '$lib/format';
  import { cn } from '$lib/utils';
  import FileIcon from './FileIcon.svelte';
  import { place } from './keyboard';
  import type { FilesController } from './files.svelte';

  let { c }: { c: FilesController } = $props();

  const mac = typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform);
  let el = $state<HTMLElement | null>(null);
  let pos = $state<{ left: number; top: number } | null>(null);
  // Touch screens (no hover): a sheet from the bottom, easier to reach.
  let sheet = $state(typeof matchMedia !== 'undefined' && matchMedia('(hover: none)').matches);

  // When it opened: a long press can bring the browser's own menu event
  // right after, which must not close it again.
  let openedAt = 0;
  // (Phones mostly can't pick a folder to upload.)
  const folderUpload = typeof document !== 'undefined' && 'webkitdirectory' in document.createElement('input') && !/iPhone|iPad|Android/.test(navigator.userAgent);
  const items = () => [...(el?.querySelectorAll<HTMLElement>('[role^="menuitem"]') ?? [])];

  // Placed once its size is known, then the first item takes focus.
  $effect(() => {
    const m = c.menu;
    if (!m || !el) return void (pos = null);
    sheet = matchMedia('(hover: none)').matches;
    openedAt = performance.now();
    const r = el.getBoundingClientRect();
    pos = place(m.x, m.y, r.width, r.height, window.innerWidth, window.innerHeight);
    // (Once shown: a hidden element can't take focus.)
    void tick().then(() => items()[0]?.focus({ preventScroll: true }));
  });

  /** Act, with focus back on the item first (a dialog then returns it
   *  there), then close. (In that order: the action's item is read from
   *  the open menu.) */
  const run = (fn: () => unknown) => () => {
    c.returnFocus();
    void fn();
    c.menu = null;
  };

  function onkeydown(ev: KeyboardEvent) {
    // (Keys stay in the menu: the list behind doesn't move.)
    ev.stopPropagation();
    const all = items();
    const at = all.indexOf(document.activeElement as HTMLElement);
    const go = (i: number) => {
      ev.preventDefault();
      all[(i + all.length) % all.length]?.focus();
    };
    if (ev.key === 'ArrowDown') go(at + 1);
    else if (ev.key === 'ArrowUp') go(at < 0 ? -1 : at - 1);
    else if (ev.key === 'Home') go(0);
    else if (ev.key === 'End') go(-1);
    else if (ev.key === 'Escape' || ev.key === 'Tab' || (ev.key === 'F10' && ev.shiftKey) || ev.key === 'ContextMenu') {
      if (ev.key !== 'Escape' && ev.key !== 'Tab') c.menuKeyAt = performance.now();
      ev.preventDefault();
      c.closeMenu();
    } else if (ev.key.length === 1 && ev.key !== ' ' && !ev.ctrlKey && !ev.metaKey && !ev.altKey) {
      // A letter: the next item that starts with it.
      const k = ev.key.toLowerCase();
      for (let n = 1; n <= all.length; n++) {
        const i = (at + n) % all.length;
        if (all[i].textContent?.trim().toLowerCase().startsWith(k)) return go(i);
      }
    }
  }
</script>

{#snippet item(label: string, fn: () => unknown, keys?: string, danger = false)}
  <button type="button" role="menuitem" tabindex="-1" class={cn('item', danger && 'danger')} onclick={run(fn)}>
    <span>{label}</span>{#if keys && !sheet}<kbd aria-hidden="true">{keys}</kbd>{/if}
  </button>
{/snippet}
{#snippet sep()}<div role="separator" class="my-1 h-px bg-border"></div>{/snippet}

{#if c.menu}
  {@const m = c.menu}
  <!-- Anywhere outside closes it; a right-click there too. -->
  <div class={cn('fixed inset-0 z-30', sheet && 'bg-black/35')} role="presentation"
    onclick={() => c.closeMenu()} oncontextmenu={(ev) => { ev.preventDefault(); if (performance.now() - openedAt > 700) c.closeMenu(); }}></div>
  <div bind:this={el} role="menu" tabindex="-1"
    aria-label={m.kind === 'entry' ? `Actions for ${m.e.name}` : m.kind === 'selection' ? `Actions for ${c.selection.size} items` : 'Folder actions'}
    class={cn(
      'fixed z-30 grid min-w-56 gap-px border border-border bg-popover p-1 text-sm text-popover-foreground shadow-lg outline-none',
      sheet ? 'inset-x-0 bottom-0 max-h-[85dvh] overflow-y-auto rounded-t-xl p-2 pb-[max(0.75rem,env(safe-area-inset-bottom))]' : 'max-h-[calc(100dvh-1rem)] max-w-80 overflow-y-auto rounded-lg',
      !sheet && !pos && 'invisible'
    )}
    style:left={!sheet && pos ? `${pos.left}px` : undefined}
    style:top={!sheet && pos ? `${pos.top}px` : undefined}
    {onkeydown}
    oncontextmenu={(ev) => ev.preventDefault()}>
    {#if sheet}<div class="mx-auto mb-1.5 h-1 w-10 shrink-0 rounded-full bg-border" aria-hidden="true"></div>{/if}
    {#if m.kind === 'entry'}
      {@const e = m.e}
      {#if sheet}<div class="flex items-center gap-2 px-2.5 pt-1.5 pb-2.5"><FileIcon entry={e} class="size-5" /><b class="truncate">{e.name}</b></div>{/if}
      {@render item('Open', () => c.open(e), 'Enter')}
      <!-- (On touch, where rows show no checkbox until something is selected.) -->
      {#if sheet}{@render item(c.selection.has(e.name) ? 'Unselect' : 'Select', () => c.selection.toggle(e.name))}{/if}
      {#if !e.is_dir}
        <a role="menuitem" tabindex="-1" class="item" href={contentUrl(join(c.listedPath, e.name), true)} onclick={() => c.closeMenu()}><span>Download</span></a>
      {/if}
      {@render item('Details', () => c.showDetails(e), mac ? '⌘I' : 'Alt+Enter')}
      {@render sep()}
      {#if !e.mount_id}
        {#if !e.is_dir && isTextName(e.name)}{@render item('Edit', () => c.edit(e))}{/if}
        {@render item('Rename', () => c.rename(e), 'F2')}
        {@render item('Move…', () => c.moveTo(e))}
      {/if}
      {@render item('Copy…', () => c.moveTo(e, true))}
      {#if !e.mount_id}{@render item('Duplicate', () => c.duplicate(e))}{/if}
      {@render item('Share link…', () => c.share(e))}
      {#if !e.is_dir}
        {@const on = c.pinned.has(join(c.listedPath, e.name))}
        <button type="button" role="menuitemcheckbox" tabindex="-1" aria-checked={on} class="item" onclick={run(() => c.togglePin(e))}>
          <span>Keep offline</span>{#if on}<span aria-hidden="true">✓</span>{/if}
        </button>
      {/if}
      {@render sep()}
      {#if e.mount_id}
        <a role="menuitem" tabindex="-1" class="item" href="/mounts" onclick={() => c.closeMenu()}><span>Manage mount…</span></a>
      {:else}
        <!-- (The keys delete this item only when nothing is selected.) -->
        {@const keys = !c.selection.size}
        {@render item('Delete', () => c.remove(e), keys ? (mac ? '⌘⌫' : 'Del') : undefined, true)}
        {#if c.mount?.trash}{@render item('Delete permanently', () => c.remove(e, true), keys ? (mac ? '⇧⌘⌫' : '⇧Del') : undefined, true)}{/if}
      {/if}
    {:else if m.kind === 'selection'}
      {@const mounts = c.picked.filter((x) => x.mount_id).length}
      <div class="px-2.5 pt-1.5 pb-2 text-xs font-medium text-muted-foreground">{c.selection.size} selected</div>
      {#if mounts < c.picked.length}{@render item('Move…', () => c.transferPicked(false))}{/if}
      {@render item('Copy…', () => c.transferPicked(true))}
      {#if mounts < c.picked.length}
        {@render sep()}
        {@render item('Delete', () => c.removeItems(c.picked), mac ? '⌘⌫' : 'Del', true)}
        {#if c.mount?.trash}{@render item('Delete permanently', () => c.removeItems(c.picked, true, true), mac ? '⇧⌘⌫' : '⇧Del', true)}{/if}
      {/if}
    {:else}
      {@render item('Upload files…', () => c.chooseFiles?.())}
      {#if sheet}{@render item('Take a photo or video…', () => c.takePhoto?.())}{/if}
      {#if folderUpload}{@render item('Upload a folder…', () => c.chooseFolder?.())}{/if}
      {@render item('New folder', c.newFolder)}
      {#if c.sorted.length}
        {@render sep()}
        <!-- (The keys clear a full selection: no hint then.) -->
        {@render item('Select all', () => c.selection.selectAll(c.order), c.order.every((n) => c.selection.has(n)) ? undefined : mac ? '⌘A' : 'Ctrl+A')}
      {/if}
    {/if}
  </div>
{/if}

<style>
  .item {
    display: flex; width: 100%; align-items: center; justify-content: space-between; gap: 1.5rem;
    padding: 0.4375rem 0.625rem; border-radius: calc(var(--radius) - 4px);
    text-align: left; color: inherit; cursor: default; outline: none;
  }
  /* Touch: bigger targets. */
  @media (hover: none) { .item { padding: 0.75rem 0.625rem; } }
  /* Scoped styles beat utilities, so the colour lives here. */
  .item.danger { color: var(--destructive); }
  .item:hover, .item:focus-visible { background: var(--hover); }
  kbd { font-family: inherit; font-size: 0.75rem; color: var(--muted-foreground); }
</style>
