// The app's side of offline: who is signed in (for the service worker),
// the upload queue as the UI sees it, the "new version" prompt, and the
// sign-out that leaves nothing behind.

// (The queue, the cache and the chunker load on first use, not with the app.)
import { LAST_USER, META, SYNC_TAG, USER_KEY } from './keys';
import { isActive, movesOn, type Job } from './jobs';
import type { Deps } from './queue';
import { ApiError, type User } from '../api';

const Queue = () => import('./queue');
const Recent = () => import('./recent');

// ---------------------------------------------------------------- user

// (Pending until the first sign-in is recorded: the page can ask before
// the layout has said who is signed in.)
let firstRecorded: () => void = () => {};
let recorded: Promise<void> = new Promise((r) => (firstRecorded = r));
/** Settles once the signed-in user is recorded for offline use: files are
 *  only kept for whoever is recorded, so a "Keep offline" right after the
 *  page loads waits for it (at most 3 s: storage that never answers must
 *  not swallow the click). */
export const userRecorded = () => Promise.race([recorded, new Promise<void>((r) => setTimeout(r, 3000))]);

/** Someone is signed in: tell the service worker (it keys cached files by
 *  user), drop what other users left here, remember them for offline. */
export async function signedIn(u: User) {
  try {
    localStorage.setItem(LAST_USER, JSON.stringify({ id: u.id, username: u.username, is_admin: u.is_admin }));
  } catch {}
  // (Apart: with no Cache Storage, other users' queued uploads still go.)
  const done = (async () => {
    await import('./user').then((m) => m.recordUser(u.id)).catch(() => {});
    // (Read by the service worker of older versions, until it is replaced.)
    try {
      if (typeof caches !== 'undefined') await (await caches.open(META)).put(USER_KEY, new Response(String(u.id)));
    } catch {}
  })();
  recorded = done;
  await done;
  firstRecorded();
  try {
    await (await Recent()).keepOnlyUser(u.id);
  } catch {}
  dropOldUploadKeys();
}

/** The old uploader kept resume keys (named after file paths) in
 *  localStorage; nothing reads them now. */
function dropOldUploadKeys() {
  try {
    for (const k of Object.keys(localStorage)) if (k.startsWith('strata-upload:')) localStorage.removeItem(k);
  } catch {}
}

/** Did a request fail for want of the server (no answer, or a gateway
 *  answering for it), rather than with the server's own error? */
const unreachable = (e: unknown) => !(e instanceof ApiError) || e.status >= 502;

/** Offline, the user who was signed in last (until they sign out). */
export function lastUser(): User | null {
  try {
    const u = JSON.parse(localStorage.getItem(LAST_USER) ?? 'null');
    return u && Number.isInteger(u.id) ? u : null;
  } catch {
    return null;
  }
}

const PENDING_LOGOUT = 'strata-pending-logout';
/** Set at sign-out: other tabs see it change (a storage event) and leave. */
export const SIGNED_OUT = 'strata-signed-out';

/** Sign out: stop the upload queue (and wait for it), cancel queued uploads
 *  with their server sessions while still signed in, sign out, then delete
 *  every cache and the queue. Local data goes even when the server can't be
 *  reached; then the server session is ended on the next start (see
 *  `finishPendingLogout`). Resolves whether the server signed out. */
export async function signOut(user: number | null, logout: () => Promise<unknown>): Promise<boolean> {
  const [queue, recent] = await Promise.all([Queue(), Recent()]);
  queue.halt();
  // (Files still being stored stop too, before anything is deleted.)
  await Promise.race([Promise.all([draining, storing]), new Promise((r) => setTimeout(r, 3000))]);
  if (user !== null) await queue.abandonSessions(user, fetch).catch(() => {});
  let ended = true;
  // (The server answering with an error still ended nothing it can't end.)
  await logout().catch((e) => (ended = !unreachable(e)));
  dropOldUploadKeys();
  try {
    if (ended) localStorage.removeItem(PENDING_LOGOUT);
    else localStorage.setItem(PENDING_LOGOUT, '1');
  } catch {}
  try {
    localStorage.removeItem(LAST_USER);
  } catch {}
  await import('./user').then((m) => m.forgetUser()).catch(() => {});
  if (typeof caches !== 'undefined') await caches.delete(META).catch(() => false);
  await recent.clearAll().catch(() => {});
  uploads.jobs = [];
  // Every other open tab of the app leaves too (it would cache again).
  try {
    localStorage.setItem(SIGNED_OUT, String(Date.now()));
  } catch {}
  return ended;
}

