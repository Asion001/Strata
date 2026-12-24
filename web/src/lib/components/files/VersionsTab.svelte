<script lang="ts">
  // Earlier versions of one file (hashed storage keeps them on every save):
  // download, restore (the current content becomes a version) or delete.
  import { api, enc, type Schemas } from '$lib/api';
  import { bytes, when } from '$lib/format';
  import { confirmDialog } from '$lib/dialogs.svelte';
  import { toast, toastError } from '$lib/toast.svelte';
  import Button, { buttonClass } from '$lib/components/ui/button/button.svelte';
  import { cn } from '$lib/utils';
  import DownloadIcon from '@lucide/svelte/icons/download';
  import RotateCcwIcon from '@lucide/svelte/icons/rotate-ccw';
  import TrashIcon from '@lucide/svelte/icons/trash';

  type Version = Schemas['Version'];

  let {
    path,
    etag
  }: {
    /** Full path of the file. */
    path: string;
    /** The file's current version: the list reloads when it changes. */
    etag: string | null;
  } = $props();

  let versions = $state<Version[] | null>(null);
  let supported = $state(true);
  let busy = $state(false);
  let seq = 0;

  async function load() {
    const my = ++seq;
    try {
      const v: Schemas['VersionsBody'] = await api('GET', `/api/files/versions?path=${enc(path)}`);
      if (my !== seq) return;
      versions = v.versions;
      supported = v.supported;
    } catch (e) {
      if (my === seq) versions = [];
      toastError(e);
    }
  }
  $effect(() => {
    void path;
    void etag;
    load();
  });

  const url = (v: Version) => `/api/files/versions/${v.id}/content?path=${enc(path)}&download=1`;

  async function restore(v: Version) {
    const ok = await confirmDialog({
      title: 'Restore this version?',
      body: `The file goes back to how it was on ${new Date(v.mtime).toLocaleString()}. What it holds now is kept as a version.`,
      confirm: 'Restore'
    });
    if (!ok) return;
    busy = true;
    try {
      await api('POST', `/api/files/versions/${v.id}/restore?path=${enc(path)}`);
      toast('Version restored.', 'success');
    } catch (e) {
      toastError(e);
    } finally {
      busy = false;
    }
    await load();
  }

  async function del(v: Version) {
    const ok = await confirmDialog({ title: 'Delete this version?', body: 'It can’t be brought back.', confirm: 'Delete version', danger: true });
    if (!ok) return;
    busy = true;
    try {
      await api('DELETE', `/api/files/versions/${v.id}?path=${enc(path)}`);
    } catch (e) {
      toastError(e);
    } finally {
      busy = false;
    }
    await load();
  }
</script>

{#if versions === null}
  <p class="text-sm text-muted-foreground">Loading…</p>
{:else if !supported}
  <p class="text-sm text-muted-foreground">This storage keeps no earlier versions of files.</p>
{:else if !versions.length}
  <p class="text-sm text-muted-foreground">No earlier versions yet. Each time this file is saved, what it held before is kept here.</p>
{:else}
  <ul class="grid gap-2" aria-label="Earlier versions">
    {#each versions as v (v.id)}
      <li class="flex items-center gap-2 rounded-lg border border-border p-2.5 text-sm">
        <div class="min-w-0 flex-1">
          <div class="font-medium" title={v.mtime}>{when(v.mtime)}</div>
          <div class="text-xs text-muted-foreground">{bytes(v.size)} · replaced {when(v.created_at)}</div>
        </div>
        <a class={cn(buttonClass('ghost', 'icon'), 'size-8')} aria-label="Download this version" href={url(v)} download><DownloadIcon /></a>
        <Button variant="ghost" size="icon" class="size-8" aria-label="Restore this version" disabled={busy} onclick={() => restore(v)}><RotateCcwIcon /></Button>
        <Button variant="ghost" size="icon" class="size-8 text-destructive hover:text-destructive" aria-label="Delete this version" disabled={busy} onclick={() => del(v)}><TrashIcon /></Button>
      </li>
    {/each}
  </ul>
{/if}
