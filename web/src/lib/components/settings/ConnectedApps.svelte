<script lang="ts">
  // The apps signed in with a password of their own, each revocable.
  import { call, type Schemas } from '$lib/api';
  import { confirmDialog } from '$lib/dialogs.svelte';
  import { when } from '$lib/format';
  import { toastError } from '$lib/toast.svelte';
  import ConnectPhone from './ConnectPhone.svelte';
  import Button from '$lib/components/ui/button/button.svelte';
  import { h2Class, listClass, mutedClass, rowClass } from '$lib/components/ui/styles';

  let apps = $state<Schemas['AppPassword'][] | null>(null);
  let adding = $state(false);
  const load = () => call('get', '/api/app-passwords').then((a) => (apps = a), toastError);
  $effect(() => void load());

  async function disconnect(a: Schemas['AppPassword']) {
    if (!(await confirmDialog({ title: `Disconnect ${a.name}?`, body: 'It is signed out at once. Files it has saved on its device stay there.', confirm: 'Disconnect', danger: true }))) return;
    try {
      await call('delete', '/api/app-passwords/{id}', { params: { id: a.id } });
    } catch (e) {
      toastError(e);
    }
    await load();
  }
</script>

<h2 class={h2Class}>Connected apps</h2>
{#if apps?.length}
  <ul class={listClass}>
    {#each apps as a (a.id)}
      <li class={rowClass}>
        <div class="min-w-0 flex-1">
          <div class="truncate font-medium">{a.name}</div>
          <div class={mutedClass}>Connected {when(a.created_at)} · {a.last_used_at ? `last used ${when(a.last_used_at)}` : 'never used'}</div>
        </div>
        <Button variant="outline" aria-label={`Disconnect ${a.name}, connected ${when(a.created_at)}`} onclick={() => disconnect(a)}>Disconnect</Button>
      </li>
    {/each}
  </ul>
{:else if apps}
  <p class={mutedClass}>None yet. An app that signs in to this server shows up here.</p>
{/if}
<div class="mt-3">
  {#if adding}
    <ConnectPhone onclose={() => (adding = false)} onended={load} />
  {:else}
    <Button variant="outline" onclick={() => (adding = true)}>Connect a phone</Button>
  {/if}
</div>