/** A sign-out that couldn't reach the server: end that session now, before
 *  anything else. Resolves 'none' (nothing pending), 'done' (ended now: go
 *  to the sign-in page) or 'unreachable' (still pending). */
let finishing: Promise<'none' | 'done' | 'unreachable'> | null = null;
/** (One request at a time, shared by every caller: a late answer to a
 *  second logout would clear the cookie of a session started meanwhile.) */
export function finishPendingLogout(logout: () => Promise<unknown>): Promise<'none' | 'done' | 'unreachable'> {
  finishing ??= endPending(logout).finally(() => (finishing = null));
  return finishing;
}
async function endPending(logout: () => Promise<unknown>): Promise<'none' | 'done' | 'unreachable'> {
  try {
    if (!localStorage.getItem(PENDING_LOGOUT)) return 'none';
  } catch {
    return 'none';
  }
  try {
    await logout();
  } catch (e) {
    // Still unreachable: stay signed out here, try again next time.
    if (unreachable(e)) return 'unreachable';
  }
  try {
    localStorage.removeItem(PENDING_LOGOUT);
  } catch {}
  return 'done';
}

// ---------------------------------------------------------------- network

export const net = $state({ online: typeof navigator === 'undefined' ? true : navigator.onLine });
if (typeof window !== 'undefined') {
  window.addEventListener('online', () => (net.online = true));
  window.addEventListener('offline', () => (net.online = false));
}

// ---------------------------------------------------------------- uploads

export const uploads = $state<{ jobs: Job[] }>({ jobs: [] });

function changed(j: Job) {
  // (Another user's job, e.g. still being queued as they left: not listed.)
  if (queueUser !== null && j.user !== queueUser) return;
  const i = uploads.jobs.findIndex((x) => x.id === j.id);
  // (Out of `decide`: if it comes back there, it is asked about afresh.)
  if (i >= 0 && uploads.jobs[i].state === 'decide' && j.state !== 'decide') {
    dismissed.delete(j.id);
    sticky?.jobs.delete(j.id);
  }
  if (i >= 0) uploads.jobs[i] = j;
  else uploads.jobs.push(j);
  if (open?.id === j.id && j.state !== 'decide') open.ctl.abort();
  // (Asked when it comes to that, in a tab the user is looking at.)
  if (j.state === 'decide' && typeof document !== 'undefined' && document.visibilityState === 'visible') void askAboutUploads();
}

let queueUser: number | null = null;
let drainStop: AbortController | null = null;
let storing: Promise<unknown> = Promise.resolve();
let draining: Promise<unknown> | null = null;
let again = false;
let onDone: ((j: Job) => void) | null = null;

const deps = (): Deps => ({
  fetch: (u, i) => fetch(u, i),
  chunk: async (b, signal) => (await import('./chunks')).chunkFile(b, signal),
  sleep: (a) => new Promise((r) => setTimeout(r, 1000 * 2 ** a)),
  online: () => navigator.onLine,
  whoami: async () => {
    try {
      const r = await fetch('/api/auth/me', { headers: { 'x-strata': '1' } });
      return r.ok ? ((await r.json()) as { id: number }).id : null;
    } catch {
      return null;
    }
  },
  changed: (j) => {
    changed(j);
    // (Failed and cancelled ones end too: the folder shows what is there.)
    if (!isActive(j) && j.user === queueUser) onDone?.(j);
  }
});

/** Work through the queue now (one run at a time; a request meanwhile runs
 *  it again afterwards). */
export function pump() {
  const user = queueUser;
  if (user === null) return;
  if (draining) {
    again = true;
    return;
  }
  const stop = (drainStop = new AbortController()).signal;
  draining = Queue()
    .then((queue) => queue.drain(user, deps(), stop))
    .then((out) => {
      // Stopped by the network while the device says it is online (the
      // server was unreachable for a while): try again later by itself.
      if (out === 'offline' && navigator.onLine) {
        clearTimeout(retryTimer);
        retryTimer = setTimeout(pump, retryDelay);
        retryDelay = Math.min(retryDelay * 2, 5 * 60_000);
      } else retryDelay = 15_000;
    })
    .catch(() => {})
    .finally(() => {
      draining = null;
      if (again) {
        again = false;
        pump();
      }
    });
}
let retryTimer: ReturnType<typeof setTimeout> | undefined;
let retryDelay = 15_000;

/** Start the queue for a user: what was left (app open), and again
 *  whenever the network comes back. `done`: a job finished. */
