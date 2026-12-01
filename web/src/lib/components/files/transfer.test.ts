import { describe, expect, it, vi } from 'vitest';
import { ApiError } from '$lib/api';
import type { Choice, ConflictOpts } from '$lib/dialogs.svelte';
import { Batch, Stopped, Transfer, keptInside, partly, type Call } from './transfer';

type Node = { dir: true; kids: Map<string, Node> } | { dir: false; data: string };

/** A file tree behind the move, copy, list and delete calls, answering as
 *  the server does about taken names. */
class Tree {
  root: Node = { dir: true, kids: new Map() };
  calls: string[] = [];
  /** Requests that fail, by path. */
  broken = new Set<string>();
  /** Listings answered from the offline cache. */
  stale = new Set<string>();

  add(path: string, data?: string) {
    const parts = path.split('/');
    let n = this.root as Extract<Node, { dir: true }>;
    for (const [i, p] of parts.entries()) {
      const last = i === parts.length - 1;
      if (!n.kids.has(p)) n.kids.set(p, last && data !== undefined ? { dir: false, data } : { dir: true, kids: new Map() });
      n = n.kids.get(p) as Extract<Node, { dir: true }>;
    }
    return this;
  }
  get(path: string): Node | undefined {
    let n: Node | undefined = this.root;
    for (const p of path ? path.split('/') : []) n = n?.dir ? n.kids.get(p) : undefined;
    return n;
  }
  #parent(path: string) {
    const i = path.lastIndexOf('/');
    return [this.get(i < 0 ? '' : path.slice(0, i)) as Extract<Node, { dir: true }>, path.slice(i + 1)] as const;
  }
  dump(): Record<string, string> {
    const out: Record<string, string> = {};
    const walk = (n: Node, p: string) => {
      if (!n.dir) out[p] = n.data;
      else {
        if (p && !n.kids.size) out[p] = '<dir>';
        for (const [k, v] of n.kids) walk(v, p ? `${p}/${k}` : k);
      }
    };
    walk(this.root, '');
    return out;
  }

  call = vi.fn(async (method: string, url: string, body?: any, meta?: { offlineAt?: string | null }): Promise<any> => {
    this.calls.push(`${method} ${url}${body ? ' ' + JSON.stringify(body) : ''}`);
    if (url.startsWith('/api/files/list')) {
      const path = decodeURIComponent(url.split('path=')[1]);
      if (this.broken.has(`list:${path}`)) throw new ApiError(503, 'offline');
      if (meta && this.stale.has(path)) meta.offlineAt = '2026-01-01T00:00:00Z';
      const n = this.get(path);
      if (!n?.dir) throw new ApiError(404, 'not found');
      return { entries: [...n.kids].map(([name, k]) => ({ name, is_dir: k.dir, size: k.dir ? 0 : k.data.length, mtime: '2026-01-01T00:00:00Z', mount_id: name.startsWith('mnt') ? 1 : null })) };
    }
    if (url === '/api/files/delete') {
      if (this.broken.has(`delete:${body.paths[0]}`)) throw new ApiError(503, 'busy');
      const [dir, name] = this.#parent(body.paths[0]);
      const gone = dir.kids.get(name);
      if (body.if_empty && gone?.dir && gone.kids.size) throw new ApiError(409, "the folder isn't empty");
      dir.kids.delete(name);
      return { results: [] };
    }
    const copy = url === '/api/files/copy';
    const { from, to, on_conflict: mode } = body;
    if (this.broken.has(from)) throw new ApiError(500, `can't ${copy ? 'copy' : 'move'} ${from}`);
    const src = this.get(from)!;
    const [dir, first] = this.#parent(to);
    let name = first;
    const there = dir.kids.get(name);
    if (there) {
      if (mode === 'fail') {
        const d = { name, path: to, is_dir: there.dir, size: there.dir ? 0 : there.data.length, mtime: '2026-01-01T00:00:00Z' };
        throw new ApiError(409, 'exists', 'exists', d);
      }
      if (mode === 'rename') {
        let n = 2;
        while (dir.kids.has(`${name} (${n})`)) n++;
        name = `${name} (${n})`;
      } else if (there.dir !== src.dir) throw new ApiError(409, 'a file can’t replace a folder');
    }
    const clone = (n: Node): Node => (n.dir ? { dir: true, kids: new Map([...n.kids].map(([k, v]) => [k, clone(v)])) } : { ...n });
    dir.kids.set(name, copy ? clone(src) : src);
    if (!copy) {
      const [sd, sn] = this.#parent(from);
      sd.kids.delete(sn);
    }
    const at = to.slice(0, to.lastIndexOf('/') + 1) + name;
    return { path: at };
  });
}

