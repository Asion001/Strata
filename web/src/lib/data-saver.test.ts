import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { slowOrMetered } from './data-saver.svelte';

const conn = (o: object) => Object.assign(new EventTarget(), o);

describe('slowOrMetered', () => {
  it('follows Save-Data and slow effective types', () => {
    expect(slowOrMetered(undefined)).toBe(false);
    expect(slowOrMetered(conn({ effectiveType: '4g' }))).toBe(false);
    expect(slowOrMetered(conn({ saveData: true, effectiveType: '4g' }))).toBe(true);
    for (const t of ['slow-2g', '2g', '3g']) expect(slowOrMetered(conn({ effectiveType: t }))).toBe(true);
  });
});

describe('dataSaver', () => {
  const store = new Map<string, string>();
  let c: EventTarget & { effectiveType?: string };
  beforeEach(() => {
    vi.resetModules();
    store.clear();
    vi.stubGlobal('localStorage', {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => void store.set(k, v),
      removeItem: (k: string) => void store.delete(k)
    });
    c = conn({ effectiveType: '4g' });
    vi.stubGlobal('navigator', { connection: c });
  });
  afterEach(() => vi.unstubAllGlobals());

  it('is off on a fast connection, and Auto follows a change of connection', async () => {
    const { dataSaver } = await import('./data-saver.svelte');
    expect(dataSaver.choice).toBe('auto');
    expect(dataSaver.on).toBe(false);
    c.effectiveType = '3g';
    c.dispatchEvent(new Event('change'));
    expect(dataSaver.on).toBe(true);
  });

  it('keeps a fixed choice on this device, and Auto clears it', async () => {
    let { dataSaver } = await import('./data-saver.svelte');
    dataSaver.set('on');
    expect(dataSaver.on).toBe(true);
    expect(store.get('strata.dataSaver')).toBe('on');
    vi.resetModules();
    ({ dataSaver } = await import('./data-saver.svelte'));
    expect(dataSaver.choice).toBe('on');
    c.effectiveType = 'slow-2g';
    dataSaver.set('off');
    expect(dataSaver.on).toBe(false);
    dataSaver.set('auto');
    expect(store.has('strata.dataSaver')).toBe(false);
    expect(dataSaver.on).toBe(false); // (the connection hasn't reported a change)
  });

  it('works without a connection API or storage', async () => {
    vi.stubGlobal('navigator', {});
    vi.stubGlobal('localStorage', { getItem: () => { throw new Error('denied'); }, setItem: () => { throw new Error('denied'); } });
    const { dataSaver } = await import('./data-saver.svelte');
    expect(dataSaver.on).toBe(false);
    dataSaver.set('on');
    expect(dataSaver.on).toBe(true);
  });
});
