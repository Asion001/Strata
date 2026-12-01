<script lang="ts">
  // Shows the dialogs queued by $lib/dialogs, one at a time, in a native
  // <dialog> opened with showModal(): it sits above everything (viewer and
  // editor included), traps focus, makes the page behind inert, and gives
  // focus back to where it was when it closes.
  import { cancelRequest, dialogs, native, type Request } from '$lib/dialogs.svelte';
  import Button from './button/button.svelte';
  import Input from './input/input.svelte';
  import CopyIcon from '@lucide/svelte/icons/copy';
  import CheckIcon from '@lucide/svelte/icons/check';
  import { bytes, when } from '$lib/format';
  import type { Side } from '$lib/dialogs.svelte';

  let el = $state<HTMLDialogElement | null>(null);
  let req = $derived<Request | undefined>(dialogs.queue[0]);
  let values = $state<Record<string, string>>({});
  let copied = $state(false);
  // A conflict's "apply to the rest".
  let all = $state(false);
  // A click only cancels when it also started on the backdrop, not when a
  // text selection inside the dialog ends outside it. Never a conflict's:
  // its cancel stops the whole batch, too much for a stray click.
  let downOnBackdrop = false;
  // Focused before the first of a run of dialogs; each reopen would
  // otherwise hand focus back to the previous dialog's button.
  let opener: HTMLElement | null = null;
  // The folder browser loads on first use.
  let Picker = $state<typeof import('$lib/components/files/FolderPicker.svelte').default>();
  let pickerLoading = false;
  $effect(() => {
    const r = req;
    if (r?.kind !== 'folder' || Picker || pickerLoading) return;
    pickerLoading = true;
    import('$lib/components/files/FolderPicker.svelte').then(
      (m) => (Picker = m.default),
      (err) => {
        // Can't load (offline after an update): the browser's prompt asks
        // instead.
        console.error('could not load the folder picker', err);
        pickerLoading = false;
        // (The one showing; a later one tries again when its turn comes.)
        if (dialogs.queue[0]?.kind === 'folder') native(dialogs.queue[0]);
      }
    );
  });

  // Fresh field values before the new request renders.
  $effect.pre(() => {
    const r = req;
    values = r?.kind === 'form' ? Object.fromEntries(r.opts.fields.map((f) => [f.name, f.value ?? ''])) : {};
    copied = false;
    all = false;
  });

  // Each new request reopens the dialog so autofocus lands in it.
  $effect(() => {
    const d = el;
    const r = req;
    if (!d) return;
    if (d.open) d.close();
    if (!r) {
      // The queue is empty: back to where the user was, if it's still there.
      if (opener?.isConnected) opener.focus();
      opener = null;
      return;
    }
    opener ??= document.activeElement as HTMLElement | null;
    d.showModal();
    // The first field, else the request's default button (data-autofocus).
    const f = d.querySelector<HTMLElement>('[data-autofocus]');
    f?.focus();
    if (f instanceof HTMLInputElement) f.select();
  });

  function cancel() {
    cancelRequest(req);
  }

  function submit(e: SubmitEvent) {
    e.preventDefault();
    const r = req;
    if (!r) return;
    if (r.kind === 'confirm') r.done(true);
    else if (r.kind === 'form') {
      if (!ready) return;
      r.done({ ...values });
    } else if (r.kind === 'alert') r.done();
  }

  let ready = $derived(
    req?.kind !== 'form' || req.opts.fields.every((f) => !f.required || (values[f.name] ?? '').trim() !== '')
  );

  async function copy(text: string) {
    try {
      await navigator.clipboard.writeText(text);
      copied = true;
    } catch {
      // Clipboard blocked: select the text so the user can copy it by hand.
      (el?.querySelector('[data-copy]') as HTMLInputElement | null)?.select();
    }
  }

  /** "1.2 MB, 3 May 2026", or "Folder, ...". */
  function describe(x: Side) {
    const parts = [x.is_dir ? 'Folder' : x.size != null ? bytes(x.size) : null, x.mtime ? when(x.mtime) : null];
    return parts.filter(Boolean).join(', ') || (x.is_dir ? 'Folder' : 'File');
  }

  const titleId = 'strata-dialog-title';
  const bodyId = 'strata-dialog-body';
</script>

<!-- Escape fires "cancel". Keys stop here, so window shortcuts behind the
     modal (Escape closes the viewer, Ctrl+F, Ctrl+S) don't run. If the
     browser closes the dialog on its own (a second Escape can't be
     cancelled), it reopens for the request still waiting. A click on the
     backdrop lands on the <dialog> itself and cancels. -->
<dialog
  bind:this={el}
  aria-labelledby={titleId}
  aria-describedby={req?.opts.body || req?.kind === 'conflict' ? bodyId : undefined}
  oncancel={(e) => { e.preventDefault(); cancel(); }}
  onkeydown={(e) => {
    e.stopPropagation();
    // Habit Ctrl/Cmd+S would open the browser's "Save page as".
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') e.preventDefault();
  }}
  onclose={() => { if (req && el && !el.open) el.showModal(); }}
  onpointerdown={(e) => (downOnBackdrop = e.target === el)}
  onclick={(e) => { if (e.target === el && downOnBackdrop && req?.kind !== 'conflict') cancel(); }}
  class={[
    'm-auto rounded-xl border border-border bg-popover p-0 text-popover-foreground shadow-lg backdrop:bg-black/50',
    // The folder browser: a full-height sheet on phones.
    req?.kind === 'folder'
      ? 'h-[min(36rem,85vh)] w-[calc(100%-2rem)] max-w-lg max-sm:h-dvh max-sm:max-h-none max-sm:w-full max-sm:max-w-none max-sm:rounded-none max-sm:border-0 max-sm:pt-[env(safe-area-inset-top)] max-sm:pb-[env(safe-area-inset-bottom)]'
      : 'w-[calc(100%-2rem)] max-w-md'
  ]}