/** Answers the dialogs in turn; records what each asked. */
function answers(...list: (Choice | null)[]) {
  const asked: ConflictOpts[] = [];
  const ask = vi.fn(async (o: ConflictOpts) => {
    asked.push(o);
    return list.length ? list.shift()! : null;
  });
  return { ask, asked };
}
const entry = (t: Tree, path: string) => {
  const n = t.get(path)!;
  return { name: path.slice(path.lastIndexOf('/') + 1), is_dir: n.dir, size: n.dir ? 0 : n.data.length, mtime: '2026-02-02T00:00:00Z' };
};
const run = (t: Tree, ask: ReturnType<typeof answers>['ask'], copy: boolean, from: string, to: string, names: string[]) =>
  new Transfer(t.call, new Batch(ask), copy).all(
    names.map((n) => entry(t, `${from}/${n}`)),
    from,
    to
  );

describe('move and copy with taken names', () => {
  it('a free name goes without asking', async () => {
    const t = new Tree().add('a/x.txt', 'x').add('b');
    const { ask } = answers();
    const r = await run(t, ask, false, 'a', 'b', ['x.txt']);
    expect(r).toMatchObject({ done: ['x.txt'], skipped: [], failed: [] });
    expect(t.dump()).toEqual({ a: '<dir>', 'b/x.txt': 'x' });
    expect(ask).not.toHaveBeenCalled();
  });

  it('asks with both sides, and replaces, keeps both or skips', async () => {
    const t = new Tree().add('a/1', 'new1').add('a/2', 'new2').add('a/3', 'new3').add('b/1', 'o').add('b/2', 'o').add('b/3', 'o');
    const { ask, asked } = answers({ action: 'replace', all: false }, { action: 'rename', all: false }, { action: 'skip', all: false });
    const r = await run(t, ask, false, 'a', 'b', ['1', '2', '3']);
    expect(r.done).toEqual(['1', '2']);
    expect(r.skipped).toEqual(['3']);
    expect([...r.renamed]).toEqual([['2', 'b/2 (2)']]);
    expect(t.dump()).toEqual({ 'a/3': 'new3', 'b/1': 'new1', 'b/2': 'o', 'b/2 (2)': 'new2', 'b/3': 'o' });
    expect(asked[0]).toMatchObject({ name: '1', existing: { is_dir: false, size: 1 }, incoming: { is_dir: false, size: 4 }, remaining: 2 });
    expect(asked[0].title).toBe('A file named “1” is already there');
    expect(asked.map((a) => a.remaining)).toEqual([2, 1, 0]);
  });

  it('"apply to all" answers the rest of the batch', async () => {
    const t = new Tree().add('a/1', 'n').add('a/2', 'n').add('a/3', 'n').add('b/1', 'o').add('b/3', 'o');
    const { ask } = answers({ action: 'rename', all: true });
    const r = await run(t, ask, true, 'a', 'b', ['1', '2', '3']);
    expect(ask).toHaveBeenCalledTimes(1);
    expect(r.done).toEqual(['1', '2', '3']);
    expect(Object.keys(t.dump()).filter((k) => k.startsWith('b/'))).toEqual(['b/1', 'b/3', 'b/1 (2)', 'b/2', 'b/3 (2)']);
  });

  it('cancelling stops the batch: the rest is left alone', async () => {
    const t = new Tree().add('a/1', 'n').add('a/2', 'n').add('b/1', 'o').add('b/2', 'o');
    const { ask } = answers(null);
    const r = await run(t, ask, false, 'a', 'b', ['1', '2']);
    expect(r).toMatchObject({ done: [], skipped: ['1', '2'] });
    expect(ask).toHaveBeenCalledTimes(1);
    expect(t.dump()).toEqual({ 'a/1': 'n', 'a/2': 'n', 'b/1': 'o', 'b/2': 'o' });
  });

  it('a failure is reported and the batch goes on', async () => {
    const t = new Tree().add('a/1', 'n').add('a/2', 'n').add('b');
    t.broken.add('a/1');
    const { ask } = answers();
    const r = await run(t, ask, false, 'a', 'b', ['1', '2']);
    expect(r.failed).toEqual([{ name: '1', error: "can't move a/1" }]);
    expect(r.done).toEqual(['2']);
  });

  it('a file and a folder never replace each other, even with "apply to all"', async () => {
    const t = new Tree().add('a/x', 'file').add('a/y', 'n').add('b/x/inner', 'keep').add('b/y', 'o');
    const { ask, asked } = answers({ action: 'replace', all: true }, { action: 'rename', all: false });
    const r = await run(t, ask, false, 'a', 'b', ['y', 'x']);
    // y: replaced (it applies to all); x: a file onto a folder asks again.
    expect(asked.map((a) => a.name)).toEqual(['y', 'x']);
    expect(asked[1].title).toBe('A folder named “x” is already there');
    expect(r.done).toEqual(['y', 'x']);
    expect(t.dump()).toMatchObject({ 'b/x/inner': 'keep', 'b/x (2)': 'file', 'b/y': 'n' });
  });
});

