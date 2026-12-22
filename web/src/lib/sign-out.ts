import { api } from './api';
import { alertDialog } from './dialogs.svelte';
import { session } from './session.svelte';

/** Sign out in this browser, then go to the sign-in page (and from there on
 *  to `next`). */
export async function signOutHere(next?: string) {
  // Unsaved editor drafts hold file contents: don't leave them behind.
  const { markSignedOut, clearAllDrafts } = await import('./editor/drafts');
  const { signOut } = await import('./offline/app.svelte');
  markSignedOut(); // stops autosave in every tab before the drafts go
  // Queued uploads are cancelled (with their server sessions), then the
  // session ends, then every cached file, listing and queued upload goes
  // (offline too: then only the local part).
  const ended = await signOut(session.user?.id ?? null, () => api('POST', '/api/auth/logout'));
  await clearAllDrafts();
  if (!ended) {
    // (Offline: everything here is gone, and the server session is ended
    // the next time the app can reach it.)
    await alertDialog({ title: 'Signed out on this device', body: "The server couldn't be reached. Your data on this device is gone; the session on the server is ended the next time Strata is opened online.", ok: 'OK' });
  }
  location.href = '/login' + (next ? '?next=' + encodeURIComponent(next) : '');
}
