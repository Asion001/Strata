<script lang="ts">
  // Text/code editor with conflict-safe saves:
  // - loads the file with its ETag, saves with If-Match (412 -> conflict dialog);
  // - autosaves unsaved drafts to IndexedDB every 2 s, offers them back on reopen;
  // - keeps the file's line endings and trailing newline;
  // - Ctrl/Cmd+S saves; leaving with unsaved changes asks first.
  import { onDestroy, onMount, untrack } from 'svelte';
  import { beforeNavigate, goto } from '$app/navigation';
  import { confirmDialog, dialogs } from '$lib/dialogs.svelte';
  import { toast } from '$lib/toast.svelte';
  import { contentUrl } from '$lib/api';
  import { join, parent } from '$lib/format';
  import { MAX_EDIT_BYTES, MAX_VIEW_BYTES, conflictName, decodeUtf8, fromEditor, looksBinary, toEditor, type Eol } from './textio';
  import {
    clearAfterSave,
    markOfferSeen,
    offerSeen,
    clearTabDraft,
    draftKey,
    expireDrafts,
    DRAFT_TOUCH_MS,
    isSignedIn,
    touchTabDraft,
    hasTabDraft,
    AUTH_KEY,
    listDrafts,
    saveTabDraft,
    type Draft
  } from './drafts';
  import { createBLAKE3 } from 'hash-wasm';

  let {
    path,
    userId,
    mountId,
    onclose
  }: { path: string; userId: number; mountId: number | null; onclose: () => void } = $props();

  // One editor instance per file: the parent re-creates it ({#key}) when
  // the path changes, so these never go stale.
  const name = $derived(path.slice(path.lastIndexOf('/') + 1));
  const isMarkdown = $derived(/\.(md|markdown)$/i.test(name));
  // The mount the file was opened from: the page's mount follows the folder
  // being browsed and may change while this editor is open.
  const openedMount = untrack(() => mountId);
  const key = $derived(draftKey(userId, openedMount, path));

  let host: HTMLDivElement;
  let diffHost = $state<HTMLDivElement>();
  let editor: Awaited<ReturnType<typeof import('./cm').createEditor>> | null = null;
  let mergeView: { destroy(): void } | null = null;

  let loading = $state(true);
  let error = $state('');
  let notice = $state('');
  let readOnly = $state(false);
  let dirty = $state(false);
  let saving = $state(false);
  let status = $state('');
  let etag = $state<string | null>(null);
  /** BLAKE3 of the bytes the current edit is based on (sent with saves). */
  let baseHash = $state<string | null>(null);

  // One BLAKE3 instance (WASM) per editor, reused for every hash.
  let hasher: Awaited<ReturnType<typeof createBLAKE3>> | null = null;
  async function blake3Hex(bytes: Uint8Array): Promise<string> {
    hasher ??= await createBLAKE3();
    hasher.init();
    hasher.update(bytes);
    return hasher.digest('hex');
  }
  let eol: Eol = '\n';
  let savedDoc = '';
  let draftOffer = $state<Draft | null>(null);
  let conflict = $state<{ theirsEtag: string | null; showDiff: boolean } | null>(null);
  let preview = $state('');
  let showPreview = $state(false);
  let previewTimer: ReturnType<typeof setTimeout>;
  let draftTimer: ReturnType<typeof setInterval>;
  /** The text last stored as this tab's draft (null: nothing stored yet). */
  let lastDraft: string | null = null;
  /** When this tab last stored or touched its draft. */
  let lastTouch = 0;
  /** clean: nothing unsaved; waiting: backing off; signedOut: drafts are
   *  not kept for a signed-out user. */
  type DraftResult = 'clean' | 'stored' | 'waiting' | 'failed' | 'signedOut';
  /** Draft write backoff. After a failed periodic write, ticks skip until
   *  `retryAfter`; the wait doubles with each such failure in a row (5 s up
   *  to 60 s), so a full store isn't hammered every tick. Writes that follow
   *  a user action (closing or leaving the page, a save, restoring a draft)
   *  always try and don't lengthen the wait when they fail. Any write that
   *  works (each stores a whole document) ends the backoff. */
  let retryAfter = 0;
  let retryDelay = 0;
  /** Draft writes run one at a time, in order. */
  let draftQueue: Promise<void> = Promise.resolve();

  let destroyed = false;
  /** This editor instance: drafts record which tab wrote them. */
  const tab = Math.random().toString(36).slice(2);

  async function readCapped(r: Response, cap: number): Promise<Uint8Array> {
    const reader = r.body!.getReader();
    const parts: Uint8Array[] = [];
    let total = 0;
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      total += value.length;
      if (total > cap) {
        await reader.cancel();
        throw new Error('This file is too large to open in the editor. Download it instead.');
      }
      parts.push(value);
    }
    const out = new Uint8Array(total);
    let off = 0;
    for (const p of parts) {
      out.set(p, off);
      off += p.length;
    }
    return out;
  }

  async function fetchText(): Promise<{ text: string; etag: string | null; hash: string | null; tooBig: boolean; utf8: boolean }> {
    const r = await fetch(contentUrl(path), { cache: 'no-store' });
    if (!r.ok) throw new Error(r.status === 404 ? 'The file no longer exists.' : `Could not open the file (HTTP ${r.status}).`);
    // Never pull a huge file into the tab: stop at the size limit, whatever
    // Content-Length says (the file may grow meanwhile).
    if (Number(r.headers.get('content-length') ?? 0) > MAX_VIEW_BYTES) {
      await r.body?.cancel();
      throw new Error('This file is too large to open in the editor. Download it instead.');
    }
    const bytes = await readCapped(r, MAX_VIEW_BYTES);
    if (looksBinary(bytes)) throw new Error('This looks like a binary file, so it cannot be opened as text.');
    const strict = decodeUtf8(bytes);
    const tooBig = bytes.length > MAX_EDIT_BYTES;
    return {
      text: strict ?? new TextDecoder('utf-8').decode(bytes),
      etag: r.headers.get('etag'),
      // Only editable files need their base hash (sent with saves).
      hash: tooBig || strict === null ? null : await blake3Hex(bytes),
      tooBig,
      utf8: strict !== null
    };
  }

  function renderPreview(doc: string) {
    if (!isMarkdown) return;
    clearTimeout(previewTimer);
    // Bigger documents re-render less often.
    previewTimer = setTimeout(async () => {
      const { renderMarkdown } = await import('./markdown');
      preview = renderMarkdown(doc);
    }, doc.length > 200_000 ? 800 : 150);
  }

  /** Editing rules for what was loaded: big or non-UTF-8 files are read-only. */
  function applyRules(f: { tooBig: boolean; utf8: boolean }) {
    readOnly = f.tooBig || !f.utf8;
    notice = f.tooBig
      ? 'This file is larger than 5 MB, so it opens read-only.'
      : !f.utf8
        ? 'This file is not UTF-8 text, so it opens read-only.'
        : '';
    editor?.setReadOnly(readOnly);
  }

  onMount(async () => {
    showPreview = isMarkdown;
    expireDrafts().catch(() => {});
    try {
      const f = await fetchText();
      if (destroyed) return;
      etag = f.etag;
      baseHash = f.hash;
      const t = toEditor(f.text);
      eol = t.eol;
      savedDoc = t.doc;
      applyRules(f);
      const { createEditor } = await import('./cm');
      if (destroyed) return;
      const created = await createEditor(host, {
        doc: t.doc,
        normalizePaste: () => eol !== 'keep',
        name,
        readOnly,
        onChange: (length, getDoc) => {
          // Cheap for big files: different length means changed; only when
          // the length matches is the text compared (undo back to saved).
          dirty = length !== savedDoc.length || (length < 1_000_000 ? getDoc() !== savedDoc : true);
          if (isMarkdown) renderPreview(getDoc());
        }
      });
      if (destroyed) {
        created.destroy();
        return;
      }
      editor = created;
      renderPreview(t.doc);
      if (!readOnly) {
        // The newest unsaved work any tab left for this file.
        const all = await listDrafts(key).catch(() => [] as Draft[]);
        if (destroyed) return;
        draftOffer = all.find((d) => !offerSeen(d) && d.text !== t.doc) ?? null;
        draftTimer = setInterval(() => void autosave(), 2000);
      }
    } catch (e) {
      error = (e as Error).message;
    } finally {
      loading = false;
    }
  });

  // Questions this editor asked go away with it.
  const asks = new AbortController();
  onDestroy(() => {
    destroyed = true;
    asks.abort();
    clearInterval(draftTimer);
    clearTimeout(previewTimer);
    editor?.destroy();
    mergeView?.destroy();
  });

  /** Queue a draft write. `final` (closing, leaving the page) tries even
   *  during a backoff: it is the last chance to keep this text. */
  function autosave(final = false): Promise<DraftResult | undefined> {
    return afterDrafts(() => writeDraft(final ? 'final' : 'tick'));
  }

  function inBackoff(): boolean {
    return Date.now() < retryAfter;
  }

  /** Wait for `p`, but at most `ms`: stuck storage never holds up the UI. */
  async function atMost<T>(p: Promise<T>, ms: number): Promise<T | 'timeout' | undefined> {
    let t: ReturnType<typeof setTimeout> | undefined;
    try {
      return await Promise.race([p, new Promise<'timeout'>((r) => (t = setTimeout(() => r('timeout'), ms)))]);
    } catch {
      return undefined; // a failed operation never holds up the UI either
    } finally {
      clearTimeout(t);
    }
  }

  /** Write this tab's draft, keeping the backoff (see `retryAfter`). */
  async function storeDraft(text: string, byUser: boolean): Promise<boolean> {
    try {
      await saveTabDraft(key, tab, { baseEtag: etag, baseHash, text, savedAt: Date.now() });
    } catch {
      if (!byUser) {
        retryDelay = Math.min(Math.max(retryDelay * 2, 5_000), 60_000);
        retryAfter = Date.now() + retryDelay;
      }
      return false;
    }
    retryDelay = 0;
    retryAfter = 0;
    return true;
  }

  /** Run after any draft write in flight, so it can't land afterwards.
   *  Never rejects (undefined if `fn` failed): a draft that can't be
   *  written must not break the caller. */
  function afterDrafts<T>(fn: () => Promise<T>): Promise<T | undefined> {
    const run = () => fn().catch(() => undefined);
    const p = draftQueue.then(run, run);
    draftQueue = p.then(() => {});
    return p;
  }

  /** 'tick': the 2-second autosave; 'final': closing or leaving the page;
   *  'afterSave': text typed during a save, whose draft the save's clean-up
   *  just removed. */
  async function writeDraft(why: 'tick' | 'final' | 'afterSave' = 'tick'): Promise<DraftResult> {
    if (!editor || !dirty) return 'clean';
    if (!isSignedIn(userId)) return 'signedOut';
    const text = editor.getDoc();
    // Now and then (and on a last chance), mark the stored copy alive (so
    // it can't expire while this tab is open, even while new writes fail)
    // and check it is still there (another tab's save may have cleared it).
    let present = true;
    if (lastDraft !== null && (why === 'final' || Date.now() - lastTouch >= DRAFT_TOUCH_MS)) {
      touchTabDraft(key, tab);
      lastTouch = Date.now();
      // Only needed when nothing new would be written anyway.
      if (text === lastDraft) present = await hasTabDraft(key, tab).catch(() => false);
    }
    if (text === lastDraft && present) return 'stored';
    // Backing off: ticks wait; writes after a user action still try.
    if (why === 'tick' && inBackoff()) return 'waiting';
    return persist(text, why !== 'tick');
  }

  /** Store `text` as this tab's draft, only while this user is still the
   *  one signed in here (any tab may have signed out; checked again after
   *  writing, since a sign-out can land in between). This tab's own entry:
   *  other tabs' drafts (and a recovery offer on screen) are never touched. */
  async function persist(text: string, byUser: boolean): Promise<DraftResult> {
    if (!isSignedIn(userId)) return 'signedOut';
    if (!(await storeDraft(text, byUser))) return 'failed';
    // Signed out meanwhile: don't leave the draft behind (if the wipe
    // already ran, the database isn't recreated for this; see drafts.ts).
    if (!isSignedIn(userId)) {
      await clearTabDraft(key, tab).catch(() => {});
      return 'signedOut';
    }
    lastDraft = text;
    lastTouch = Date.now();
    return 'stored';
  }

  async function restoreDraft() {
    const d = draftOffer;
    if (!d || !editor) return;
    if (dirty) {
      const ok = await confirmDialog({
        signal: asks.signal,
        title: 'Restore the draft?',
        body: 'This replaces what you typed since opening with the recovered draft.',
        confirm: 'Restore'
      });
      // The offer may have been dismissed or replaced while the dialog was open.
      if (!ok || draftOffer !== d || !editor) return;
    }
    // Keep the draft's base: if the file changed since, saving asks how to resolve.
    etag = d.baseEtag;
    baseHash = d.baseHash ?? null;
    editor.setDoc(d.text);
    draftOffer = null;
    // Our own copy carries on from here. The old entry is left alone (it may
    // be another tab's live work); once our copy is stored, it just isn't
    // offered again here. If storing fails, both stay recoverable.
    // Queued like any draft write, so an autosave of the replaced text that
    // is still in flight can't land after it.
    await afterDrafts(async () => {
      lastDraft = null;
      if ((await persist(d.text, true)) === 'stored') markOfferSeen(d);
    });
  }

  function discardDraft() {
    const d = draftOffer;
    draftOffer = null;
    // Not deleted: it may be the live work of another open tab. It isn't
    // offered again unless that tab saves newer text into it.
    if (d) markOfferSeen(d);
  }

  async function put(target: string, body: Uint8Array<ArrayBuffer>, precondition: Record<string, string>) {
    return fetch(`/api/files/content?path=${encodeURIComponent(target)}`, {
      method: 'PUT',
      headers: { 'x-strata': '1', 'content-type': 'text/plain; charset=utf-8', ...precondition },
      body
    });
  }

  async function save() {
    if (!editor || readOnly || saving) return;
    saving = true;
    status = 'Saving…';
    const doc = editor.getDoc();
    const bytes = new TextEncoder().encode(fromEditor(doc, eol));
    const pre: Record<string, string> = etag ? { 'if-match': etag } : { 'if-none-match': '*' };
    if (etag && baseHash) pre['x-strata-base-hash'] = baseHash;
    try {
      // The hash of what we're about to save becomes the next base: compute
      // it first, so a hashing problem can't leave a saved file half-tracked.
      const nextHash = await blake3Hex(bytes);
      const r = await put(path, bytes, pre);
      const body = await r.json().catch(() => ({}));
      if (r.status === 412) {
        conflict = { theirsEtag: body.etag ?? null, showDiff: false };
        status = '';
        return;
      }
      if (r.status === 428 && etag) {
        // The server can't verify what this edit was based on (e.g. a draft
        // restored without its base hash): resolve it like a conflict.
        const cur = await fetch(contentUrl(path), { method: 'HEAD', cache: 'no-store' });
        conflict = { theirsEtag: cur.ok ? cur.headers.get('etag') ?? 'unknown' : null, showDiff: false };
        status = '';
        return;
      }
      if (!r.ok) throw new Error(body.error ?? `HTTP ${r.status}`);
      etag = r.headers.get('etag') ?? body.etag;
      baseHash = nextHash;
      savedDoc = doc;
      dirty = editor.getDoc() !== savedDoc;
      // Not awaited: the save is done; the queue keeps it after any draft
      // write in flight, and the next draft is written afresh.
      void afterDrafts(async () => {
        lastDraft = null;
        await clearAfterSave(key, tab, doc).catch(() => {});
        // Typed during the save? That text's draft was just cleared with
        // the rest: store it again now (one write per save, even while
        // backing off).
        await writeDraft('afterSave');
      });
      status = 'Saved';
      setTimeout(() => status === 'Saved' && (status = ''), 2000);
    } catch (e) {
      status = `Save failed: ${(e as Error).message}`;
    } finally {
      saving = false;
    }
  }

  async function keepMine() {
    if (!editor) return;
    const body = new TextEncoder().encode(fromEditor(editor.getDoc(), eol));
    // A copy next to the original; add seconds if that name is taken too.
    for (const seconds of [false, true]) {
      const target = join(parent(path), conflictName(name, new Date(), seconds));
      const r = await put(target, body, { 'if-none-match': '*' });
      if (r.ok) {
        const msg = `Your version was saved as “${target.slice(target.lastIndexOf('/') + 1)}”.`;
        if (conflict?.theirsEtag) {
          await reloadTheirs(msg);
        } else {
          // The original is gone: the copy holds the text now. Close the
          // editor; the folder shows the copy.
          closeConflict();
          dirty = false;
          // Wait briefly for the clean-up, but never let stuck storage keep
          // the editor from closing.
          await atMost(afterDrafts(() => clearTabDraft(key, tab)), 2000);
          toast(msg, 'success', 8000);
          onclose();
        }
        return;
      }
      if (r.status !== 412) {
        status = `Could not save a copy (HTTP ${r.status})`;
        return;
      }
    }
    status = 'Could not save a copy: the name is taken.';
  }

  /** The file was deleted meanwhile: save mine under its name again. */
  async function recreate() {
    etag = null; // save() then uses If-None-Match: *
    baseHash = null;
    closeConflict();
    await save();
  }

  async function reloadTheirs(message = '') {
    try {
      const f = await fetchText();
      const t = toEditor(f.text);
      etag = f.etag;
      baseHash = f.hash;
      eol = t.eol;
      savedDoc = t.doc;
      editor?.setDoc(t.doc);
      applyRules(f);
      dirty = false;
      void afterDrafts(async () => {
        lastDraft = null;
        await clearTabDraft(key, tab);
      });
      closeConflict();
      status = message;
    } catch (e) {
      status = (e as Error).message;
    }
  }

  async function showDiff() {
    if (!editor || !conflict) return;
    conflict.showDiff = true;
    try {
      const theirs = toEditor((await fetchText()).text).doc;
      await Promise.resolve();
      if (diffHost) {
        const { createMergeView } = await import('./cm');
        mergeView?.destroy();
        mergeView = await createMergeView(diffHost, editor.getDoc(), theirs, name);
      }
    } catch (e) {
      status = (e as Error).message;
    }
  }

  function closeConflict() {
    mergeView?.destroy();
    mergeView = null;
    conflict = null;
  }

  async function close() {
    if (dirty && !isSignedIn(userId)) {
      // Drafts aren't kept for a signed-out user.
      const ok = await confirmDialog({
        signal: asks.signal,
        title: 'Close and lose the unsaved changes?',
        body: 'You are signed out, so no draft is kept.',
        confirm: 'Close',
        danger: true
      });
      if (ok) onclose();
      return;
    }
    if (
      dirty &&
      !(await confirmDialog({
        signal: asks.signal,
        title: 'Close with unsaved changes?',
        body: 'A draft stays in this browser for up to 30 days, until you sign out, or until someone else signs in here.',
        confirm: 'Close'
      }))
    )
      return;
    if (await draftKeptOrAgreed('Close')) onclose();
  }

  /** Writes the last seconds of typing to the draft. True when nothing is
   *  unsaved or the draft is known to be stored; a failed, slow or refused
   *  write asks first. Stuck storage never blocks for more than 2 s. */
  async function draftKeptOrAgreed(verb: 'Close' | 'Leave') {
    const r = await atMost(autosave(true), 2000);
    if (r === 'clean' || r === 'stored') return true;
    const why: Partial<Record<NonNullable<typeof r>, string>> = {
      timeout: 'The draft is still being written to this browser and may not be kept.',
      signedOut: 'You were signed out, so no draft is kept.'
    };
    return confirmDialog({
      signal: asks.signal,
      title: `${verb} and lose the unsaved changes?`,
      body: (r && why[r]) ?? 'The draft could not be stored in this browser.',
      confirm: `${verb} anyway`,
      danger: true
    });
  }

  // Set once the user agrees to leave; the navigation we then start passes.
  let leaveAgreed = false;
  // One question at a time: more attempts while it's open (Back pressed
  // again) are dropped, so agreeing can't go further than the user meant.
  let leaveAsking = false;
  beforeNavigate((nav) => {
    if (dirty && !leaveAgreed) {
      // Closing or reloading the tab: only the browser's own prompt can
      // ask, and cancelling is what shows it.
      nav.cancel();
      if (nav.type === 'leave' || leaveAsking) return;
      leaveAsking = true;
      const to = nav.to?.url;
      const delta = nav.delta;
      const kept = isSignedIn(userId);
      void confirmDialog({
        signal: asks.signal,
        title: 'Leave with unsaved changes?',
        body: kept
          ? 'A draft stays in this browser, so you can restore it when you open the file again.'
          : 'You are signed out, so no draft is kept.',
        confirm: 'Leave',
        danger: !kept
      }).then(async (ok) => {
        // The draft is only promised once it is known to be stored.
        if (ok && kept) ok = await draftKeptOrAgreed('Leave');
        leaveAsking = false;
        if (!ok || !to) return;
        leaveAgreed = true;
        // If the navigation doesn't happen after all (a download, a 204),
        // the guards come back.
        setTimeout(() => (leaveAgreed = false), 1000);
        if (nav.type === 'popstate' && delta) history.go(delta);
        else if (to.origin !== location.origin) location.href = to.href;
        else void goto(to);
      });
      return;
    }
    // SvelteKit's own 'leave' check runs before our beforeunload handler,
    // which still needs to see the agreement.
    if (nav.type !== 'leave') leaveAgreed = false;
    void autosave(true);
  });

  // Ctrl/Cmd+S anywhere while the editor is open (not only in the text area).
  function onKey(e: KeyboardEvent) {
    if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === 's') {
      e.preventDefault();
      // Not underneath an open question (restore, close, leave).
      if (dialogs.queue.length) return;
      void save();
    }
  }

  function beforeUnload(e: BeforeUnloadEvent) {
    // Already agreed to in the app's dialog (an external link): don't ask twice.
    if (dirty && !leaveAgreed) {
      e.preventDefault();
      e.returnValue = '';
    }
  }
