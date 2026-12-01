// Move and copy with name conflicts: when a name is taken, the user picks
// Replace (Merge, for a folder onto a folder), Keep both or Skip, once for
// the whole batch if they like. No dialog or network code of its own: both
// come in, so the logic is tested on its own.
import { ApiError, type Entry, type Existing } from '$lib/api';
import { join } from '$lib/format';
import type { Choice, ConflictOpts, Side } from '$lib/dialogs.svelte';

export type Ask = (o: ConflictOpts) => Promise<Choice | null>;
export type Call = <T = any>(method: string, url: string, body?: unknown, meta?: { offlineAt?: string | null }) => Promise<T>;
export type Mode = 'fail' | 'replace' | 'rename';
type Decision = Choice['action'] | 'stop';

/** Cancelled from a conflict dialog: nothing more is done. */
export class Stopped extends Error {
  constructor() {
    super('stopped');
  }
}

/** The answers of one batch: asks, and remembers "apply to all". */
export class Batch {
  #sticky: Choice['action'] | null = null;
  /** Whether the sticky answer was given about a folder (a Replace for
   *  files is no Merge for folders, nor the other way round). */
  #stickyDir = false;
  #stop: { stopped: boolean };
  /** Paths known to be taken and not come to yet (for "apply to the other N"). */
  #ahead = new Set<string>();
  constructor(
    private ask: Ask,
    stop = { stopped: false },
    /** No Merge offered (a rename: merging is no rename). */
    private noMerge = false
  ) {
    this.#stop = stop;
  }

  get stopped() {
    return this.#stop.stopped;
  }

