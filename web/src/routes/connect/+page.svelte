<script lang="ts">
  // A phone app asking to sign in opens this page (through
  // /login/v2/flow/...); the user allows it here, signed in as themselves.
  import { page } from '$app/state';
  import { ApiError, call } from '$lib/api';
  import { session } from '$lib/session.svelte';
  import { cn } from '$lib/utils';
  import Button from '$lib/components/ui/button/button.svelte';
  import { cardClass, mutedClass } from '$lib/components/ui/styles';

  const flow = page.url.searchParams.get('flow') ?? '';
  let client = $state('');
  let step = $state<'loading' | 'ask' | 'done' | 'gone'>('loading');
  let error = $state('');
  let busy = $state(false);

  function failed(e: unknown) {
    if (e instanceof ApiError && e.status === 404) step = 'gone';
    else error = (e as Error).message;
  }
  $effect(() => {
    if (!flow) {
      step = 'gone';
      return;
    }
    call('get', '/api/connect/{flow}', { params: { flow } }).then((r) => {
      client = r.client;
      step = 'ask';
    }, failed);
  });

  async function allow() {
    busy = true;
    error = '';
    try {
      await call('post', '/api/connect/{flow}', { params: { flow } });
      step = 'done';
    } catch (e) {
      failed(e);
    } finally {
      busy = false;
    }
  }
  const other = '/login?next=' + encodeURIComponent(page.url.pathname + page.url.search);
</script>

<div class="grid min-h-dvh place-items-center bg-background p-4 text-[15px] text-foreground">
  <div class={cn(cardClass, 'grid w-full max-w-sm gap-4 p-6 text-center shadow-sm')}>
    <img src="/icons/icon-192.png" alt="" width="56" height="56" class="mx-auto rounded-xl" />
    {#if step === 'ask'}
      <h1 class="text-xl font-semibold">Connect {client}?</h1>
      <p>It will be able to see, change and delete all files of <b>{session.user?.username}</b>. You can disconnect it in Settings at any time.</p>
      <p class={mutedClass}>Only allow this if you just started signing in from that app.</p>
      <Button onclick={allow} disabled={busy}>{busy ? 'Connecting…' : 'Allow'}</Button>
      <a class="text-sm text-muted-foreground underline" href={other}>Use another account</a>
    {:else if step === 'done'}
      <h1 class="text-xl font-semibold">Connected</h1>
      <p role="status">You can go back to {client}.</p>
    {:else if step === 'gone'}
      <h1 class="text-xl font-semibold">This sign-in has expired</h1>
      <p>Go back to the app and start again.</p>
    {:else if !error}
      <p class={mutedClass}>Loading…</p>
    {/if}
    {#if error}<p class="text-sm text-destructive" role="alert">{error}</p>{/if}
  </div>
</div>