</script>

<svelte:window
  onstorage={(e) => {
    // Signed out or in elsewhere: drafts may have been wiped, so store ours
    // again rather than trust the last write.
    // Queued, so a write in flight can't set it back afterwards.
    if (e.key === AUTH_KEY || e.key === null)
      void afterDrafts(async () => {
        lastDraft = null;
      });
  }}
  onbeforeunload={beforeUnload} onpagehide={() => void autosave(true)} onkeydown={onKey} />

<div class="editor" role="dialog" aria-modal="true" aria-label="Edit {name}" tabindex="-1">
  <header>
    <span class="name">{name}{dirty ? ' •' : ''}</span>
    <span class="status" aria-live="polite">{status}</span>
    {#if isMarkdown}
      <button onclick={() => (showPreview = !showPreview)}>{showPreview ? 'Hide preview' : 'Preview'}</button>
    {/if}
    {#if !readOnly && !error}
      <button class="primary" onclick={save} disabled={saving || !dirty} title="Ctrl/Cmd+S">Save</button>
    {/if}
    <button onclick={close} aria-label="Close">✕</button>
  </header>

  {#if notice}<div class="banner">{notice}</div>{/if}
  {#if draftOffer}
    <div class="banner">
      Unsaved changes from {new Date(draftOffer.savedAt).toLocaleString()} were found{draftOffer.baseEtag !== etag || (draftOffer.baseHash ?? null) !== baseHash ? ' (the file has changed since)' : ''}.
      <button onclick={restoreDraft}>Restore</button>
      <button onclick={discardDraft}>Discard</button>
    </div>
  {/if}

  {#if error}
    <div class="error pad">{error}</div>
  {/if}
  <div class="body" class:split={showPreview} class:hidden={!!error}>
    <div class="cm" bind:this={host}>{#if loading}<div class="pad muted">Loading…</div>{/if}</div>
    {#if showPreview}
      <!-- Sanitised by DOMPurify (see markdown.ts); raw HTML is disabled. -->
      <!-- eslint-disable-next-line svelte/no-at-html-tags -->
      <article class="preview">{@html preview}</article>
    {/if}
  </div>
</div>

{#if conflict}
  <div class="conflict-bg">
    <div class="conflict card stack" class:wide={conflict.showDiff} role="alertdialog" aria-label="Save conflict">
      {#if conflict.theirsEtag}
        <b>Someone else changed “{name}” while you were editing.</b>
      {:else}
        <b>“{name}” was deleted or moved while you were editing.</b>
      {/if}
      <p class="muted">Nothing has been overwritten. Choose what to do with your changes:</p>
      {#if conflict.showDiff}
        <div class="labels"><span>Yours</span><span>Theirs (saved)</span></div>
        <div class="diff" bind:this={diffHost}></div>
      {/if}
      <div class="row">
        {#if conflict.theirsEtag}
          <button class="primary" onclick={keepMine}>Keep mine as a copy</button>
          <button onclick={() => reloadTheirs()}>Reload theirs</button>
          {#if !conflict.showDiff}<button onclick={showDiff}>View differences</button>{/if}
        {:else}
          <button class="primary" onclick={recreate}>Save it again</button>
          <button onclick={keepMine}>Save as a copy</button>
        {/if}
        <span class="grow"></span>
        <button onclick={closeConflict}>Back to editing</button>
      </div>
    </div>
  </div>
{/if}

<style>
  .editor { position: fixed; inset: 0; z-index: 45; background: var(--bg); display: flex; flex-direction: column; }
  header { display: flex; gap: 8px; align-items: center; padding: 8px 12px; padding-top: max(8px, env(safe-area-inset-top)); border-bottom: 1px solid var(--border); background: var(--panel); }
  .name { font-weight: 600; flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .status { color: var(--muted); font-size: .9em; }
  .banner { padding: 8px 12px; background: var(--hover); border-bottom: 1px solid var(--border); display: flex; gap: 8px; align-items: center; flex-wrap: wrap; }
  .pad { padding: 16px; }
  .body { flex: 1; min-height: 0; display: grid; grid-template-columns: 1fr; }
  .body.split { grid-template-columns: 1fr 1fr; }
  .body.hidden { display: none; }
  .cm { min-height: 0; overflow: auto; background: var(--panel); }
  .cm :global(.cm-editor) { height: 100%; font-size: 14px; }
  .cm :global(.cm-scroller) { font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; }
  .preview { overflow: auto; padding: 16px 24px; border-left: 1px solid var(--border); line-height: 1.6; }
  .preview :global(pre) { background: var(--hover); padding: 10px; border-radius: 8px; overflow: auto; }
  .preview :global(img) { max-width: 100%; }
  .conflict-bg { position: fixed; inset: 0; z-index: 60; background: rgb(0 0 0 / .45); display: grid; place-items: center; padding: 16px; }
  .conflict { width: min(560px, 100%); max-height: 90dvh; overflow: auto; }
  .conflict.wide { width: min(1200px, 100%); }
  .conflict p { margin: 0; }
  .labels { display: grid; grid-template-columns: 1fr 1fr; color: var(--muted); font-size: .9em; }
  .diff { max-height: 60dvh; overflow: auto; border: 1px solid var(--border); border-radius: 8px; }
  @media (max-width: 800px) {
    .body.split { grid-template-columns: 1fr; grid-template-rows: 1fr 1fr; }
    .preview { border-left: 0; border-top: 1px solid var(--border); }
  }
</style>