  /** For what is inside a merged folder: its own "apply to all" (an answer
   *  given out here never covers what no one was told about), the same
   *  cancel. */
  inner() {
    return new Batch(this.ask, this.#stop, this.noMerge);
  }

  /** These paths are taken. */
  expect(paths: string[]) {
    for (const p of paths) this.#ahead.add(p);
  }

  /** `path` is come to, asked about or not. */
  passed(path: string) {
    this.#ahead.delete(path);
  }

  async decide(path: string, existing: Side, incoming: Side): Promise<Decision> {
    if (this.stopped) return 'stop';
    this.passed(path);
    // (A file and a folder can't replace each other: that one asks.)
    const canReplace = existing.is_dir === incoming.is_dir && !(this.noMerge && existing.is_dir);
    if (this.#sticky && (this.#sticky !== 'replace' || (canReplace && existing.is_dir === this.#stickyDir))) return this.#sticky;
    const name = path.slice(path.lastIndexOf('/') + 1);
    const kind = existing.is_dir ? 'A folder' : 'A file';
    const c = await this.ask({ title: `${kind} named “${name}” is already there`, name, existing, incoming, remaining: this.#ahead.size, replace: canReplace });
    if (!c) {
      this.#stop.stopped = true;
      return 'stop';
    }
    if (c.all) {
      this.#sticky = c.action;
      this.#stickyDir = existing.is_dir;
    }
    // (Never a Replace where none was offered.)
    return c.action === 'replace' && !canReplace ? 'rename' : c.action;
  }
}

/** A merge where nothing went, with the error of what failed inside (its
 *  path said). */
class Inner extends Error {}

/** What a batch did, by top-level name. */
export type Tally = {
  done: string[];
  skipped: string[];
  failed: { name: string; error: string }[];
  /** Kept both: name -> the path it got. */
  renamed: Map<string, string>;
  /** Merged, but what was skipped inside stayed where it was. */
  partial: string[];
};

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** Said after a merge that kept both of some names inside. */
export const keptInside = (paths: string[]) => `Kept both inside: ${paths.map((p) => `“${p}”`).join(', ')}.`;

/** Said after a merge that left some of it behind. */
export const partly = (names: string[], errors: string[]) =>
  `Merged ${names.map((n) => `“${n}”`).join(', ')} in part: what was skipped${errors.length ? ' or failed' : ''} stayed where it was.${errors.length ? ` ${errors.at(-1)}` : ''}`;
/** A folder's listing, from the server (never one cached for offline:
 *  what moves, and whether a folder is empty, go by it). */
const listing = async (call: Call, path: string): Promise<Entry[]> => {
  const meta: { offlineAt?: string | null } = {};
  const r = await call<{ entries: Entry[] }>('GET', `/api/files/list?path=${encodeURIComponent(path)}`, undefined, meta);
  if (meta.offlineAt) throw new Error('The server can’t be reached; try again.');
  return r.entries;
};

export class Transfer {
  /** What failed inside merged folders (path: error). */
  errors: string[] = [];
  /** Kept both inside merged folders: the paths they got. */
  keptInside: string[] = [];
  constructor(
    private call: Call,
    private batch: Batch,
    private copy: boolean
  ) {}

  /** Move or copy `items` of `fromDir` into `toDir`, each under its name. */
  async all(items: Pick<Entry, 'name' | 'is_dir' | 'size' | 'mtime'>[], fromDir: string, toDir: string): Promise<Tally> {
    const t: Tally = { done: [], skipped: [], failed: [], renamed: new Map(), partial: [] };
    await this.#countAhead(this.batch, items.map((i) => i.name), toDir);
    for (const item of items) {
      const to = join(toDir, item.name);
      if (this.batch.stopped) {
        t.skipped.push(item.name);
        continue;
      }
      try {
        const r = await this.one(item, join(fromDir, item.name), to);
        if (r === 'skipped') t.skipped.push(item.name);
        else {
          t.done.push(item.name);
          if (r.renamed) t.renamed.set(item.name, r.path);
          if (r.partial) t.partial.push(item.name);
        }
      } catch (e) {
        if (e instanceof Stopped) t.skipped.push(item.name);
        else t.failed.push({ name: item.name, error: message(e) });
      } finally {
        this.batch.passed(to);
      }
    }
    return t;
  }

  /** One item; a folder merged into another goes item by item (`partial`
   *  when some of it was skipped and stayed). */
  async one(item: Side, from: string, to: string, mode: Mode = 'fail', batch = this.batch): Promise<{ path: string; renamed: boolean; partial?: boolean } | 'skipped'> {
    try {
      const r = await this.call<{ path: string }>('POST', this.copy ? '/api/files/copy' : '/api/files/move', { from, to, on_conflict: mode });
      // (Only "keep both" picks another name; compared as the server writes
      // paths: no empty parts.)
      return { path: r.path, renamed: mode === 'rename' && r.path !== to.split('/').filter(Boolean).join('/') };
    } catch (e) {
      if (!(e instanceof ApiError && e.status === 409 && e.code === 'exists' && mode === 'fail')) throw e;
      const there: Existing | Side = e.details ?? { is_dir: false };
      const d = await batch.decide(to, there, item);
      if (d === 'stop') throw new Stopped();
      if (d === 'skip') return 'skipped';
      if (d === 'rename') return this.one(item, from, to, 'rename', batch);
      if (item.is_dir && there.is_dir) {
        // (Never into itself, as a rename to "x/sub" would.)
        // (Nor into one it is inside: the two would be the same tree.)
        if (to.startsWith(`${from}/`) || from.startsWith(`${to}/`)) throw new Error('A folder can’t be merged with one it is inside, or that is inside it.');
        // (What it skipped stays where it was, with its folder.)
        const errors = this.errors.length;
        const { whole, any } = await this.#merge(from, to, batch.inner());
        // (Nothing of it went: said as for a file, and only once.)
        if (!whole && !any) {
          const last = this.errors.at(-1);
          const failed = this.errors.length > errors;
          // (Said once, or not at all for one cancelled.)
          this.errors.length = errors;
          if (batch.stopped) throw new Stopped();
          if (failed) throw new Inner(last!);
          return 'skipped';
        }
        return { path: to, renamed: false, partial: !whole };
      }
      return this.one(item, from, to, 'replace', batch);
    }
  }

  /** Put what is in folder `from` into folder `to`, asking per name taken.
   *  A move removes `from` once it is empty. Whether all of it went, and
   *  whether any of it did. */
  async #merge(from: string, to: string, batch: Batch): Promise<{ whole: boolean; any: boolean }> {
    const inside = await listing(this.call, from);
    await this.#countAhead(
      batch,
      inside.map((e) => e.name),
      to
    );
    let whole = true;
    let any = false;
    for (const e of inside) {
      // (Cancelled: the rest stays where it is.)
      if (batch.stopped) return { whole: false, any };
      // (A mount inside stays: mounts move on the Mounts page.)
      if (e.mount_id) {
        whole = false;
        batch.passed(join(to, e.name));
        continue;
      }
      // (One that fails stays, and the others go on: what went already
      // can't be told apart from it.)
      try {
        const r = await this.one(e, join(from, e.name), join(to, e.name), 'fail', batch);
        if (r === 'skipped' || r.partial) whole = false;
        if (r !== 'skipped' && r.renamed) this.keptInside.push(r.path);
        if (r !== 'skipped') any = true;
      } catch (err) {
        // (A folder inside that failed as a whole said where already.)
        if (err instanceof Inner) this.errors.push(err.message);
        else if (!(err instanceof Stopped)) this.errors.push(`${join(from, e.name)}: ${message(err)}`);
        whole = false;
      } finally {
        batch.passed(join(to, e.name));
      }
    }
    // (Only when nothing was left behind, and nothing came in meanwhile: the
    // server checks it is empty as it deletes.)
    if (whole && !this.copy) {
      try {
        await this.call('POST', '/api/files/delete', { paths: [from], if_empty: true });
      } catch (err) {
        // (Something there the listing didn't show, or put there meanwhile:
        // it stays, said so.)
        if (err instanceof ApiError && err.status === 409) {
          this.errors.push(`${from}: ${message(err)}`);
          whole = false;
        }
        // (Otherwise only an empty folder left over: all of it went.)
      }
    }
    return { whole, any };
  }

  /** How many of `names` are taken in `dir` (best effort). */
  async #countAhead(batch: Batch, names: string[], dir: string) {
    try {
      const there = new Set((await listing(this.call, dir)).map((e) => e.name));
      batch.expect(names.filter((n) => there.has(n)).map((n) => join(dir, n)));
    } catch {
      // (Not listed: "apply to all" shows without a count.)
    }
  }
}
