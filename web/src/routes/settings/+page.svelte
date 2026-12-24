<script lang="ts">
  import { api } from '$lib/api';
  import { session } from '$lib/session.svelte';
  import { cn } from '$lib/utils';
  import { toast, toastError } from '$lib/toast.svelte';
  import { signOutHere } from '$lib/sign-out';
  import ConnectedApps from '$lib/components/settings/ConnectedApps.svelte';
  import Button from '$lib/components/ui/button/button.svelte';
  import Input from '$lib/components/ui/input/input.svelte';
  import { manageNav, trashNav, visibleNav } from '$lib/components/shell/nav';
  import { trashShown } from '$lib/trash-info.svelte';
  import { dataSaver, type SaverChoice } from '$lib/data-saver.svelte';
  import { cardClass, h1Class, h2Class, labelClass, listClass, mutedClass, pageClass } from '$lib/components/ui/styles';
  import ChevronRightIcon from '@lucide/svelte/icons/chevron-right';
  import LogOutIcon from '@lucide/svelte/icons/log-out';

  let old_password = $state('');
  let new_password = $state('');
  let busy = $state(false);

  async function change(e: Event) {
    e.preventDefault();
    busy = true;
    try {
      await api('POST', '/api/auth/password', { old_password, new_password });
      toast('Password changed.', 'success');
      old_password = new_password = '';
    } catch (err) { toastError(err); } finally { busy = false; }
  }
  // The offline cache's size cap (this device only).
  let capMb = $state<number | null>(null);
  $effect(() => {
    import('$lib/offline/recent').then((r) => (capMb = r.capMb() ? Number(r.capMb()) : null));
  });
  async function saveCap(e: Event) {
    e.preventDefault();
    const r = await import('$lib/offline/recent');
    r.setCapMb(capMb && capMb >= 1 ? Math.floor(capMb) : null);
    if (session.user) await r.trim(session.user.id).catch(() => {});
    toast('Saved.', 'success');
  }
  const saverChoices: { value: SaverChoice; label: string }[] = [
    { value: 'auto', label: 'Auto' },
    { value: 'on', label: 'On' },
    { value: 'off', label: 'Off' }
  ];
</script>

<div class={pageClass}>
  <h1 class={cn(h1Class, 'mb-6')}>Settings</h1>
  <div class={cn(cardClass, 'flex items-center gap-3 p-4')}>
    <span class="grid size-10 shrink-0 place-items-center rounded-full bg-accent text-sm font-semibold uppercase">{session.user?.username.slice(0, 2)}</span>
    <div class="min-w-0 flex-1">
      <div class="truncate font-medium">{session.user?.username}</div>
      <div class={mutedClass}>{session.user?.is_admin ? 'Administrator' : 'User'}</div>
    </div>
    <Button variant="outline" onclick={() => signOutHere()}><LogOutIcon />Sign out</Button>
  </div>

  <!-- On phones the sidebar is hidden, so setup pages are reached from here. -->
  <nav aria-label="Manage" class="md:hidden">
    <h2 class={h2Class}>Manage</h2>
    <ul class={listClass}>
      {#each visibleNav([trashNav, ...manageNav], { admin: !!session.user?.is_admin, trash: trashShown() }) as l (l.href)}
        <li><a href={l.href} class="flex items-center gap-3 px-4 py-3"><l.icon class="size-4 text-muted-foreground" /><span class="flex-1">{l.label}</span><ChevronRightIcon class="size-4 text-muted-foreground" /></a></li>
      {/each}
    </ul>
  </nav>

  <h2 class={h2Class}>Offline</h2>
  <form class={cn(cardClass, 'grid gap-2 p-4')} onsubmit={saveCap}>
    <label class={labelClass}>Storage for files kept offline (MB)
      <Input type="number" min="1" step="1" bind:value={capMb} placeholder="500" />
    </label>
    <p class={mutedClass}>The 50 most recently opened files under 20 MB, and the ones you keep offline, up to this much. Signing out removes them.</p>
    <div><Button type="submit" variant="outline">Save</Button></div>
  </form>

  <h2 class={h2Class}>Data saver</h2>
  <div class={cn(cardClass, 'grid gap-3 p-4')}>
    <div role="radiogroup" aria-label="Data saver" class="flex w-fit rounded-md border border-border p-0.5">
      {#each saverChoices as c (c.value)}
        <button type="button" role="radio" aria-checked={dataSaver.choice === c.value}
          class={cn('rounded px-3 py-1 text-sm', dataSaver.choice === c.value ? 'bg-accent font-medium' : 'text-muted-foreground')}
          onclick={() => dataSaver.set(c.value)}>{c.label}</button>
      {/each}
    </div>
    <p class={mutedClass}>
      With data saver on, photos open as previews and their originals load only when you ask, nothing is fetched ahead,
      and videos wait for you to press play. Auto turns it on when your browser reports a slow or metered connection.
      This device only.
      {#if dataSaver.choice === 'auto'}It is {dataSaver.on ? 'on' : 'off'} now.{/if}
    </p>
  </div>

  <ConnectedApps />

  <h2 class={h2Class}>Change password</h2>
  <form class={cn(cardClass, 'grid gap-4 p-4')} onsubmit={change}>
    <label class={labelClass}>Current password <Input type="password" bind:value={old_password} autocomplete="current-password" required /></label>
    <label class={labelClass}>New password <Input type="password" bind:value={new_password} minlength={8} autocomplete="new-password" required /></label>
    <p class={mutedClass}>Connected apps have passwords of their own and stay signed in. Disconnect any you don’t recognize above.</p>
    <div><Button type="submit" disabled={busy}>Change password</Button></div>
  </form>

  <h2 class={h2Class}>Install the app</h2>
  <p class={mutedClass}>On iPhone or iPad: open this site in Safari, tap Share, then “Add to Home Screen”. On desktop Chrome or Edge: use the install icon in the address bar.</p>
</div>
