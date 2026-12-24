// The files page's state and actions: the listing of one folder, the
// selection, the open viewer/editor/details, and what can be done to
// entries. Components get this controller and never call the API.
// (Bulk actions live in ./bulk, loaded on first use.)
import { goto } from '$app/navigation';
import { tick, untrack } from 'svelte';
import { api, contentUrl, previewUrl, thumbUrl, type Entry } from '$lib/api';
import { join, parent, isImage } from '$lib/format';
import { loadPlaceholders, NONE, type Placeholders } from '$lib/image/placeholders';
import { Selection, loadPref, nextSort, savePref, sortEntries, type Sort, type SortKey } from './listing';
import { enqueue as queueFiles, userRecorded } from '$lib/offline/app.svelte';
import { reloadMounts } from '$lib/mounts.svelte';
import { session } from '$lib/session.svelte';
import { staleApp } from '$lib/lazy';
import { toast, toastError } from '$lib/toast.svelte';
import { openShortcuts } from '$lib/shortcuts.svelte';
import { isTypeAhead, step, TypeAhead } from './keyboard';

const Recent = () => import('$lib/offline/recent');
// (A part that can't load, say after a deploy, goes to staleApp, which
// reloads into the new version or says so; the action does nothing.)
const lazy =
  <T>(load: () => Promise<T>) =>
  (): Promise<T | null> =>
    load().catch((e) => {
      void staleApp(e);
      return null;
    });
const Bulk = lazy(() => import('./bulk'));
const Actions = lazy(() => import('./actions'));

export type Mount = { id: number; mode: string; connection_name: string; path: string; offline?: boolean; trash?: boolean };
export type ViewerItem = { name: string; size: number; src: string; download: string; path: string; thumb?: string; poster?: string; mtime: string; etag: string | null };
export type Hit = { path: string; name: string; is_dir: boolean; size: number; mtime: string };

const SORT_KEYS = ['name', 'size', 'mtime'] as const;
// Phones have no column headers to click, so one menu holds every order.
export const SORT_CHOICES: [string, Sort][] = [
  ['Name, A to Z', { key: 'name', desc: false }],
  ['Name, Z to A', { key: 'name', desc: true }],
  ['Newest first', { key: 'mtime', desc: true }],
  ['Oldest first', { key: 'mtime', desc: false }],
  ['Largest first', { key: 'size', desc: true }],
  ['Smallest first', { key: 'size', desc: false }]
];

/** The actions menu: for one entry, for the selection, or for the folder
 *  itself (a right-click on empty space), opened at a point on screen. */
export type Menu = ({ kind: 'entry'; e: Entry } | { kind: 'selection' } | { kind: 'empty' }) & { x: number; y: number };

/** The element showing an entry (a row or a card), when rendered. */
const entryEl = (name: string) => document.querySelector<HTMLElement>(`[data-entry="${CSS.escape(name)}"]`);
/** A dialog is up (confirm, rename, picker, shortcuts): keys are its, even
 *  when focus fell to the page from a click on its text. */
const modalOpen = () => !!document.querySelector('dialog[open]');
/** The page itself or the file list (not a button or panel elsewhere). */
const inList = (t: HTMLElement | null) =>
  t === null || t === document.body || !!t.closest('[data-entry]') || (!!t.closest('[role=grid]') && !t.closest('input, button, a, select, textarea'));

export const names = (items: Entry[]) => (items.length === 1 ? `“${items[0].name}”` : `${items.length} items`);