export async function startQueue(user: number, done: (j: Job) => void) {
  // Someone else signed in in this tab: the previous user's queue stops
  // here, and their uploads leave the list (they stay theirs, stored).
  if (queueUser !== null && queueUser !== user) {
    // (The new user first, so nothing that ends meanwhile pumps the old.)
    queueUser = user;
    // (Their answers aren't the new user's, nor their dialog.)
    sticky = null;
    dismissed.clear();
    open?.ctl.abort();
    again = false;
    drainStop?.abort();
    clearTimeout(retryTimer);
    await draining;
    uploads.jobs = [];
  }
  queueUser = user;
  onDone = done;
  const loaded = await Queue()
    .then((queue) => queue.jobs(user))
    .catch(() => [] as Job[]);
  // (Merged: files added while this was loading stay listed.)
  const known = new Set(uploads.jobs.map((j) => j.id));
  uploads.jobs = [...uploads.jobs, ...loaded.filter((j) => !known.has(j.id))];
  pump();
  // (In a tab being looked at: a hidden one asks once shown.)
  if (uploads.jobs.some((j) => j.state === 'decide') && document.visibilityState === 'visible') void askAboutUploads();
}
if (typeof window !== 'undefined') window.addEventListener('online', () => pump());

/** Jobs finished or dropped elsewhere (another tab, the worker) leave this
 *  tab's list when it comes back to the foreground. */
async function refresh() {
  const user = queueUser;
  if (user === null) return;
  let stored: Job[];
  try {
    stored = await (await Queue()).jobs(user);
  } catch {
    return; // (can't read it now: leave the list as it is)
  }
  const byId = new Map(stored.map((j) => [j.id, j]));
  const wasActive = new Set(uploads.jobs.filter(isActive).map((j) => j.id));
  const wasDeciding = new Set(uploads.jobs.filter((j) => j.state === 'decide').map((j) => j.id));
  const gone = uploads.jobs.filter((j) => isActive(j) && !byId.has(j.id));
  // The stored state wins (another context may have moved it on or failed it).
  uploads.jobs = uploads.jobs.filter((j) => !gone.includes(j)).map((j) => {
    const s = byId.get(j.id);
    return s && isActive(j) ? { ...s, blob: j.blob } : j;
  });
  // (Only what changed refreshes the folder.)
  const ended = uploads.jobs.filter((j) => !isActive(j) && byId.has(j.id) && wasActive.has(j.id));
  // (Out of `decide` elsewhere: if it comes back there, it is asked afresh.)
  for (const j of uploads.jobs) {
    if (j.state !== 'decide' && wasDeciding.has(j.id)) {
      dismissed.delete(j.id);
      sticky?.jobs.delete(j.id);
    }
  }
  for (const j of [...gone, ...ended]) onDone?.(j);
  // (Finished elsewhere: let go of their bytes and owner locks here.)
  const queue = await Queue();
  for (const j of gone) await queue.remove(j.id).catch(() => {});
  // (Answered elsewhere meanwhile: its dialog goes. A name found taken
  // while this tab was hidden is asked about now.)
  if (open && uploads.jobs.find((j) => j.id === open!.id)?.state !== 'decide') open.ctl.abort();
  if (uploads.jobs.some((j) => j.state === 'decide')) void askAboutUploads();
}
if (typeof document !== 'undefined')
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible') void refresh();
  });

/** Queue files for upload. */
export async function enqueue(user: number, items: { file: File; path: string }[]) {
  const queue = await Queue();
  const keeping: Promise<unknown>[] = [];
  for (const { file, path } of items) {
    const j = queue.newJob(user, path, file);
    // Shown and uploading at once; its bytes are stored for later (resume
    // after a reload) meanwhile. A job done before that finished has its
    // stored bytes dropped again.
    await queue.save(j);
    queue.holdBytes(j.id, file); // (only once it is queued: nothing held for nothing)
    changed(j);
    // (One file at a time: storing as buffers reads a file into memory.)
    storing = storing
      .then(() => queue.keepBytes(j.id, file))
      .then(async () => {
        if (!(await queue.exists(j.id))) await queue.remove(j.id);
      })
      .catch(() => {});
    keeping.push(storing);
  }
  pump();
  await Promise.all(keeping);
}

/** Background Sync (where the browser has it): asked for when this page
 *  goes away or offline with uploads left, so the worker finishes them
 *  without a tab. (While a tab is open, it runs the queue itself.) */
