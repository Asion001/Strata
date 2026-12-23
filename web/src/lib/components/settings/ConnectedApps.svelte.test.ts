// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { mount, unmount } from 'svelte';

let apps: { id: number; name: string; created_at: string; last_used_at: string | null }[];
let sure = true;
let fail = false;
const deleted: number[] = [];
vi.mock('$lib/api', () => ({
  call: vi.fn(async (method: string, _: string, o?: { params: { id: number } }) => {
    if (fail) throw new Error('no server');
    if (method === 'delete') {
      deleted.push(o!.params.id);
      apps = apps.filter((a) => a.id !== o!.params.id);
      return {};
    }
    return apps;
  })
}));
vi.mock('$lib/dialogs.svelte', () => ({ confirmDialog: vi.fn(async () => sure) }));
vi.mock('$lib/components/ui/Toaster.svelte', () => ({ default: () => {} }));

import ConnectedApps from './ConnectedApps.svelte';
import { toasts } from '$lib/toast.svelte';

let target: HTMLElement;
let comp: ReturnType<typeof mount>;
const show = async () => {
  comp = mount(ConnectedApps, { target });
  await vi.waitFor(() => expect(target.querySelector('li, p')).toBeTruthy());
};

beforeEach(() => {
  target = document.body.appendChild(document.createElement('div'));
  deleted.length = 0;
  toasts.list.splice(0);
  sure = true;
  fail = false;
  apps = [
    { id: 2, name: 'Nextcloud for iOS', created_at: '2026-12-20T10:00:00Z', last_used_at: null },
    { id: 1, name: 'Nextcloud for Android', created_at: '2026-12-01T10:00:00Z', last_used_at: '2026-12-10T10:00:00Z' }
  ];
});
afterEach(() => {
  void unmount(comp);
  target.remove();
});

it('lists the apps and disconnects one', async () => {
  await show();
  const rows = [...target.querySelectorAll('li')];
  expect(rows).toHaveLength(2);
  expect(rows[0].textContent).toContain('never used');
  expect(rows[1].textContent).toContain('last used');
  rows[1].querySelector('button')!.click();
  await vi.waitFor(() => expect(target.querySelectorAll('li')).toHaveLength(1));
  expect(deleted).toEqual([1]);
});

it('does nothing unless confirmed', async () => {
  sure = false;
  await show();
  target.querySelector('button')!.click();
  await new Promise((r) => setTimeout(r));
  expect(deleted).toEqual([]);
});

it('says when there are none, and when it failed', async () => {
  apps = [];
  await show();
  expect(target.textContent).toContain('None yet');
  void unmount(comp);
  fail = true;
  comp = mount(ConnectedApps, { target });
  await vi.waitFor(() => expect(toasts.list).toHaveLength(1));
});
