// The keyboard shortcuts sheet (`?`, or from ⌘K): loaded on first use to
// keep it out of the startup bundle. The root layout renders it once loaded.
import type { Component } from 'svelte';
import { staleApp } from '$lib/lazy';

export const shortcuts = $state<{ open: boolean; component: Component | null }>({ open: false, component: null });
let loading: Promise<void> | null = null;

export function openShortcuts() {
  shortcuts.open = true;
  loading ??= import('$lib/components/shell/Shortcuts.svelte').then(
    (m) => void (shortcuts.component = m.default),
    (err) => {
      loading = null;
      shortcuts.open = false;
      staleApp(err);
    }
  );
}