async function askForSync() {
  // (Not for uploads waiting for an answer: the worker can't give it.)
  if (!uploads.jobs.some(movesOn)) return;
  try {
    const reg = await navigator.serviceWorker?.ready;
    await (reg as ServiceWorkerRegistration & { sync?: { register(t: string): Promise<void> } })?.sync?.register(SYNC_TAG);
  } catch {}
}
if (typeof window !== 'undefined') {
  window.addEventListener('offline', () => void askForSync());
  window.addEventListener('pagehide', () => void askForSync());
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'hidden') void askForSync();
  });
}

/** Resolves false when it is too late (the file is being saved). */
export async function cancelUpload(id: string): Promise<boolean> {
  if (!(await (await Queue()).cancel(id, { fetch: (u, i) => fetch(u, i), changed }))) return false;
  uploads.jobs = uploads.jobs.filter((j) => j.id !== id);
  return true;
}

/** Retry a failed upload. False if its bytes are gone (add it again). */
export async function retryUpload(id: string): Promise<boolean> {
  const queue = await Queue();
  const j = await queue.load(id);
  if (!j) return false;
  if (!(await queue.hasBytes(id))) return false;
  // (The old session goes: retrying starts a new one.)
  if (j.session) await fetch(`/api/uploads/${j.session}`, { method: 'DELETE', headers: { 'x-strata': '1' } }).catch(() => {});
  const n = queue.step(j, { t: 'retry' });
  // (Cancelled elsewhere meanwhile: not brought back.)
  if (!(await queue.update(n))) {
    uploads.jobs = uploads.jobs.filter((x) => x.id !== id);
    return true;
  }
  changed(n);
  pump();
  return true;
}

/** The answer to an upload whose name is taken: go on replacing or keeping
 *  both, or (skip) drop it. False if it can't go on (gone meanwhile). */
export async function resolveUpload(id: string, choice: 'replace' | 'rename' | 'skip'): Promise<boolean> {
  if (choice === 'skip') return cancelUpload(id);
  const queue = await Queue();
  if (queueUser === null) return false;
  const { job, ok } = await queue.answer(id, queueUser, choice);
  if (!ok) {
    // (Moved on or gone meanwhile, e.g. answered in another tab, or failed
    // for its lost bytes: shown so.)
    if (job) changed(job);
    else uploads.jobs = uploads.jobs.filter((x) => x.id !== id);
    return false;
  }
  changed(job!);
  pump();
  return true;
}

/** Uploads waiting for a decision are asked about, one dialog at a time.
 *  "Apply to all" answers the rest while these uploads go on, the ones
 *  found taken later too. Closing the dialog leaves those waiting in the
 *  uploads panel, not asked about again. */
let asking = false;
const dismissed = new Set<string>();
/** "Apply to all": the answer, and the uploads it covers (those there when
 *  it was given: a file added later is asked about). */