describe('merging a folder into one of its name', () => {
  const tree = () =>
    new Tree()
      .add('a/d/same', 'new')
      .add('a/d/only-new', 'n')
      .add('a/d/sub/deep', 'n2')
      .add('b/d/same', 'old')
      .add('b/d/only-old', 'o')
      .add('b/d/sub/deeper', 'o2');

  it('a move puts what is inside into it, asking per name, then removes the empty folder', async () => {
    const t = tree();
    const { ask, asked } = answers({ action: 'replace', all: false }, { action: 'replace', all: false }, { action: 'replace', all: false });
    const r = await run(t, ask, false, 'a', 'b', ['d']);
    expect(r.done).toEqual(['d']);
    expect(r.partial).toEqual([]);
    expect(asked.map((a) => [a.name, a.existing.is_dir])).toEqual([
      ['d', true],
      ['same', false],
      ['sub', true]
    ]);
    expect(t.dump()).toEqual({ a: '<dir>', 'b/d/same': 'new', 'b/d/only-old': 'o', 'b/d/sub/deeper': 'o2', 'b/d/sub/deep': 'n2', 'b/d/only-new': 'n' });
    expect(t.calls.filter((c) => c.includes('delete'))).toEqual(['POST /api/files/delete {"paths":["a/d/sub"],"if_empty":true}', 'POST /api/files/delete {"paths":["a/d"],"if_empty":true}']);
  });

  it('a copy leaves the source as it was', async () => {
    const t = tree();
    const { ask } = answers({ action: 'replace', all: true }, { action: 'replace', all: true }, { action: 'replace', all: true });
    await run(t, ask, true, 'a', 'b', ['d']);
    expect(t.dump()).toMatchObject({ 'a/d/same': 'new', 'a/d/sub/deep': 'n2', 'b/d/same': 'new', 'b/d/only-old': 'o', 'b/d/sub/deep': 'n2', 'b/d/sub/deeper': 'o2' });
    expect(t.calls.some((c) => c.includes('delete'))).toBe(false);
  });

  it('what is skipped stays where it was, with its folder; a mount inside too', async () => {
    const t = tree().add('a/d/mnt1/x', 'm');
    const { ask } = answers({ action: 'replace', all: false }, { action: 'skip', all: false }, { action: 'replace', all: false });
    const r = await run(t, ask, false, 'a', 'b', ['d']);
    expect(r.done).toEqual(['d']);
    expect(r.partial).toEqual(['d']);
    expect(t.dump()).toMatchObject({ 'a/d/same': 'new', 'a/d/mnt1/x': 'm', 'b/d/same': 'old', 'b/d/only-new': 'n' });
    expect(t.get('a/d/sub')).toBeUndefined();
  });

  it('skipped deeper down, the folders above it stay too, and it says so', async () => {
    const t = tree().add('b/d/sub/deep', 'old2');
    const replace = { action: 'replace', all: false } as const;
    const { ask } = answers(replace, replace, replace, { action: 'skip', all: false });
    const r = await run(t, ask, false, 'a', 'b', ['d']);
    expect(r.partial).toEqual(['d']);
    expect(t.dump()).toEqual({ 'a/d/sub/deep': 'n2', 'b/d/same': 'new', 'b/d/only-old': 'o', 'b/d/only-new': 'n', 'b/d/sub/deeper': 'o2', 'b/d/sub/deep': 'old2' });
  });

  it('one inside that fails stays, the rest goes on, and the merge says so', async () => {
    const t = tree();
    t.broken.add('a/d/only-new');
    const replace = { action: 'replace', all: false } as const;
    const x = new Transfer(t.call, new Batch(answers(replace, replace, replace).ask), false);
    const r = await x.all([entry(t, 'a/d')], 'a', 'b');
    expect(r).toMatchObject({ done: ['d'], partial: ['d'], failed: [] });
    expect(x.errors).toEqual(["a/d/only-new: can't move a/d/only-new"]);
    expect(t.dump()).toMatchObject({ 'a/d/only-new': 'n', 'b/d/same': 'new', 'b/d/sub/deep': 'n2' });
  });

  it('nothing inside went: it failed, or was skipped, as a whole', async () => {
    const small = () => new Tree().add('a/d/same', 'new').add('b/d/same', 'old');
    const replace = { action: 'replace', all: false } as const;
    let t = small();
    t.broken.add('a/d/same');
    let r = await run(t, answers(replace).ask, false, 'a', 'b', ['d']);
    expect(r.failed).toEqual([{ name: 'd', error: "a/d/same: can't move a/d/same" }]);
    t = small();
    r = await run(t, answers(replace, { action: 'skip', all: false }).ask, false, 'a', 'b', ['d']);
    expect(r).toMatchObject({ done: [], skipped: ['d'], partial: [] });
  });

  it('a folder inside where nothing went says its failure once, where it was', async () => {
    const t = tree().add('b/d/sub/deep', 'old2');
    t.broken.add('a/d/sub/deep');
    const replace = { action: 'replace', all: false } as const;
    const x = new Transfer(t.call, new Batch(answers(replace, replace, replace).ask), false);
    const r = await x.all([entry(t, 'a/d')], 'a', 'b');
    expect(r).toMatchObject({ done: ['d'], partial: ['d'] });
    expect(x.errors).toEqual(["a/d/sub/deep: can't move a/d/sub/deep"]);
  });

  it('cancelled deeper down after some of it went: merged in part, and the batch stops', async () => {
    const t = tree().add('a/e', 'e').add('b/e', 'old e');
    const replace = { action: 'replace', all: false } as const;
    const r = await run(t, answers(replace, replace, null).ask, false, 'a', 'b', ['d', 'e']);
    expect(r).toMatchObject({ done: ['d'], partial: ['d'], skipped: ['e'] });
    expect(t.dump()).toMatchObject({ 'a/d/sub/deep': 'n2', 'b/d/same': 'new', 'b/d/only-new': 'n', 'a/e': 'e', 'b/e': 'old e' });
  });

  it('a source folder that can\'t be removed after is left over, said so', async () => {
    const t = tree();
    t.broken.add('delete:a/d');
    const r = await run(t, answers({ action: 'replace', all: true }, { action: 'replace', all: true }, { action: 'replace', all: true }).ask, false, 'a', 'b', ['d']);
    expect(r).toMatchObject({ done: ['d'], partial: ['d'], failed: [] });
    expect(t.dump()).toMatchObject({ 'a/d': '<dir>', 'b/d/same': 'new' });
    // (Gone already: all of it went.)
    const u = tree();
    const call = (async (m: string, url: string, body?: unknown) => {
      if (url === '/api/files/delete') throw new ApiError(404, 'not found');
      return u.call(m, url, body);
    }) as Call;
    const r2 = await new Transfer(call, new Batch(answers({ action: 'replace', all: true }, { action: 'replace', all: true }, { action: 'replace', all: true }).ask), false).all([entry(u, 'a/d')], 'a', 'b');
    expect(r2).toMatchObject({ done: ['d'], partial: [] });
  });

  it('something put in the source meanwhile keeps it', async () => {
    const t = tree();
    const call = (async (m: string, url: string, body?: unknown) => {
      // (Just before it would go: the server finds it not empty.)
      if (url === '/api/files/delete') t.add('a/d/late', 'l');
      return t.call(m, url, body);
    }) as Call;
    const r = await new Transfer(call, new Batch(answers({ action: 'replace', all: true }, { action: 'replace', all: true }, { action: 'replace', all: true }).ask), false).all([entry(t, 'a/d')], 'a', 'b');
    // (Said so: not all of it moved.)
    expect(r).toMatchObject({ done: ['d'], partial: ['d'] });
    expect(t.dump()).toMatchObject({ 'a/d/late': 'l', 'b/d/same': 'new' });
  });

  it('"apply to all" out here never covers what is inside: that asks, with a count of its own', async () => {
    const t = tree().add('a/e/same', 'new e').add('b/e/same', 'old e');
    const all = { action: 'replace', all: true } as const;
    const { ask, asked } = answers(all, all, all, all);
    await run(t, ask, false, 'a', 'b', ['d', 'e']);
    // d (1 more out here), inside d: same (1 more: sub), and sub (a folder:
    // a Replace for files is no Merge), inside e: same.
    expect(asked.map((a) => [a.name, a.remaining])).toEqual([
      ['d', 1],
      ['same', 1],
      ['sub', 0],
      ['same', 0]
    ]);
    expect(t.dump()).toMatchObject({ 'b/d/same': 'new', 'b/e/same': 'new e' });
  });

  it('a Replace for all given on a file never merges a folder, nor the other way round', async () => {
    const t = new Tree().add('a/f', 'new').add('a/d/x', 'n').add('a/g', 'new g').add('b/f', 'old').add('b/d/y', 'o').add('b/g', 'old g');
    const { ask, asked } = answers({ action: 'replace', all: true }, { action: 'rename', all: false });
    const r = await run(t, ask, false, 'a', 'b', ['f', 'd', 'g']);
    expect(asked.map((a) => a.name)).toEqual(['f', 'd']);
    expect([...r.renamed]).toEqual([['d', 'b/d (2)']]);
    expect(t.dump()).toMatchObject({ 'b/f': 'new', 'b/g': 'new g', 'b/d/y': 'o' });
  });

  it('a rename never merges: no Merge offered, and none done', async () => {
    const t = new Tree().add('a/d/x', 'n').add('a/e/y', 'o');
    const { ask, asked } = answers({ action: 'replace', all: false });
    const x = new Transfer(t.call, new Batch(ask, undefined, true), false);
    expect(await x.one({ is_dir: true }, 'a/d', 'a/e')).toEqual({ path: 'a/e (2)', renamed: true });
    expect(asked[0].replace).toBe(false);
    expect(t.dump()).toMatchObject({ 'a/e/y': 'o', 'a/e (2)/x': 'n' });
  });

  it('a folder never merges into itself (a rename to inside it)', async () => {
    const t = new Tree().add('x/a.txt', 'a').add('x/sub/b.txt', 'b');
    const x = new Transfer(t.call, new Batch(answers({ action: 'replace', all: false }).ask), false);
    await expect(x.one({ is_dir: true }, 'x', 'x/sub')).rejects.toThrow('inside it');
    expect(t.dump()).toEqual({ 'x/a.txt': 'a', 'x/sub/b.txt': 'b' });
    // (Nor into the folder it is in.)
    const u = new Tree().add('a/a/a/x.txt', 'x');
    const y = new Transfer(u.call, new Batch(answers({ action: 'replace', all: false }).ask), false);
    await expect(y.one({ is_dir: true }, 'a/a', 'a')).rejects.toThrow('inside');
    expect(u.dump()).toEqual({ 'a/a/a/x.txt': 'x' });
  });

  it('the count goes down for one that failed before it was asked about', async () => {
    const t = new Tree().add('a/1', '1').add('a/2', '2').add('a/3', '3').add('b/1', 'o').add('b/2', 'o').add('b/3', 'o');
    t.broken.add('a/1');
    const { ask, asked } = answers({ action: 'skip', all: false }, { action: 'skip', all: false });
    await run(t, ask, false, 'a', 'b', ['1', '2', '3']);
    expect(asked.map((a) => a.remaining)).toEqual([1, 0]);
  });

  it('never goes by a listing cached for offline', async () => {
    const t = tree();
    t.stale.add('a/d');
    const r = await run(t, answers({ action: 'replace', all: false }).ask, false, 'a', 'b', ['d']);
    expect(r.failed).toEqual([{ name: 'd', error: 'The server can’t be reached; try again.' }]);
    expect(t.dump()).toMatchObject({ 'a/d/same': 'new', 'b/d/same': 'old' });
  });

  it('a name kept both inside a merge is said, with where it went', async () => {
    const t = tree();
    const x = new Transfer(t.call, new Batch(answers({ action: 'replace', all: false }, { action: 'rename', all: false }, { action: 'replace', all: false }).ask), false);
    await x.all([entry(t, 'a/d')], 'a', 'b');
    expect(x.keptInside).toEqual(['b/d/same (2)']);
  });

  it('keeping both folders needs no merge', async () => {
    const t = tree();
    const { ask } = answers({ action: 'rename', all: false });
    const r = await run(t, ask, false, 'a', 'b', ['d']);
    expect([...r.renamed]).toEqual([['d', 'b/d (2)']]);
    expect(t.dump()).toMatchObject({ 'b/d (2)/same': 'new', 'b/d/same': 'old' });
  });

  it('cancelled midway: what was done stays done, the rest stays put', async () => {
    const t = tree();
    const { ask } = answers({ action: 'replace', all: false }, null);
    const r = await run(t, ask, false, 'a', 'b', ['d']);
    expect(r.skipped).toEqual(['d']);
    // (Cancelled at the first name inside: nothing after it moved.)
    expect(t.dump()).toEqual({ 'a/d/same': 'new', 'a/d/only-new': 'n', 'a/d/sub/deep': 'n2', 'b/d/same': 'old', 'b/d/only-old': 'o', 'b/d/sub/deeper': 'o2' });
  });

  it('without a listing of the destination, it asks all the same (no count)', async () => {
    const t = new Tree().add('a/1', 'n').add('b/1', 'o');
    t.broken.add('list:b');
    const { ask, asked } = answers({ action: 'skip', all: false });
    await run(t, ask, false, 'a', 'b', ['1']);
    expect(asked[0].remaining).toBe(0);
  });
});