export class FilesController {
  readonly #url: () => URL;
  /** The folder asked for (?p=). */
  get path() {
    return this.#url().searchParams.get('p') ?? '';
  }
  entries = $state<Entry[]>([]);
  // The folder `entries` belong to. It lags `path` until a new listing
  // arrives, and every action on an entry joins with it, never with `path`.
  listedPath = $state('');
  /** Placeholders of the listed folder's images, by name (see image/placeholders). */
  placeholders = $state<Placeholders>(NONE);
  mount = $state<Mount | null>(null);
  editing = $state<string | null>(null);
  loading = $state(false);
  error = $state('');
  /** The folder isn't there (moved, deleted, a stale link): no retry. */
  missing = $state(false);
  /** The listing shown came from the offline cache, saved at this time. */
  offlineAt = $state<string | null>(null);
  /** Paths kept offline ("Keep offline"). */
  pinned = $state(new Set<string>());
  query = $state('');
  hits = $state<Hit[] | null>(null);
  menu = $state<Menu | null>(null);
  /** The entry with keyboard focus (by name), the list's one tab stop. */
  focus = $state<string | null>(null);
  /** Items to a row: 1 for the list, more in the grid (set by the view). */
  cols = $state(1);
  /** Rows in view: what PageUp and PageDown move by. */
  pageRows = $state(10);
  /** Scrolls the view to the item at an index (set by the view). */
  scrollTo: ((i: number) => void) | null = null;
  /** The upload pickers (set by the toolbar). */
  chooseFiles: (() => void) | null = null;
  chooseFolder: (() => void) | null = null;
  takePhoto: (() => void) | null = null;
  /** Where each folder was scrolled to (by view and path): it opens there
   *  again, back from a subfolder say. */
  readonly scrolls = new Map<string, number>();
  // Keyboard focus went to a new folder's first item by default (not to the
  // folder we came out of): `scrolledTo` may move it to where the view is.
  #landed = false;
  get scrollKey() {
    return `${this.view}:${this.listedPath}`;
  }
  /** The view put a folder back at its saved offset, with the item at
   *  `index` first in view: focus that came with the folder starts there
   *  (not back at the top, which would scroll the view away again). */
  scrolledTo(index: number) {
    if (this.#landed && this.focus === this.sorted[0]?.name) this.focus = this.order[index] ?? this.focus;
    this.#landed = false;
  }
  #typeAhead = new TypeAhead();
  /** Where the last Shift move ended, and the anchor it left. */
  #run: { at: number; anchor: string; to: number; before: Set<string> } | null = null;
  viewerIndex = $state(-1);
  viewerItems = $state<ViewerItem[]>([]);
  // The details panel, by entry name in the listed folder.
  details = $state<string | null>(null);
  dragging = $state(false);
  // While a bulk action runs, the selection bar and Delete key wait.
  busy = $state(false);

  // Sorting, view mode and selection. Preferences stay in this browser.
  sort = $state<Sort>({
    key: loadPref<SortKey>('strata-sort-key', SORT_KEYS, 'name'),
    desc: loadPref('strata-sort-desc', ['0', '1'] as const, '0') === '1'
  });
  view = $state(loadPref('strata-view', ['list', 'grid'] as const, 'list'));
  readonly selection = new Selection();

  readonly sorted = $derived(sortEntries(this.entries, this.sort));
  readonly order = $derived(this.sorted.map((e) => e.name));
  readonly byName = $derived(new Map(this.entries.map((e) => [e.name, e])));
  // From the selection, not a scan of the folder: cheap in big folders.
  readonly picked = $derived([...this.selection.names].flatMap((n) => this.byName.get(n) ?? []));
  readonly focusIndex = $derived(this.focus === null ? -1 : this.order.indexOf(this.focus));
  readonly detailsEntry = $derived(this.details === null ? undefined : this.byName.get(this.details));
  readonly crumbs = $derived(this.path ? this.path.split('/').map((n, i, a) => ({ name: n, path: a.slice(0, i + 1).join('/') })) : []);

  #seq = 0;
  // ?f=name opens a file's details once its folder lists (links from ⌘K).
  #appliedF = '';

  /** `url`: the page's URL (reactive). */
  constructor(url: () => URL) {
    this.#url = url;
  }

  /** The page's effects; call once while the page initialises. */
  start() {
    // A new folder starts with nothing selected, both when asked for and when
    // its listing replaces the old one (a pick made on the old rows must not
    // carry over to a same-named file). A refresh keeps what's still there.
    $effect(() => {
      void this.path;
      void this.listedPath;
      this.selection.clear();
    });
    $effect(() => {
      const o = this.order;
      untrack(() => this.selection.prune(o));
    });
    // Gone after a refresh (deleted, renamed elsewhere): close.
    $effect(() => {
      if (this.details !== null && !this.loading && !this.detailsEntry) this.details = null;
    });
    $effect(() => {
      const p = this.path;
      untrack(() => void this.load(p));
    });
    // Live updates: the server pushes the journal cursor; refresh on change.
    $effect(() => {
      let ws: WebSocket | null = null;
      let timer: ReturnType<typeof setTimeout>;
      let closed = false;
      const connect = () => {
        ws = new WebSocket(`${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/api/ws`);
        let first = true;
        ws.onmessage = () => {
          if (first) return void (first = false);
          clearTimeout(timer);
          // Renames and moves can shift mount paths too, so the sidebar refreshes.
          // A bulk action refreshes once at its end.
          timer = setTimeout(() => this.busy || this.refresh(), 300);
        };
        ws.onclose = () => void (closed || setTimeout(connect, 3000));
      };
      connect();
      return () => {
        closed = true;
        ws?.close();
      };
    });
    // Every file shown in the viewer (opened, or reached with next and
    // previous) goes into the recent-files cache, if it fits, for offline.
    $effect(() => {
      const it = this.viewerIndex >= 0 ? this.viewerItems[this.viewerIndex] : undefined;
      if (!it || !session.user || this.offlineAt) return;
      const user = session.user.id;
      void userRecorded().then(Recent).then((r) => r.remember(user, it.path, it.etag, contentUrl(it.path), it.size)).catch(() => {});
    });
    // Back online: the folder again (and no "offline" banner).
    $effect(() => {
      const back = () => void ((this.offlineAt || this.error) && this.load());
      window.addEventListener('online', back);
      return () => window.removeEventListener('online', back);
    });
    $effect(() => {
      const done = (e: Event) => void (parent((e as CustomEvent<string>).detail) === this.path && this.load());
      window.addEventListener('strata-upload-done', done);
      return () => window.removeEventListener('strata-upload-done', done);
    });
    $effect(() => {
      const q = this.query.trim();
      if (!q) return void (this.hits = null);
      const t = setTimeout(async () => {
        try {
          this.hits = (await api('GET', `/api/search?q=${encodeURIComponent(q)}`)).hits;
        } catch {
          this.hits = [];
        }
      }, 200);
      return () => clearTimeout(t);
    });
  }

  async load(p = this.path) {
    const my = ++this.#seq;
    this.loading = true;
    this.error = '';
    this.missing = false;
    try {
      const meta: { offlineAt?: string | null } = {};
      const r = await api('GET', `/api/files/list?path=${encodeURIComponent(p)}`, undefined, meta);
      // (A stale answer never replaces a newer one.)
      if (my !== this.#seq) return;
      this.offlineAt = meta.offlineAt ?? null;
      void this.loadPins();
      this.entries = r.entries;
      if (this.listedPath !== p) {
        this.details = null;
        this.placeholders = NONE;
        // (Keyboard focus was on an item of the old folder: if the list has
        // it, it goes to the folder we came out of, or the first item.)
        const from = this.#cameFrom;
        this.#cameFrom = null;
        const was = this.focus !== null || from !== null;
        const back = from !== null && this.byName.has(from);
        this.focus = this.listFocused && was ? (back ? from : (this.sorted[0]?.name ?? null)) : null;
        this.#landed = this.focus !== null && !back;
        this.#run = null;
      }
      // (Not for a listing from the offline cache: nothing would answer.)
      if (!this.offlineAt && r.entries.some((e: Entry) => !e.is_dir && isImage(e.name)))
        void loadPlaceholders(p).then((ph) => {
          if (my === this.#seq) this.placeholders = ph;
        });
      this.listedPath = p;
      const u = this.#url();
      const f = u.searchParams.get('f');
      if (f && this.#appliedF !== u.href && (u.searchParams.get('p') ?? '') === p) {
        this.#appliedF = u.href;
        if (r.entries.some((e: Entry) => e.name === f)) this.details = f;
      }
      this.mount = r.mount;
    } catch (e) {
      if (my === this.#seq) {
        this.error = (e as Error).message;
        this.missing = (e as { status?: number }).status === 404;
        this.entries = [];
        this.offlineAt = null;
      }
    } finally {
      if (my === this.#seq) this.loading = false;
    }
  }

  /** The folder and the sidebar's mounts again. */
  async refresh() {
    await this.load();
    reloadMounts();
  }

  setSort(s: Sort) {
    this.sort = { ...s };
    savePref('strata-sort-key', s.key);
    savePref('strata-sort-desc', s.desc ? '1' : '0');
  }
  sortBy = (key: SortKey) => this.setSort(nextSort(this.sort, key));
  setView(v: 'list' | 'grid') {
    this.view = v;
    savePref('strata-view', v);
  }

  /** Row/card clicks: modifier keys select, and while anything is selected
   *  a plain click selects too (no keyboard modifiers on phones). Enter on
   *  a name (a click with detail 0) always opens. */
  activate(e: Entry, ev: MouseEvent) {
    if (ev.shiftKey) this.selection.range(e.name, this.order);
    else if (ev.ctrlKey || ev.metaKey || (this.selection.size && ev.detail !== 0)) this.selection.toggle(e.name);
    else this.open(e);
  }
  check(e: Entry, ev: MouseEvent) {
    ev.stopPropagation();
    const box = ev.currentTarget as HTMLInputElement;
    if (ev.shiftKey) this.selection.range(e.name, this.order);
    else this.selection.toggle(e.name);
    // The box flipped itself; the range may say otherwise.
    box.checked = this.selection.has(e.name);
  }

  /** Keys anywhere on the page (the list's own are in `onListKeys`). */
  onKeys = (ev: KeyboardEvent) => {
    // (The menu handles its own keys; this is for one that hasn't shown
    // yet, or couldn't load.)
    if (this.menu && ev.key === 'Escape') return void (this.menu = null);
    if (this.viewerIndex >= 0 || this.editing || this.menu || this.hits || modalOpen()) return;
    if (ev.key === 'Escape' && !this.selection.size && this.details !== null) return void (this.details = null);
    const t = ev.target as HTMLElement | null;
    if (t?.closest('input:not([type=checkbox]), textarea, select, [contenteditable]')) return;
    if ((ev.ctrlKey || ev.metaKey) && ev.key.toLowerCase() === 'a') {
      ev.preventDefault();
      this.selection.toggleAll(this.order);
    } else if (ev.key === 'Escape' && this.selection.size) this.selection.clear();
    // Delete, or Cmd+Backspace on a Mac (its delete key is Backspace): the
    // selection, or with none, the focused item. (With Shift: for good, past
    // the trash.)
    else if ((ev.key === 'Delete' || (ev.key === 'Backspace' && ev.metaKey)) && (this.selection.size || this.#focusedToDelete(t)) && !this.busy) {
      ev.preventDefault();
      const sel = this.selection.size > 0;
      void this.removeItems(sel ? this.picked : [this.#focusedToDelete(t)!], sel, ev.shiftKey);
    }
    // Up a folder: Backspace (as in a file manager) or Alt+Up.
    // (Backspace from the page only while the list had focus last: a click
    // on text elsewhere, like the details panel, leaves focus on the page
    // too. Alt+Up from the page always.)
    else if (((ev.key === 'Backspace' && !ev.metaKey && !ev.ctrlKey && inList(t) && ((t !== document.body && t !== null) || this.listFocused)) || (ev.key === 'ArrowUp' && ev.altKey && inList(t))) && this.path) {
      ev.preventDefault();
      // (Keyboard focus stays in the list, on the folder we came out of.)
      this.#cameFrom = this.path.slice(this.path.lastIndexOf('/') + 1);
      void goto(`/?p=${encodeURIComponent(parent(this.path))}`, { keepFocus: this.listFocused });
    } else if (ev.key === '?' && !ev.ctrlKey && !ev.metaKey) {
      ev.preventDefault();
      openShortcuts();
    }
    // Focus is nowhere (the page itself): arrows and letters start in the list.
    // (Only those: Enter, Space or F2 would act on an item that shows no focus.)
    // (Not after a click elsewhere: there the keys scroll the page or a panel.)
    else if ((t === document.body || t === null) && this.listFocused && (isTypeAhead(ev) || step(ev.key, -1, 1) !== null)) this.onListKeys(ev);
  };

  /** The focused item, if a key from `t` may delete it (not a mount). */
  #focusedToDelete(t: HTMLElement | null) {
    const e = this.focusIndex >= 0 ? this.sorted[this.focusIndex] : undefined;
    return e && !e.mount_id && t?.closest('[data-entry]') ? e : undefined;
  }

  /** Keys on the list or grid: move, select, open, act on the focused item. */
  onListKeys = (ev: KeyboardEvent) => {
    if (this.menu || ev.defaultPrevented || this.viewerIndex >= 0 || this.editing || this.hits || modalOpen()) return;
    const t = ev.target as HTMLElement | null;
    // (Not from a field, nor a button or link that has focus after a click:
    // Enter and Space are theirs. A row's own checkbox and buttons are out of
    // the tab order, so focus lands there only from a click: other keys still
    // move in the list.)
    const control = t?.closest<HTMLElement>('input, textarea, select, button, a, [contenteditable]');
    if (control) {
      const inRow = control.tabIndex === -1 && control.closest('[data-entry]');
      if (!inRow || ev.key === 'Enter' || ev.key === ' ') return;
    }
    const at = this.focusIndex;
    // (From the grid's own blank space or the page, no item shows focus:
    // keys move, but don't act on one.)
    const away = t !== null && !t.closest('[data-entry]');
    const e = at >= 0 && !away ? this.sorted[at] : undefined;
    const to = ev.altKey || ev.ctrlKey || ev.metaKey ? null : step(ev.key, at, this.sorted.length, this.cols, this.pageRows);
    // (Any other key ends a Shift run; a held Shift repeats its own keydown.)
    if ((to === null || !ev.shiftKey) && ev.key !== 'Shift') this.#run = null;
    if (to !== null) {
      ev.preventDefault();
      // Shift extends the selection from where it started.
      if (ev.shiftKey && to !== at) {
        // (A new run starts at the focused item, selected; a run goes on
        // while each Shift move starts where the last one ended, and covers
        // just the items from its start to focus: backing off unselects.)
        let run = this.#run;
        // (A run whose start has gone from the folder starts over.)
        if (!run || run.at !== at || this.selection.anchor !== run.anchor || !this.byName.has(run.anchor)) {
          run = e ? { at, anchor: e.name, to: at, before: new Set(this.selection.names) } : null;
        }
        if (run) {
          const a = this.order.indexOf(run.anchor);
          const [lo, hi] = a < run.to ? [a, run.to] : [run.to, a];
          for (let i = lo; i <= hi; i++) if (!run.before.has(this.order[i])) this.selection.names.delete(this.order[i]);
          this.selection.names.add(run.anchor);
          this.selection.anchor = run.anchor;
          this.selection.range(this.order[to], this.order);
          this.#run = { ...run, at: to, to };
        }
      }
      return this.focusAt(to);
    }
    if (ev.key === 'ContextMenu' || (ev.key === 'F10' && ev.shiftKey)) {
      ev.preventDefault();
      this.menuKeyAt = performance.now();
      return this.openMenuAt(e ?? null, null);
    }
    if (!e) {
      if (isTypeAhead(ev) && ev.key !== '?') this.#jump(ev, at);
      return;
    }
    if (ev.key === 'Enter' && !ev.altKey && !ev.ctrlKey && !ev.metaKey) {
      ev.preventDefault();
      this.open(e);
    } else if (ev.key === ' ') {
      ev.preventDefault();
      if (ev.shiftKey) this.selection.range(e.name, this.order);
      else this.selection.toggle(e.name);
    } else if (ev.key === 'F2' && !e.mount_id) {
      ev.preventDefault();
      void this.rename(e);
    }
    // Details: Alt+Enter (as Properties on Windows) or Ctrl/Cmd+I (as Get
    // Info on a Mac). (Not a bare letter: letters jump to names.)
    else if ((ev.key === 'Enter' && ev.altKey) || ((ev.ctrlKey || ev.metaKey) && !ev.altKey && ev.key.toLowerCase() === 'i')) {
      ev.preventDefault();
      this.details = this.details === e.name ? null : e.name;
    } else if (isTypeAhead(ev) && ev.key !== '?') this.#jump(ev, at);
  };

  #jump(ev: KeyboardEvent, at: number) {
    const i = this.#typeAhead.find(ev.key, at, this.order);
    if (i < 0) return;
    ev.preventDefault();
    this.focusAt(i);
  }

  /** Focus the item at `i`: scrolled into view first, so focus never lands
   *  on a row that isn't rendered. */
  async focusAt(i: number) {
    const name = this.order[i];
    if (name === undefined) return;
    this.focus = name;
    this.scrollTo?.(i);
    await tick();
    entryEl(name)?.focus({ preventScroll: true });
  }

  /** The tab stop when the list is entered: the focused item if it is
   *  rendered, else the first one in view (`shown`; rendered rows above it
   *  are out of sight). */
  isTabStop(name: string, rendered: string[], shown = rendered[0]) {
    return this.focus !== null && rendered.includes(this.focus) ? name === this.focus : name === shown;
  }

  /** Whether keyboard focus is in the list: when a refresh takes away the
   *  focused element (the item went, or moved to another row of the grid),
   *  focus goes back to the list, not to the page. */
  listFocused = true;
  /** A press anywhere: the list is where keys go only if it was on the list. */
  onPointerDown = (ev: PointerEvent) => {
    this.listFocused = !!(ev.target as Element | null)?.closest?.('[role=grid]');
  };
  #lastIndex = 0;
  /** The folder Backspace left, to focus in its parent. */
  #cameFrom: string | null = null;
  /** When the focused item `from` goes, focus `to` (its new name). */
  #expect: { from: string; to: string } | null = null;
  expectFocus(from: string | null, to = '') {
    this.#expect = from === null ? null : { from, to };
  }
  onListFocusOut = (ev: FocusEvent) => {
    const to = ev.relatedTarget as Node | null;
    if (to) {
      if (!(ev.currentTarget as HTMLElement).contains(to)) this.listFocused = false;
      return;
    }
    // Focus to nowhere: a click on the page (the element is still there), or
    // the element went with a refresh (then focus comes back to the list).
    const from = ev.target as Node;
    setTimeout(() => {
      if (from.isConnected) this.listFocused = false;
    });
  };
  #hadRow = false;
  /** Note, before the list changes on screen, whether a row has focus: only
   *  then is focus put back (a row scrolled out of view loses focus too, and
   *  a refresh then mustn't scroll back to it). Run in a pre-effect on
   *  `sorted` and `cols`. */
  noteFocus() {
    const a = document.activeElement as HTMLElement | null;
    this.#hadRow = !!a?.closest?.('[data-entry]');
  }
  /** Keep keyboard focus on an item as the list changes under it. Run in an
   *  effect: it follows `sorted` and `focus`. */
  keepFocus() {
    // (The grid's columns change: cards move to other rows, as new elements.
    // A new listing can move the focused row's element at the same index.)
    void this.cols;
    void this.sorted;
    const i = this.focusIndex;
    if (i >= 0) this.#lastIndex = i;
    // The focused item went: focus it under its new name, or the one now in
    // its place.
    else if (this.focus !== null) {
      const x = this.#expect;
      this.#expect = null;
      this.focus = x && x.from === this.focus && this.byName.has(x.to) ? x.to : (this.sorted[Math.min(this.#lastIndex, this.sorted.length - 1)]?.name ?? null);
      this.#run = null;
    }
    const name = this.focus;
    if (name === null || !this.listFocused || !this.#hadRow) return;
    void tick().then(() => {
      const a = document.activeElement;
      if (this.focus !== name || (a !== null && a !== document.body)) return;
      // (Moved out of the rendered rows: scroll to it first.)
      const el = entryEl(name);
      if (el) el.focus({ preventScroll: true });
      else if (this.focusIndex >= 0) this.focusAt(this.focusIndex);
    });
  }

  /** Open the menu for `e` (null: for the folder), at a pointer's position
   *  or, from the keyboard, beside the focused item. A right-click on an
   *  item that is part of a selection acts on the selection, unless `only`
   *  (an item's own ⋯ button is always for that item). */
  openMenuAt(e: Entry | null, at: { x: number; y: number } | null, only = false) {
    let point = at;
    if (!point) {
      const r = (e && entryEl(e.name))?.getBoundingClientRect();
      point = r ? { x: r.left + Math.min(r.width / 2, 48), y: r.top + Math.min(r.height, 40) } : { x: window.innerWidth / 2, y: window.innerHeight / 3 };
    }
    if (e) this.focus = e.name;
    if (e && !only && this.selection.size > 1 && this.selection.has(e.name)) this.menu = { kind: 'selection', ...point };
    else if (e) this.menu = { kind: 'entry', e, ...point };
    else this.menu = { kind: 'empty', ...point };
  }

  /** When the Menu key or Shift+F10 last opened or closed the menu: the
   *  browser's own contextmenu event can follow it (on key up, on Windows),
   *  and must not open the menu again. */
  menuKeyAt = -Infinity;
  /** A right-click or the browser's own menu event on `e` (null: the folder). */
  onContextMenu(e: Entry | null, ev: MouseEvent) {
    ev.preventDefault();
    ev.stopPropagation();
    if (performance.now() - this.menuKeyAt < 700) return;
    this.openMenuAt(e, { x: ev.clientX, y: ev.clientY });
  }

  /** Close the menu and give focus back to the item it was for. */
  closeMenu() {
    this.menu = null;
    this.returnFocus();
  }
  /** Focus back on the focused item, if it is rendered. */
  returnFocus() {
    if (this.focus !== null) entryEl(this.focus)?.focus({ preventScroll: true });
  }

  open(e: Entry) {
    const dir = this.listedPath;
    // (Keyboard focus stays in the list rather than going back to the page.)
    if (e.is_dir) return void goto(`/?p=${encodeURIComponent(join(dir, e.name))}`, { keepFocus: this.listFocused });
    // A snapshot: a refresh (an upload landing, another device) must not
    // shift which file the open viewer shows.
    const viewable = this.sorted.filter((v) => !v.is_dir);
    this.viewerItems = viewable.map((v) => {
      const p = join(dir, v.name);
      return {
        name: v.name, size: v.size, mtime: v.mtime, path: p, etag: v.etag,
        src: previewUrl(p), download: contentUrl(p, true),
        // The list's own thumbnail URL: already in the cache, so it shows at once.
        thumb: isImage(v.name) ? thumbUrl(p, v.etag) : undefined,
        // The large preview: what the viewer shows for big photos and RAW files.
        poster: isImage(v.name) ? thumbUrl(p, v.etag, 'm') : undefined
      };
    });
    this.viewerIndex = viewable.indexOf(e);
  }

  showDetails(e: Entry) {
    this.menu = null;
    this.details = e.name;
  }
  edit(e: Entry) {
    this.editing = join(this.listedPath, e.name);
    this.menu = null;
  }

  async act(fn: () => Promise<unknown>) {
    try {
      await fn();
    } catch (e) {
      toastError(e);
    }
    this.menu = null;
    await this.refresh();
  }

  // Entry actions (their code loads on first use).
  newFolder = async () => (await Actions())?.newFolder(this);
  rename = async (e: Entry) => (await Actions())?.rename(this, e);
  moveTo = async (e: Entry, copy = false) => (await Actions())?.moveTo(this, e, copy);
  duplicate = async (e: Entry) => (await Actions())?.duplicate(this, e);
  share = async (e: Entry) => (await Actions())?.share(this, e);
  togglePin = async (e: Entry) => (await Actions())?.togglePin(this, e);
  remove(e: Entry, permanent = false) {
    this.menu = null;
    void this.removeItems([e], false, permanent);
  }

  // A pin whose newest version couldn't be stored has no copy to open
  // offline: it shows as not kept, and ticking it again tries once more.
  async loadPins() {
    if (!session.user) return;
    try {
      this.pinned = new Set((await (await Recent()).list(session.user.id)).filter((r) => r.pinned && !r.stale).map((r) => r.path));
    } catch {}
  }
  // Uploads go through the offline queue (they survive going offline, a
  // reload or a closed tab); a finished one refreshes its folder.
  enqueue(files: Iterable<File>, base = this.path) {
    if (!session.user) return;
    const items = [...files].map((f) => ({ file: f, path: join(base, (f as File & { webkitRelativePath?: string }).webkitRelativePath || f.name) }));
    queueFiles(session.user.id, items).catch((e) => toastError(e));
  }
  onDrop = (e: DragEvent) => {
    e.preventDefault();
    this.dragging = false;
    if (e.dataTransfer?.files.length) this.enqueue(e.dataTransfer.files);
  };

  waitForBusy = () => toast('Wait for the current action to finish.', 'info');

  // Bulk actions (their code loads on first use).
  /** The names that failed; null when nothing was tried (busy, cancelled).
   *  `permanent` skips the trash (Shift+Delete, "Delete permanently"). */
  removeItems = async (all: Entry[], fromSelection = true, permanent = false) => (await Bulk())?.removeItems(this, all, fromSelection, permanent) ?? null;
  transferPicked = async (copy: boolean) => (await Bulk())?.transferPicked(this, copy);

  /** Delete from the viewer: on to the next file, or closed after the last. */
  viewerDelete = async (i: number) => {
    const it = this.viewerItems[i];
    const e = this.byName.get(it.name);
    if (!e) return void toast(`“${it.name}” is no longer in this folder.`, 'info');
    const failed = await this.removeItems([e], false);
    if (!failed || failed.length) return; // cancelled, busy or failed
    // (By path: the viewer may have been closed, or reopened on a newer
    // snapshot, while the dialog and the delete ran.)
    const at = this.viewerItems.findIndex((x) => x.path === it.path);
    if (at < 0) return;
    const open = this.viewerIndex >= 0;
    const current = this.viewerItems[this.viewerIndex]?.path;
    this.viewerItems = this.viewerItems.filter((x) => x.path !== it.path);
    if (!open) return;
    const still = this.viewerItems.findIndex((x) => x.path === current);
    this.viewerIndex = !this.viewerItems.length ? -1 : still >= 0 ? still : Math.min(at, this.viewerItems.length - 1);
  };
}
