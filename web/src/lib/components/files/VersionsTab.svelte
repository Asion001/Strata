<script lang="ts">
  // Earlier versions of one file: those Strata keeps on hashed storage
  // (every save; download, restore, delete) and those the storage keeps
  // itself on raw folders (snapshots, S3 object versions; download and
  // restore only).
  import { api, ApiError, enc, type Schemas } from '$lib/api';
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
  let keeper = $state<Schemas['VersionsBody']['keeper']>(null);
  /** The file's version when the list loaded: a restore's If-Match. */
  let current = $state<string | null>(null);
  let busy = $state(false);
  let seq = 0;

  /** Loads the list; false if that failed (or a newer load took over). */
  async function load(): Promise<boolean> {
    const my = ++seq;
    try {
      const v: Schemas['VersionsBody'] = await api('GET', `/api/files/versions?path=${enc(path)}`);
      if (my !== seq) return false;
      versions = v.versions;
      supported = v.supported;
      keeper = v.keeper;
      current = v.etag;
      return true;
    } catch (e) {
      if (my === seq) versions = [];
      toastError(e);
      return false;
    }
  }

  /** BLAKE3 (hex) of what the file holds now, if it is still at `tag`
   * ('moved' if not) and small enough for the server to compare, 5 MB
   * ('big' if not). */
  async function hashNow(tag: string): Promise<string | 'moved' | 'big'> {
    const r = await fetch(`/api/files/content?path=${enc(path)}`, { headers: { 'x-strata': '1' }, credentials: 'same-origin' });
    const size = Number(r.headers.get('content-length') ?? Infinity);
    const why = !r.ok ? null : r.headers.get('etag') !== tag ? 'moved' : !(size <= 5 * 1024 * 1024) ? 'big' : '';
    if (why !== '') {
      r.body?.cancel().catch(() => {});
      if (why === null) throw new ApiError(r.status, 'couldn’t read the file to compare it; try again');
      return why;
    }
    const bytes = new Uint8Array(await r.arrayBuffer());
    const { createBLAKE3 } = await import('hash-wasm');
    const h = await createBLAKE3();
    h.init();
    h.update(bytes);
    return h.digest('hex');
  }
  $effect(() => {
    void path;
    void etag;
    load();
  });

  const id = (v: Version) => encodeURIComponent(v.id);
  const url = (v: Version) => `/api/files/versions/${id(v)}/content?path=${enc(path)}&download=1`;

  /** What a restore does to the content the file has now. */
  const replaced = (v: Version) =>
    v.source === 'strata' ? 'What it holds now is kept as a version.' : v.source === 's3' ? 'The bucket keeps what it holds now as a version.' : 'What it holds now is replaced; older snapshots stay as they are.';

  const detail = (v: Version) =>
    v.source === 'snapshot' ? `snapshot ${v.label ?? ''} · taken ${when(v.created_at)}` : v.source === 's3' ? `S3 version · replaced ${when(v.created_at)}` : `replaced ${when(v.created_at)}`;

  async function restore(v: Version) {
    const ok = await confirmDialog({
      title: 'Restore this version?',
      body: `The file goes back to how it was on ${new Date(v.mtime).toLocaleString()}. ${replaced(v)}`,
      confirm: 'Restore'
    });
    if (!ok) return;
    busy = true;
    const url = `/api/files/versions/${id(v)}/restore?path=${enc(path)}`;
    try {
      // Only over the content this list was loaded with.
      const seen = current;
      try {
        await api('POST', url, undefined, seen ? { headers: { 'if-match': seen } } : undefined);
      } catch (e) {
        if (!(e instanceof ApiError && e.status === 412) || !seen) throw e;
        // It changed since the list loaded, or this storage's dates can't
        // tell whether it did: look again, and compare by content.
        if (!(await load()) || !current) throw e;
        const now = current;
        const sure = (title: string, body: string) => confirmDialog({ title, body, confirm: 'Restore anyway', danger: true });
        if (now !== seen && !(await sure('The file changed', 'It changed since this list loaded. Restoring replaces what it holds now.'))) return;
        const hash = await hashNow(now);
        const moving = new ApiError(412, 'the file keeps changing; look at it and try again');
        if (hash === 'moved') throw moving;
        if (hash !== 'big') {
          await api('POST', url, undefined, { headers: { 'if-match': now, 'x-strata-base-hash': hash } });
        } else {
          // Too big to compare by content: by version where the storage
          // can tell, else only if told to.
          try {
            await api('POST', url, undefined, { headers: { 'if-match': now } });
          } catch (e) {
            if (!(e instanceof ApiError && e.status === 412)) throw e;
            // Refused by version: changed again, or this storage can't tell.
            if (!(await load())) throw e;
            if (current !== now) throw moving;
            if (!(await sure('Restore without checking?', 'This storage can’t tell whether the file changes meanwhile, and it is too big to compare. Restoring replaces what it holds now.'))) return;
            await api('POST', url);
          }
        }
      }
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
      await api('DELETE', `/api/files/versions/${id(v)}?path=${enc(path)}`);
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
  <p class="text-sm text-muted-foreground">
    {#if keeper === 'snapshot'}No snapshot holds an earlier version of this file.{:else if keeper === 's3'}The bucket keeps no earlier versions of this file yet.{:else}No earlier versions yet. Each time this file is saved, what it held before is kept here.{/if}
  </p>
{:else}
  <ul class="grid gap-2" aria-label="Earlier versions">
    {#each versions as v (v.id)}
      <li class="flex items-center gap-2 rounded-lg border border-border p-2.5 text-sm">
        <div class="min-w-0 flex-1">
          <div class="font-medium" title={v.mtime}>{when(v.mtime)}</div>
          <div class="truncate text-xs text-muted-foreground">{bytes(v.size)} · {detail(v)}</div>
        </div>
        <a class={cn(buttonClass('ghost', 'icon'), 'size-8')} aria-label="Download this version" href={url(v)} download><DownloadIcon /></a>
        <Button variant="ghost" size="icon" class="size-8" aria-label="Restore this version" disabled={busy} onclick={() => restore(v)}><RotateCcwIcon /></Button>
        {#if v.source === 'strata'}
          <Button variant="ghost" size="icon" class="size-8 text-destructive hover:text-destructive" aria-label="Delete this version" disabled={busy} onclick={() => del(v)}><TrashIcon /></Button>
        {/if}
      </li>
    {/each}
  </ul>
{/if}
