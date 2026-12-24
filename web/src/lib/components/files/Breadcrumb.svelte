<script lang="ts">
  // Where you are. On a phone: back to the parent, and this folder's name.
  // Wider: the whole path, with the middle of a deep one folded into "…".
  import ChevronRightIcon from '@lucide/svelte/icons/chevron-right';
  import ChevronLeftIcon from '@lucide/svelte/icons/chevron-left';
  import type { FilesController } from './files.svelte';

  let { c }: { c: FilesController } = $props();
  const href = (p: string) => `/?p=${encodeURIComponent(p)}`;
  // (Deep paths keep the first and the last two; the rest open on "…".)
  let unfolded = $state(false);
  const folded = $derived(!unfolded && c.crumbs.length > 4);
  const shown = $derived(folded ? [c.crumbs[0], ...c.crumbs.slice(-2)] : c.crumbs);
  $effect(() => {
    void c.path;
    unfolded = false;
  });
  const parent = $derived(c.crumbs.length > 1 ? c.crumbs[c.crumbs.length - 2] : null);
  const here = $derived(c.crumbs.at(-1));
</script>

<nav aria-label="Folder path" class="flex min-w-0 items-center gap-1 text-sm sm:flex-wrap">
  <!-- Phone -->
  <div class="flex min-w-0 flex-1 items-center gap-1 sm:hidden">
    {#if here}
      <a href={href(parent?.path ?? '')} class="-ml-1.5 grid size-9 shrink-0 place-items-center rounded-md text-muted-foreground hover:bg-accent hover:text-foreground"
        aria-label="Back to {parent?.name ?? 'Home'}"><ChevronLeftIcon class="size-5" /></a>
      <h1 class="truncate text-base font-semibold" aria-current="page">{here.name}</h1>
    {:else}
      <h1 class="px-1.5 py-1 text-base font-semibold" aria-current="page">Home</h1>
    {/if}
  </div>
  <!-- Wider -->
  <a href="/?p=" class="rounded-md px-1.5 py-1 font-medium text-foreground hover:bg-accent max-sm:hidden">Home</a>
  {#each shown as cr, i (cr.path)}
    <ChevronRightIcon class="size-4 shrink-0 text-muted-foreground max-sm:hidden" aria-hidden="true" />
    {#if folded && i === 1}
      <button type="button" class="rounded-md px-1.5 py-1 font-medium text-muted-foreground hover:bg-accent hover:text-foreground max-sm:hidden"
        aria-label="Show the whole path" title={c.crumbs.slice(1, -2).map((x) => x.name).join(' / ')} onclick={() => (unfolded = true)}>…</button>
      <ChevronRightIcon class="size-4 shrink-0 text-muted-foreground max-sm:hidden" aria-hidden="true" />
    {/if}
    <a href={href(cr.path)} class="max-w-48 truncate rounded-md px-1.5 py-1 font-medium text-foreground hover:bg-accent max-sm:hidden"
      aria-current={cr.path === here?.path ? 'page' : undefined}>{cr.name}</a>
  {/each}
  {#if c.mount && c.mount.path !== ''}
    <span class="ml-1 shrink-0 rounded-full border border-border px-2 py-0.5 text-xs text-muted-foreground max-sm:max-w-32 max-sm:truncate" title="Mounted from {c.mount.connection_name}">{c.mount.mode} · {c.mount.connection_name}{c.mount.offline ? ' · offline' : ''}</span>
  {/if}
</nav>
