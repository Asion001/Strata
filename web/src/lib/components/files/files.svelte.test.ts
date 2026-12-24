// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync } from 'svelte';

type Call = { method: string; url: string; body?: { paths?: string[]; permanent?: boolean; keep_going?: boolean } };
const calls: Call[] = [];
let handler: (c: Call) => unknown;
vi.mock('$lib/api', () => {
  class ApiError extends Error {
    constructor(
      public status: number,
      message: string
    ) {
      super(message);
    }
  }
  return {
    ApiError,
    api: vi.fn(async (method: string, url: string, body?: Call['body']) => {
      const c = { method, url, body };
      calls.push(c);
      return handler(c);
    }),
    contentUrl: (p: string) => `/c/${p}`,
    previewUrl: (p: string) => `/p/${p}`,
    thumbUrl: (p: string) => `/t/${p}`
  };
});
vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$lib/mounts.svelte', () => ({ reloadMounts: vi.fn() }));
vi.mock('$lib/offline/app.svelte', () => ({ enqueue: vi.fn(async () => {}), userRecorded: async () => {} }));
vi.mock('$lib/offline/recent', () => ({ list: async () => [] }));
vi.mock('$lib/dialogs.svelte', () => ({ confirmDialog: vi.fn(async () => true), promptDialog: vi.fn(), alertDialog: vi.fn(), formDialog: vi.fn() }));
vi.mock('$lib/components/ui/Toaster.svelte', () => ({ default: () => {} }));
// (No server for the live-update socket.)
vi.stubGlobal(
  'WebSocket',
  class {
    close() {}
  }
);

const { harness } = await import('./harness.svelte');
const { BATCH } = await import('./bulk');
const { toasts } = await import('$lib/toast.svelte');
const { ApiError } = await import('$lib/api');

const file = (name: string) => ({ name, is_dir: false, size: 1, mtime: '2026-11-20T10:00:00Z', etag: 'e' });
let listing: Record<string, ReturnType<typeof file>[]>;
const lists = () => calls.filter((c) => c.url.startsWith('/api/files/list'));
const deletes = () => calls.filter((c) => c.url === '/api/files/delete');

const setup = (start = '/?p=A') => harness(start);

beforeEach(() => {
  calls.length = 0;
  toasts.list.splice(0);
  listing = { A: [file('a'), file('b'), file('c')], B: [file('x')] };
  handler = (c) => {
    if (c.url.startsWith('/api/files/list')) {
      const p = decodeURIComponent(c.url.split('path=')[1]);
      return { entries: listing[p] ?? [], mount: { id: 1, mode: 'hashed', connection_name: 'c', path: '', trash: true } };
    }
    if (c.url === '/api/files/delete') {
      const paths = c.body!.paths!;
      return { deleted: paths.length, trashed: paths.length, trash_ids: [], results: paths.map((p, i) => ({ path: p, trashed: true, trash_id: i + 1, error: null, status: null })) };
    }
    throw new Error(`unexpected ${c.url}`);
  };
});