>
  {#if req?.kind === 'folder'}
    {#key req.id}
      {#if Picker}
        <Picker opts={req.opts} done={req.done} {titleId} />
      {:else}
        <h2 id={titleId} class="p-6 text-lg leading-none font-semibold">{req.opts.title}</h2>
      {/if}
    {/key}
  {:else if req?.kind === 'conflict'}
    {#key req.id}
      {@const r = req}
      {@const o = r.opts}
      <!-- A folder onto a folder merges; a file and a folder can't replace
           each other (only keep both or skip). -->
      {@const merge = o.existing.is_dir && o.incoming.is_dir}
      {@const canReplace = o.replace ?? o.existing.is_dir === o.incoming.is_dir}
      <form class="grid gap-4 p-6" onsubmit={(e) => { e.preventDefault(); r.done({ action: 'rename', all }); }}>
        <div class="grid gap-2">
          <h2 id={titleId} class="text-lg leading-none font-semibold">{o.title}</h2>
          <p id={bodyId} class="text-sm text-muted-foreground">{o.body ?? `There is already ${o.existing.is_dir ? 'a folder' : 'a file'} named “${o.name}” here.`}</p>
        </div>
        <dl class="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-sm" data-testid="conflict-sides">
          <dt class="text-muted-foreground">There now</dt><dd>{describe(o.existing)}</dd>
          <dt class="text-muted-foreground">{merge ? 'Coming in' : 'New'}</dt><dd>{describe(o.incoming)}</dd>
        </dl>
        {#if o.remaining}
          <label class="flex items-center gap-2 text-sm">
            <input type="checkbox" bind:checked={all} class="size-4 accent-primary" />
            {o.rest ?? `Apply to the other ${o.remaining === 1 ? 'conflict' : `${o.remaining} conflicts`}`}
          </label>
        {/if}
        <div class="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          <Button variant="ghost" class="sm:mr-auto" onclick={cancel}>{o.stop ?? 'Stop'}</Button>
          <Button variant="outline" onclick={() => r.done({ action: 'skip', all })}>Skip</Button>
          <!-- Keep both is the default (Enter): it never loses anything. -->
          <Button type="submit" variant={canReplace ? 'outline' : 'default'} data-autofocus>Keep both</Button>
          {#if canReplace}
            <Button onclick={() => r.done({ action: 'replace', all })} title={merge ? 'Put what is inside into the folder that is there, asking again for each name taken' : undefined}>{merge ? 'Merge' : 'Replace'}</Button>
          {/if}
        </div>
      </form>
    {/key}
  {:else if req}
    {#key req.id}
      <form class="grid gap-4 p-6" onsubmit={submit}>
        <div class="grid gap-2">
          <h2 id={titleId} class="text-lg leading-none font-semibold">{req.opts.title}</h2>
          {#if req.opts.body}<p id={bodyId} class="text-sm text-muted-foreground">{req.opts.body}</p>{/if}
        </div>

        {#if req.kind === 'form'}
          {#each req.opts.fields as f, i (f.name)}
            <label class="grid gap-1.5 text-sm font-medium">
              {f.label}
              <Input
                type={f.type ?? 'text'}
                value={values[f.name]}
                oninput={(e) => (values[f.name] = (e.currentTarget as HTMLInputElement).value)}
                placeholder={f.placeholder}
                min={f.min}
                autocomplete={f.autocomplete ?? (f.type === 'password' ? 'new-password' : 'off')}
                data-autofocus={i === 0 || undefined}
              />
              {#if f.hint}<span class="text-xs font-normal text-muted-foreground">{f.hint}</span>{/if}
            </label>
          {/each}
        {:else if req.kind === 'alert' && req.opts.copy}
          {@const text = req.opts.copy}
          <div class="flex gap-2">
            <Input data-copy data-autofocus readonly value={text} aria-label="Link" />
            <Button variant="outline" size="icon" aria-label={copied ? 'Copied' : 'Copy'} onclick={() => copy(text)}>
              {#if copied}<CheckIcon />{:else}<CopyIcon />{/if}
            </Button>
          </div>
        {/if}

        <div class="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          {#if req.kind === 'alert'}
            <Button type="submit" data-autofocus={!req.opts.copy || undefined}>{req.opts.ok ?? 'OK'}</Button>
          {:else}
            {@const danger = req.kind === 'confirm' && req.opts.danger}
            <!-- A destructive confirm starts on Cancel, so Enter doesn't delete. -->
            <Button variant="outline" onclick={cancel} data-autofocus={danger || undefined}>{req.opts.cancel ?? 'Cancel'}</Button>
            <Button
              type="submit"
              variant={danger ? 'destructive' : 'default'}
              disabled={!ready}
              data-autofocus={(req.kind === 'confirm' && !danger) || undefined}
            >
              {req.opts.confirm ?? 'OK'}
            </Button>
          {/if}
        </div>
      </form>
    {/key}
  {/if}
</dialog>
