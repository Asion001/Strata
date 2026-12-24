<script lang="ts">
  // A QR code the phone app signs in with: it holds a password made for it,
  // which ends when this closes (or the page, or the session), or after some
  // minutes, unless it was used.
  import { onMount } from 'svelte';
  import type { encode } from 'uqr';
  import { call, type Schemas } from '$lib/api';
  import { when } from '$lib/format';
  import { toast, toastError } from '$lib/toast.svelte';
  import { cn } from '$lib/utils';
  import Button from '$lib/components/ui/button/button.svelte';
  import { cardClass, mutedClass } from '$lib/components/ui/styles';

  /** `onended`: a code was ended or used, so the list may have changed. */
  let { onclose, onended }: { onclose: () => void; onended: () => void } = $props();

  let code = $state.raw<Schemas['AppCode'] | null>(null);
  let qr = $state.raw<ReturnType<typeof encode> | null>(null);
  let expired = $state(false);
  let heading = $state<HTMLElement>();
  let gone = false;
  let timer: ReturnType<typeof setTimeout> | undefined;

  // One path of unit squares.
  let path = $derived(qr?.data.flatMap((row, y) => row.map((on, x) => (on ? `M${x} ${y}h1v1h-1z` : ''))).join(''));

  // Not through `call`, which leads to the sign-in page on a 401: that would
  // cut short a sign-out still clearing this device.
  const ask = (method: string, path: string) =>
    fetch(`/api/app-passwords${path}`, { method, headers: { 'x-strata': '1' }, keepalive: method === 'DELETE' });

  /** End a code no app has used. (Signed out, it has ended already.) */
  async function drop(c: Schemas['AppCode']) {
    const r = await ask('DELETE', `/${c.id}?unused=true`).catch(() => null);
    if (r?.ok) onended();
    else if (r?.status !== 401) toast(`The QR code could not be ended. It still works until ${when(c.expires_at)}.`, 'error');
  }

  async function make() {
    // (Also takes the "New code" button away: one at a time.)
    expired = false;
    try {
      const { encode } = await import('uqr');
      const c = await call('post', '/api/app-passwords');
      // (Closed meanwhile.)
      if (gone) return void drop(c);
      qr = encode(c.link, { ecc: 'M', border: 4 });
      code = c;
      wait(c, Date.now() + (Date.parse(c.expires_at) - Date.parse(c.created_at)));
    } catch (e) {
      if (gone) return;
      toastError(e);
      onclose();
    }
  }

  /** Ask now and then whether an app has used it: it is listed then. */
  function wait(c: Schemas['AppCode'], until: number) {
    timer = setTimeout(async () => {
      // (A blip is asked again; signed out is not.)
      const r = await ask('GET', '').catch(() => null);
      if (r?.status === 401) return;
      const apps: Schemas['AppPassword'][] = r?.ok ? await r.json().catch(() => []) : [];
      const app = apps.find((a) => a.id === c.id);
      if (gone) return;
      if (app) {
        code = null;
        toast(`${app.name} is connected`, 'success');
        onended();
        onclose();
      } else if (Date.now() > until) {
        code = null;
        expired = true;
      } else wait(c, until);
    }, 2500);
  }

  /** The page goes away: nothing here runs after this. */
  function leave() {
    if (!code) return;
    ask('DELETE', `/${code.id}?unused=true`).catch(() => {});
    // (Shown again from the browser's cache, it would be a dead code.)
    code = null;
    onclose();
  }

  onMount(() => {
    heading?.focus();
    void make();
    return () => {
      gone = true;
      clearTimeout(timer);
      if (code) void drop(code);
    };
  });
</script>

<svelte:window onpagehide={leave} />

<section class={cn(cardClass, 'grid gap-4 p-4 sm:grid-cols-[auto_1fr] sm:gap-6')} aria-labelledby="connect-phone">
  <div class="grid size-56 place-items-center justify-self-center rounded-lg bg-white text-black">
    {#if code && qr}
      <!-- (Black on white in the dark theme too: some scanners need it.) -->
      <svg viewBox="0 0 {qr.size} {qr.size}" class="size-full" role="img" aria-label="QR code to scan with the phone app" shape-rendering="crispEdges">
        <path d={path} fill="black" />
      </svg>
    {:else if expired}
      <Button onclick={make}>New code</Button>
    {:else}
      <span class="text-sm">One moment…</span>
    {/if}
  </div>
  <div class="grid content-start gap-3">
    <h3 id="connect-phone" class="font-medium outline-none" tabindex="-1" bind:this={heading}>Connect a phone</h3>
    <ol class="list-decimal space-y-1 pl-5 text-sm">
      <li>Install the Nextcloud app from your phone's app store. It works with this server.</li>
      <li>On its first screen, tap the QR code symbol.</li>
      <li>Scan this code.</li>
    </ol>
    <p class={mutedClass} role="status">
      {expired ? 'The code has expired.' : 'The code signs in as you: show it to nobody, also after your phone has scanned it. Unused, it ends when you close it or after 10 minutes.'}
    </p>
    <p class={mutedClass}>On this phone already? Open the app, choose to log in, and enter <span class="font-medium break-all text-foreground">{location.origin}</span></p>
    <div><Button variant="outline" onclick={onclose}>Close</Button></div>
  </div>
</section>