describe('files controller', () => {
  it('tells a missing folder apart from a failed load, and a retry clears both', async () => {
    const base = handler;
    handler = (call) => {
      if (call.url.includes('path=Gone')) throw new ApiError(404, 'not found');
      if (call.url.includes('path=Down')) throw new ApiError(502, 'bad gateway');
      return base(call);
    };
    const { c, stop } = setup('/?p=Gone');
    await vi.waitFor(() => expect(c.error).toBe('not found'));
    expect(c.missing).toBe(true);
    await c.load('Down');
    expect([c.error, c.missing]).toEqual(['bad gateway', false]);
    await c.load('A');
    expect([c.error, c.missing]).toEqual(['', false]);
    stop();
  });

  it('keyboard focus that lands in a folder follows its restored scroll, once', async () => {
    const { c, stop } = setup();
    await vi.waitFor(() => expect(c.listedPath).toBe('A'));
    c.listFocused = true;
    c.focus = 'a';
    listing.B = [file('x'), file('y'), file('z')];
    await c.load('B');
    expect(c.focus).toBe('x');
    c.scrolledTo(2);
    expect(c.focus).toBe('z');
    c.focus = 'x';
    c.scrolledTo(1);
    expect(c.focus).toBe('x');
    stop();
  });

  it('keeps each folder\'s scroll by view and path', async () => {
    const { c, stop } = setup();
    await vi.waitFor(() => expect(c.listedPath).toBe('A'));
    expect(c.scrollKey).toBe(`${c.view}:A`);
    await c.load('B');
    expect(c.scrollKey).toBe(`${c.view}:B`);
    stop();
  });

  it('never lets a stale listing replace a newer one', async () => {
    const { c, stop } = setup();
    await vi.waitFor(() => expect(c.listedPath).toBe('A'));
    let release!: () => void;
    const slow = new Promise<void>((r) => (release = r));
    const base = handler;
    handler = (call) => (call.url.includes('path=A') ? slow.then(() => base(call)) : base(call));
    const first = c.load('A');
    await c.load('B');
    expect(c.listedPath).toBe('B');
    release();
    await first;
    expect(c.listedPath).toBe('B');
    expect(c.entries.map((e) => e.name)).toEqual(['x']);
    stop();
  });

  it('fetches the placeholders of a folder with images, once, and keeps them per folder', async () => {
    listing.P = [file('p.jpg'), file('notes.txt')];
    const base = handler;
    handler = (call) => (call.url.startsWith('/api/files/placeholders') ? { hashes: { 'p.jpg': 'YJqGPQw7sFlslqhFafSE+Q6oJ1h2iHB2Rw' } } : base(call));
    const { c, stop } = setup('/?p=P');
    await vi.waitFor(() => expect(c.placeholders.get('p.jpg')).toMatch(/^data:image\/png/));
    expect(calls.filter((x) => x.url.startsWith('/api/files/placeholders')).map((x) => x.url)).toEqual(['/api/files/placeholders?path=P']);
    // A folder without images asks for none, and drops the last folder's.
    await c.load('A');
    expect(c.placeholders.size).toBe(0);
    expect(calls.filter((x) => x.url.startsWith('/api/files/placeholders'))).toHaveLength(1);
    stop();
  });

  it('clears the selection when the folder changes', async () => {
    const { c, go, stop } = setup();
    await vi.waitFor(() => expect(c.listedPath).toBe('A'));
    c.selection.toggle('a');
    flushSync();
    expect(c.selection.size).toBe(1);
    go('/?p=B');
    flushSync();
    expect(c.selection.size).toBe(0);
    await vi.waitFor(() => expect(c.listedPath).toBe('B'));
    expect(lists().map((l) => l.url)).toContain('/api/files/list?path=B');
    stop();
  });

  it('keeps what failed selected after a bulk delete, and offers Undo for the rest', async () => {
    const { c, stop } = setup();
    await vi.waitFor(() => expect(c.listedPath).toBe('A'));
    handler = ((base) => (call: Call) => {
      if (call.url !== '/api/files/delete') return base(call);
      return {
        results: call.body!.paths!.map((p, i) => (p === 'A/b' ? { path: p, trashed: false, trash_id: null, error: 'busy', status: 409 } : { path: p, trashed: true, trash_id: i + 1, error: null, status: null }))
      };
    })(handler);
    for (const n of ['a', 'b', 'c']) c.selection.toggle(n);
    flushSync();
    const failed = await c.removeItems(c.picked);
    expect(failed).toEqual(['b']);
    expect(deletes()).toHaveLength(1);
    expect(deletes()[0].body).toMatchObject({ paths: ['A/a', 'A/b', 'A/c'], keep_going: true, permanent: false });
    flushSync();
    expect([...c.selection.names]).toEqual(['b']);
    expect(toasts.list.at(-1)!.text).toBe('Couldn’t delete “b”: busy'.replace('’', "'"));
    expect(toasts.list.at(-1)!.action?.label).toBe('Undo');
    stop();
  });

  it('deletes in batches, and never sends a batch that got no answer again', async () => {
    listing.A = Array.from({ length: BATCH + 2 }, (_, i) => file(`f${i}`));
    const { c, stop } = setup();
    await vi.waitFor(() => expect(c.entries).toHaveLength(BATCH + 2));
    let batches = 0;
    handler = ((base) => (call: Call) => {
      if (call.url === '/api/files/delete' && batches++ === 0) throw new ApiError(504, 'gateway timeout');
      return base(call);
    })(handler);
    const failed = await c.removeItems(c.entries);
    expect(deletes().map((d) => d.body!.paths!.length)).toEqual([BATCH, 2]);
    expect(failed).toHaveLength(BATCH);
    expect(toasts.list.at(-1)!.text).toContain('Some may have been deleted anyway');
    stop();
  });

  it('tries no path again when a batch is refused as a whole', async () => {
    const { c, stop } = setup();
    await vi.waitFor(() => expect(c.listedPath).toBe('A'));
    handler = ((base) => (call: Call) => {
      if (call.url === '/api/files/delete') throw new ApiError(403, 'forbidden');
      return base(call);
    })(handler);
    expect(await c.removeItems(c.entries)).toEqual(['a', 'b', 'c']);
    expect(deletes()).toHaveLength(1);
    stop();
  });

  it('says how many went to the trash when some were deleted for good', async () => {
    const { c, stop } = setup();
    await vi.waitFor(() => expect(c.listedPath).toBe('A'));
    handler = ((base) => (call: Call) => {
      if (call.url !== '/api/files/delete') return base(call);
      // (b is in the trash, but its move is still being completed: no id.)
      return { results: call.body!.paths!.map((p) => ({ path: p, trashed: p !== 'A/c', trash_id: p === 'A/a' ? 1 : null, error: null, status: null })) };
    })(handler);
    await c.removeItems(c.entries, false);
    expect(toasts.list.at(-1)!.text).toBe('3 items deleted: 2 moved to Deleted files, 1 permanently.');
    stop();
  });
});