describe('one item', () => {
  it('says when it kept both, and stops on cancel', async () => {
    const t = new Tree().add('a/x', 'n').add('b/x', 'o');
    const { ask } = answers({ action: 'rename', all: false });
    const tr = new Transfer(t.call, new Batch(ask), false);
    expect(await tr.one(entry(t, 'a/x'), 'a/x', 'b/x')).toEqual({ path: 'b/x (2)', renamed: true });
    t.add('a/y', 'n').add('b/y', 'o');
    const stop = new Transfer(t.call, new Batch(answers(null).ask), false);
    await expect(stop.one(entry(t, 'a/y'), 'a/y', 'b/y')).rejects.toBeInstanceOf(Stopped);
    // A stopped batch asks no more.
    await expect(stop.one(entry(t, 'a/y'), 'a/y', 'b/y')).rejects.toBeInstanceOf(Stopped);
  });

  it('a conflict with nothing said about what is there is taken for a file', async () => {
    const call = vi.fn(async (_m: string, _u: string, b: any) => {
      if (b.on_conflict === 'fail') throw new ApiError(409, 'exists', 'exists', null);
      return { path: b.to };
    }) as unknown as Call;
    const { ask, asked } = answers({ action: 'replace', all: false });
    expect(await new Transfer(call, new Batch(ask), true).one({ is_dir: false }, 'a', 'b')).toEqual({ path: 'b', renamed: false });
    expect(asked[0].existing).toEqual({ is_dir: false });
  });

  it('a batch reports a failure that is not an Error too', async () => {
    const call = vi.fn(async (m: string) => {
      if (m === 'GET') return { entries: [] };
      throw 'no network';
    }) as unknown as Call;
    const r = await new Transfer(call, new Batch(answers().ask), false).all([{ name: 'x', is_dir: false, size: 1, mtime: '' }], 'a', 'b');
    expect(r.failed).toEqual([{ name: 'x', error: 'no network' }]);
  });

  it('other errors pass through, a 409 of another kind too', async () => {
    const call = vi.fn(async () => {
      throw new ApiError(409, 'something is mounted at the destination');
    });
    await expect(new Transfer(call, new Batch(answers().ask), false).one({ is_dir: false }, 'a', 'b')).rejects.toThrow('mounted');
  });
});

describe('keptInside', () => {
  it('names where each went', () => {
    expect(keptInside(['b/d/x (2)'])).toBe('Kept both inside: “b/d/x (2)”.');
  });
});

describe('partly', () => {
  it('says what stayed, and the last failure', () => {
    expect(partly(['d'], [])).toBe('Merged “d” in part: what was skipped stayed where it was.');
    expect(partly(['d', 'e'], ['a/d/x: busy'])).toBe('Merged “d”, “e” in part: what was skipped or failed stayed where it was. a/d/x: busy');
  });
});