let sticky: { action: 'replace' | 'rename' | 'skip'; jobs: Set<string> } | null = null;
/** The dialog open now: withdrawn when its upload is answered elsewhere. */
let open: { id: string; ctl: AbortController } | null = null;
async function askAboutUploads() {
  if (asking) return;
  asking = true;
  try {
    const { conflictDialog, withdrawn } = await import('$lib/dialogs.svelte');
    for (;;) {
      // (Only this user's: another's left during a switch is not theirs to answer.)
      const waiting = uploads.jobs.filter((j) => j.state === 'decide' && j.user === queueUser && !dismissed.has(j.id));
      const j = waiting[0];
      if (!j) break;
      let action = sticky?.jobs.has(j.id) ? sticky.action : null;
      if (!action) {
        const name = j.path.slice(j.path.lastIndexOf('/') + 1);
        const ctl = new AbortController();
        open = { id: j.id, ctl };
        const before = withdrawn.all;
        const c = await conflictDialog({
          title: `A ${j.existing?.is_dir ? 'folder' : 'file'} named “${name}” is already there`,
          // (Its commit may have gone through before the connection dropped.)
          body: j.maybeSaved && !j.existing?.is_dir && j.existing?.size === j.size ? 'It may be this same upload, saved before the connection dropped. Replace saves it again; Skip leaves it as it is.' : undefined,
          name,
          existing: j.existing ?? { is_dir: false },
          incoming: { is_dir: false, size: j.size, mtime: new Date(j.lastModified).toISOString() },
          // (Uploads still going may find their names taken too.)
          remaining: uploads.jobs.filter((x) => x.id !== j.id && x.user === queueUser && ((x.state === 'decide' && !dismissed.has(x.id)) || movesOn(x))).length,
          rest: 'Apply to the other uploads whose names are taken',
          stop: 'Later',
          signal: ctl.signal
        });
        open = null;
        if (!c) {
          // Answered elsewhere (the panel, another tab): the next one.
          if (ctl.signal.aborted) continue;
          // Withdrawn by leaving the page: asked again on the next one.
          if (withdrawn.all !== before) break;
          // Later: they wait in the uploads panel (those found taken while
          // it was open too), said so.
          const later = uploads.jobs.filter((w) => w.state === 'decide' && w.user === queueUser);
          for (const w of later) dismissed.add(w.id);
          if (later.length > 1) {
            const { toast } = await import('$lib/toast.svelte');
            toast(`${later.length} uploads wait for an answer in the uploads panel.`, 'info');
          }
          break;
        }
        action = c.action;
        if (c.all) sticky = { action, jobs: new Set(uploads.jobs.filter(isActive).map((x) => x.id)) };
      }
      // (A folder can't be replaced by a file: that one keeps both.)
      const choice = action === 'replace' && j.existing?.is_dir ? 'rename' : action;
      // (One that can't be answered now stays in the panel; the rest go on.)
      try {
        if (!(await resolveUpload(j.id, choice))) {
          dismissed.add(j.id);
          const { toast } = await import('$lib/toast.svelte');
          toast(`“${j.path}” was answered or ended meanwhile.`, 'info');
        }
      } catch (e) {
        dismissed.add(j.id);
        const { toast } = await import('$lib/toast.svelte');
        toast(`Couldn't go on with “${j.path}”: ${e instanceof Error ? e.message : e}`, 'error');
      }
    }
  } catch (e) {
    // The dialog itself couldn't be shown (its code didn't load, offline
    // after an update): they wait in the uploads panel, not asked about in
    // a loop.
    console.error('could not ask about uploads', e);
    for (const w of uploads.jobs) if (w.state === 'decide' && w.user === queueUser) dismissed.add(w.id);
  } finally {
    asking = false;
    // (One found taken meanwhile, e.g. while "Later" was being said, or a
    // dialog withdrawn by leaving the page: asked now.)
    if (uploads.jobs.some((j) => j.state === 'decide' && j.user === queueUser && !dismissed.has(j.id))) setTimeout(() => void askAboutUploads(), 0);
  }
}

/** Done, failed and cancelled jobs leave the list (failed ones the queue too). */
export async function clearFinished() {
  const queue = await Queue();
  for (const j of uploads.jobs) {
    if (j.state !== 'failed') continue;
    // (Its server session and staged chunks go too.)
    if (j.session) await fetch(`/api/uploads/${j.session}`, { method: 'DELETE', headers: { 'x-strata': '1' } }).catch(() => {});
    await queue.remove(j.id);
  }
  uploads.jobs = uploads.jobs.filter((j) => isActive(j));
}

// ---------------------------------------------------------------- update

export const update = $state({ ready: false });
let waiting: ServiceWorker | null = null;

/** Watch for a new version of the app: it installs, waits, and the UI
 *  offers a reload (which hands over to it). */
export async function watchUpdates() {
  if (typeof navigator === 'undefined' || !navigator.serviceWorker) return;
  // (On a first visit the worker registers after the page loads: wait.)
  const reg = await navigator.serviceWorker.ready;
  const offer = (w: ServiceWorker | null) => {
    // (A first install has no controller: nothing to replace.)
    if (w && navigator.serviceWorker.controller) {
      waiting = w;
      update.ready = true;
    }
  };
  const follow = (w: ServiceWorker | null) =>
    w?.addEventListener('statechange', () => {
      if (w.state === 'installed') offer(w);
    });
  offer(reg.waiting);
  follow(reg.installing); // (one already installing when the app started)
  reg.addEventListener('updatefound', () => follow(reg.installing));
  // A new worker took over (from this tab or another). The tab that asked
  // reloads; any other tab (whose uploads must not be cut off) gets the
  // banner, and reloads when its user says so. The first worker claiming
  // a fresh page is no new version.
  let controlled = !!navigator.serviceWorker.controller;
  let reloading = false;
  navigator.serviceWorker.addEventListener('controllerchange', () => {
    if (reloading) return;
    if (asked) {
      reloading = true;
      location.reload();
    } else if (!controlled) {
      controlled = true;
    } else {
      waiting = null; // (already active: Reload just reloads)
      update.ready = true;
    }
  });
  // Look for a new version when the app comes back to the foreground.
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible') void reg.update().catch(() => {});
  });
}

let asked = false;
export function applyUpdate() {
  asked = true;
  // (Activated by another tab meanwhile: nothing to hand over to.)
  if (!waiting || waiting.state === 'activated' || waiting.state === 'redundant') return location.reload();
  waiting.postMessage('skip-waiting');
}
