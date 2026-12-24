<script lang="ts">
  // An empty folder (or one still loading): what to do next, or a shimmer
  // of rows while the first answer is on its way.
  import FolderOpenIcon from '@lucide/svelte/icons/folder-open';
  import type { FilesController } from './files.svelte';

  let { c }: { c: FilesController } = $props();
</script>

{#if c.entries.length === 0}
  {#if c.loading}
    <!-- (Only once the wait is noticeable: a fast answer shows no flicker.) -->
    <div class="skeleton absolute inset-x-0 top-0 grid gap-px" aria-hidden="true" data-testid="skeleton">
      {#each { length: 6 } as _, i (i)}
        <div class="flex h-[52px] items-center gap-3 px-4">
          <div class="size-7 rounded bg-muted"></div>
          <div class="h-3 rounded bg-muted" style:width="{40 + ((i * 23) % 35)}%"></div>
        </div>
      {/each}
    </div>
  {:else}
    <div class="absolute inset-x-0 top-12 grid justify-items-center gap-2 px-6 text-center text-muted-foreground">
      <FolderOpenIcon class="size-10 opacity-60" aria-hidden="true" />
      <p class="font-medium text-foreground">This folder is empty</p>
      <p class="text-sm"><span class="sm:hidden">Tap + to add files or take a photo.</span><span class="max-sm:hidden">Drop files here or press Upload.</span></p>
    </div>
  {/if}
{/if}

<style>
  .skeleton { opacity: 0; animation: show 0.2s 0.3s forwards, pulse 1.5s 0.5s ease-in-out infinite; }
  @keyframes show { to { opacity: 1; } }
  @keyframes pulse { 50% { opacity: 0.5; } }
  @media (prefers-reduced-motion: reduce) { .skeleton { animation: show 0s 0.3s forwards; } }
</style>