describe('keyboard', () => {
  const key = (k: string, m: Partial<KeyboardEventInit> = {}) => new KeyboardEvent('keydown', { key: k, cancelable: true, ...m });
  const ready = async () => {
    const h = setup();
    await vi.waitFor(() => expect(h.c.listedPath).toBe('A'));
    flushSync();
    return h;
  };

  it('moves focus, extends the selection with Shift and selects with Space', async () => {
    const { c, stop } = await ready();
    c.onListKeys(key('ArrowDown'));
    expect(c.focus).toBe('a');
    c.onListKeys(key('ArrowDown'));
    expect(c.focus).toBe('b');
    c.onListKeys(key(' '));
    expect([...c.selection.names]).toEqual(['b']);
    c.onListKeys(key('ArrowDown', { shiftKey: true }));
    expect([...c.selection.names].sort()).toEqual(['b', 'c']);
    c.onListKeys(key('Home'));
    expect(c.focus).toBe('a');
    c.onListKeys(key(' ', { shiftKey: true }));
    expect([...c.selection.names].sort()).toEqual(['a', 'b', 'c']);
    // (A fresh Shift range starts where focus is.)
    c.selection.clear();
    c.onListKeys(key('ArrowDown', { shiftKey: true }));
    expect([...c.selection.names].sort()).toEqual(['a', 'b']);
    // (PageDown moves by the rows in view.)
    c.pageRows = 1;
    c.onListKeys(key('PageDown'));
    expect(c.focus).toBe('c');
    c.onListKeys(key('PageUp'));
    expect(c.focus).toBe('b');
    c.pageRows = 10;
    // (Modifiers other than Shift don't move.)
    c.onListKeys(key('ArrowDown', { ctrlKey: true }));
    expect(c.focus).toBe('b');
    // (After Ctrl+A, with no anchor, Shift adds and never unselects.)
    c.selection.toggleAll(c.order);
    c.selection.anchor = null;
    c.onListKeys(key('ArrowUp', { shiftKey: true }));
    expect([...c.selection.names].sort()).toEqual(['a', 'b', 'c']);
    // (A run starts where focus is, not at an old anchor left by a plain move.)
    c.selection.clear();
    c.focusAt(0);
    c.onListKeys(key(' '));
    c.onListKeys(key('End'));
    c.onListKeys(key('ArrowUp', { shiftKey: true }));
    expect([...c.selection.names].sort()).toEqual(['a', 'b', 'c']);
    c.selection.clear();
    c.onListKeys(key('End'));
    c.onListKeys(key(' '));
    c.onListKeys(key('ArrowUp', { shiftKey: true }));
    c.onListKeys(key('ArrowUp', { shiftKey: true }));
    expect([...c.selection.names].sort()).toEqual(['a', 'b', 'c']);
    // (Backing off in a run unselects what it had added, not what was there.)
    c.selection.clear();
    c.onListKeys(key('End'));
    c.onListKeys(key(' '));
    c.onListKeys(key('Home'));
    c.onListKeys(key('ArrowDown', { shiftKey: true }));
    c.onListKeys(key('ArrowDown', { shiftKey: true }));
    expect([...c.selection.names].sort()).toEqual(['a', 'b', 'c']);
    c.onListKeys(key('ArrowUp', { shiftKey: true }));
    expect([...c.selection.names].sort()).toEqual(['a', 'b', 'c']);
    c.onListKeys(key('Shift', { shiftKey: true }));
    c.onListKeys(key('ArrowUp', { shiftKey: true }));
    expect([...c.selection.names].sort()).toEqual(['a', 'c']);
    c.selection.clear();
    c.onListKeys(key(' '));
    c.onListKeys(key('ArrowDown', { shiftKey: true }));
    c.onListKeys(key('ArrowDown', { shiftKey: true }));
    c.onListKeys(key('ArrowUp', { shiftKey: true }));
    expect([...c.selection.names].sort()).toEqual(['a', 'b']);
    c.onListKeys(key('Home'));
    // (Space twice leaves the item unselected; Shift then still selects.)
    c.selection.clear();
    c.onListKeys(key(' '));
    c.onListKeys(key(' '));
    c.onListKeys(key('ArrowDown', { shiftKey: true }));
    expect([...c.selection.names].sort()).toEqual(['a', 'b']);
    stop();
  });

  it('opens, renames, toggles details and jumps by letter', async () => {
    const { c, stop } = await ready();
    // (Nothing focused: only a letter does something.)
    c.onListKeys(key('Enter'));
    expect(c.viewerIndex).toBe(-1);
    c.onListKeys(key('c'));
    expect(c.focus).toBe('c');
    c.onListKeys(key('Enter', { altKey: true }));
    expect(c.details).toBe('c');
    c.onListKeys(key('I', { ctrlKey: true }));
    expect(c.details).toBeNull();
    // (A bare i is a letter: it jumps.)
    c.onListKeys(key('i'));
    expect(c.details).toBeNull();
    c.onListKeys(key('Enter'));
    expect(c.viewerIndex).toBe(2);
    c.viewerIndex = -1;
    const rename = vi.spyOn(c, 'rename').mockResolvedValue(undefined);
    c.onListKeys(key('F2'));
    expect(rename).toHaveBeenCalled();
    c.onListKeys(key('z'));
    expect(c.focus).toBe('c');
    // (Not in a text field.)
    const input = document.createElement('input');
    document.body.append(input);
    input.addEventListener('keydown', (e) => c.onListKeys(e));
    input.dispatchEvent(key('a', { bubbles: true }));
    expect(c.focus).toBe('c');
    input.remove();
    // (A row's own checkbox, focused by a click, still moves on arrows.)
    const row = document.createElement('div');
    row.dataset.entry = 'x';
    const box = document.createElement('input');
    box.tabIndex = -1;
    row.append(box);
    document.body.append(row);
    box.addEventListener('keydown', (e) => c.onListKeys(e));
    box.dispatchEvent(key('Home', { bubbles: true }));
    expect(c.focus).toBe('a');
    box.dispatchEvent(key('End', { bubbles: true }));
    expect(c.focus).toBe('c');
    row.remove();
    // (Nor from a button that has focus: Enter is the button's.)
    const button = document.createElement('button');
    document.body.append(button);
    button.addEventListener('keydown', (e) => c.onListKeys(e));
    button.dispatchEvent(key('Enter', { bubbles: true }));
    expect(c.viewerIndex).toBe(-1);
    button.remove();
    // (A press something else took is left alone.)
    const taken = key('a');
    taken.preventDefault();
    c.onListKeys(taken);
    expect(c.focus).toBe('c');
    stop();
  });

  it('opens the menu from the keyboard, for the selection when the item is in it', async () => {
    const { c, stop } = await ready();
    c.onListKeys(key('ContextMenu'));
    expect(c.menu).toMatchObject({ kind: 'empty' });
    c.menu = null;
    c.onListKeys(key('ArrowDown'));
    c.onListKeys(key('F10', { shiftKey: true }));
    expect(c.menu).toMatchObject({ kind: 'entry', e: { name: 'a' } });
    // (Keys wait while it is open.)
    c.onListKeys(key('ArrowDown'));
    expect(c.focus).toBe('a');
    c.closeMenu();
    c.selection.toggle('a');
    c.selection.toggle('b');
    c.openMenuAt(c.byName.get('a')!, { x: 5, y: 6 });
    expect(c.menu).toEqual({ kind: 'selection', x: 5, y: 6 });
    // (An item's own ⋯ button is for that item.)
    c.openMenuAt(c.byName.get('a')!, { x: 5, y: 6 }, true);
    expect(c.menu).toMatchObject({ kind: 'entry', e: { name: 'a' } });
    c.openMenuAt(c.byName.get('c')!, { x: 5, y: 6 });
    expect(c.menu).toMatchObject({ kind: 'entry', e: { name: 'c' } });
    c.closeMenu();
    expect(c.menu).toBeNull();
    stop();
  });

  it('page keys: up a folder, shortcuts, and arrows from nowhere', async () => {
    const { goto } = await import('$app/navigation');
    const { shortcuts } = await import('$lib/shortcuts.svelte');
    const { c, stop } = await ready();
    // (Backspace from a row; from the page itself after a click elsewhere,
    // only Alt+Up.)
    const row = document.createElement('div');
    row.dataset.entry = 'a';
    document.body.append(row);
    row.addEventListener('keydown', c.onKeys);
    row.dispatchEvent(key('Backspace', { bubbles: true }));
    row.remove();
    expect(goto).toHaveBeenCalledWith('/?p=', { keepFocus: true });
    const elsewhere = document.createElement('p');
    document.body.append(elsewhere);
    document.addEventListener('pointerdown', c.onPointerDown);
    elsewhere.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
    document.removeEventListener('pointerdown', c.onPointerDown);
    elsewhere.remove();
    expect(c.listFocused).toBe(false);
    document.body.addEventListener('keydown', c.onKeys);
    document.body.dispatchEvent(key('Backspace', { bubbles: true }));
    expect(goto).toHaveBeenCalledTimes(1);
    document.body.dispatchEvent(key('ArrowUp', { bubbles: true, altKey: true }));
    expect(goto).toHaveBeenCalledTimes(2);
    // (The list had focus, and its row went with the folder: Backspace too.)
    c.listFocused = true;
    document.body.dispatchEvent(key('Backspace', { bubbles: true }));
    c.listFocused = false;
    document.body.removeEventListener('keydown', c.onKeys);
    expect(goto).toHaveBeenCalledTimes(3);
    // (Nor while a dialog is up.)
    const dlg = document.createElement('dialog');
    dlg.setAttribute('open', '');
    document.body.append(dlg);
    c.onKeys(key('Backspace'));
    c.onKeys(key('ArrowUp', { altKey: true }));
    c.onListKeys(key('ArrowDown'));
    expect(goto).toHaveBeenCalledTimes(3);
    dlg.remove();
    // (Not from a button elsewhere on the page, like the details panel's.)
    const button = document.createElement('button');
    document.body.append(button);
    button.addEventListener('keydown', c.onKeys);
    button.dispatchEvent(key('Backspace', { bubbles: true }));
    expect(goto).toHaveBeenCalledTimes(3);
    button.remove();
    // (Escape closes a menu that hasn't shown yet.)
    c.openMenuAt(null, { x: 1, y: 1 });
    c.onKeys(key('Escape'));
    expect(c.menu).toBeNull();
    c.onKeys(key('?'));
    expect(shortcuts.open).toBe(true);
    shortcuts.open = false;
    // (From the page itself, Enter doesn't act on an item that shows no focus.)
    c.focus = 'a';
    window.addEventListener('keydown', c.onKeys);
    document.body.dispatchEvent(key('Enter', { bubbles: true }));
    window.removeEventListener('keydown', c.onKeys);
    expect(c.viewerIndex).toBe(-1);
    c.focus = null;
    // (After a click elsewhere, arrows from the page aren't the list's.)
    window.addEventListener('keydown', c.onKeys);
    document.body.dispatchEvent(key('ArrowDown', { bubbles: true }));
    window.removeEventListener('keydown', c.onKeys);
    expect(c.focus).toBeNull();
    c.listFocused = true;
    // (Focus on the page itself: arrows start in the list.)
    document.body.dispatchEvent(key('ArrowDown', { bubbles: true }));
    window.addEventListener('keydown', c.onKeys);
    document.body.dispatchEvent(key('ArrowDown', { bubbles: true }));
    window.removeEventListener('keydown', c.onKeys);
    expect(c.focus).toBe('a');
    expect(c.isTabStop('a', ['a', 'b'])).toBe(true);
    expect(c.isTabStop('b', ['b', 'c'])).toBe(true);
    expect(c.isTabStop('c', ['b', 'c'], 'c')).toBe(true);
    stop();
  });

  it('keeps keyboard focus on an item as the list changes under it', async () => {
    const { c, stop } = await ready();
    const row = document.createElement('div');
    row.dataset.entry = 'c';
    row.tabIndex = -1;
    document.body.append(row);
    c.focus = 'b';
    c.keepFocus();
    // (b goes: focus moves to what is now in its place, and onto it on screen.)
    c.listFocused = true;
    const rowB = document.createElement('div');
    rowB.dataset.entry = 'b';
    rowB.tabIndex = -1;
    document.body.append(rowB);
    rowB.focus();
    c.noteFocus();
    rowB.remove();
    c.entries = c.entries.filter((e) => e.name !== 'b');
    c.keepFocus();
    expect(c.focus).toBe('c');
    await vi.waitFor(() => expect(document.activeElement).toBe(row));
    // (A rename: focus goes with it to its new name.)
    c.expectFocus('c', 'c2');
    c.entries = c.entries.map((e) => (e.name === 'c' ? { ...e, name: 'c2' } : e));
    c.keepFocus();
    expect(c.focus).toBe('c2');
    c.entries = c.entries.map((e) => (e.name === 'c2' ? { ...e, name: 'c' } : e));
    c.focus = 'c';
    c.keepFocus();
    // (The last one goes: the one before it.)
    c.entries = c.entries.filter((e) => e.name !== 'c');
    c.keepFocus();
    expect(c.focus).toBe('a');
    // (Focus that left the list stays where it went.)
    const out = document.createElement('button');
    document.body.append(out);
    const list = document.createElement('div');
    document.body.append(list);
    list.addEventListener('focusout', c.onListFocusOut);
    // (Its element went: still in the list.)
    const gone = document.createElement('div');
    list.append(gone);
    gone.dispatchEvent(new FocusEvent('focusout', { relatedTarget: null, bubbles: true }));
    gone.remove();
    await new Promise((r) => setTimeout(r));
    expect(c.listFocused).toBe(true);
    // (A click on the page: out.)
    list.dispatchEvent(new FocusEvent('focusout', { relatedTarget: null }));
    await new Promise((r) => setTimeout(r));
    expect(c.listFocused).toBe(false);
    c.listFocused = true;
    list.dispatchEvent(new FocusEvent('focusout', { relatedTarget: out }));
    expect(c.listFocused).toBe(false);
    list.remove();
    row.remove();
    out.remove();
    stop();
  });

  it("from the grid's blank space keys move but don't act on an item", async () => {
    const { c, stop } = await ready();
    const grid = document.createElement('div');
    document.body.append(grid);
    grid.addEventListener('keydown', c.onListKeys);
    c.focus = 'b';
    grid.dispatchEvent(key('Enter', { bubbles: true }));
    grid.dispatchEvent(key('F2', { bubbles: true }));
    expect(c.viewerIndex).toBe(-1);
    grid.dispatchEvent(key('F10', { bubbles: true, shiftKey: true }));
    expect(c.menu).toMatchObject({ kind: 'empty' });
    c.menu = null;
    grid.dispatchEvent(key('ArrowDown', { bubbles: true }));
    expect(c.focus).toBe('c');
    grid.remove();
    stop();
  });

  it('puts focus back on its card when the grid changes columns', async () => {
    const { c, stop } = await ready();
    const card = document.createElement('div');
    card.dataset.entry = 'b';
    card.tabIndex = -1;
    document.body.append(card);
    c.focus = 'b';
    c.listFocused = true;
    const off = $effect.root(() => {
      $effect(() => c.keepFocus());
    });
    card.focus();
    c.noteFocus();
    card.blur();
    c.cols = 4;
    await vi.waitFor(() => expect(document.activeElement).toBe(card));
    // (Scrolled out of view before the change: focus isn't pulled back.)
    card.blur();
    c.noteFocus();
    c.cols = 3;
    await new Promise((r) => setTimeout(r, 20));
    expect(document.activeElement).not.toBe(card);
    // (Moved out of the rendered rows: scrolled to, then focused.)
    const scrolled = vi.fn();
    c.scrollTo = scrolled;
    card.dataset.entry = 'x';
    const hidden = card;
    hidden.focus();
    c.noteFocus();
    hidden.blur();
    c.cols = 2;
    await vi.waitFor(() => expect(scrolled).toHaveBeenCalledWith(1));
    c.scrollTo = null;
    off();
    card.remove();
    stop();
  });

  it('Delete takes the selection, or with none the focused item', async () => {
    const { c, stop } = await ready();
    const row = document.createElement('div');
    row.dataset.entry = 'b';
    document.body.append(row);
    row.addEventListener('keydown', c.onKeys);
    // (Nothing focused: nothing.)
    row.dispatchEvent(key('Delete', { bubbles: true, cancelable: true }));
    expect(deletes()).toHaveLength(0);
    c.focus = 'b';
    // (Not from elsewhere on the page.)
    c.onKeys(key('Delete'));
    expect(deletes()).toHaveLength(0);
    row.dispatchEvent(key('Delete', { bubbles: true, cancelable: true }));
    await vi.waitFor(() => expect(deletes()[0]?.body?.paths).toEqual(['A/b']));
    row.remove();
    stop();
  });

  it('a right-click opens the menu, but not the event that follows the Menu key', async () => {
    const { c, stop } = await ready();
    const ev = new MouseEvent('contextmenu', { cancelable: true, clientX: 3, clientY: 4 });
    c.onContextMenu(c.byName.get('b')!, ev);
    expect(ev.defaultPrevented).toBe(true);
    expect(c.menu).toMatchObject({ kind: 'entry', e: { name: 'b' }, x: 3, y: 4 });
    c.closeMenu();
    c.onListKeys(key('ContextMenu'));
    expect(c.menu).toMatchObject({ kind: 'entry', e: { name: 'b' } });
    c.closeMenu();
    c.onContextMenu(c.byName.get('b')!, new MouseEvent('contextmenu', { cancelable: true }));
    expect(c.menu).toBeNull();
    // (Keys wait while the editor or the viewer is open over the list.)
    c.editing = 'b';
    c.onListKeys(key('ArrowDown'));
    expect(c.focus).toBe('b');
    c.editing = null;
    stop();
  });
});
