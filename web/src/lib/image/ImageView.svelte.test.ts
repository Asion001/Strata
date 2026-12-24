// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import ImageView from './ImageView.svelte';

globalThis.ResizeObserver ??= class {
  observe() {}
  unobserve() {}
  disconnect() {}
} as unknown as typeof ResizeObserver;

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
  if (comp) unmount(comp);
  comp = null;
  vi.restoreAllMocks();
  document.body.innerHTML = '';
});

describe('ImageView', () => {
  it('fetches the original only when zoomed past the preview, then shows it', () => {
    vi.spyOn(Element.prototype, 'getBoundingClientRect').mockReturnValue({
      width: 1016, height: 816, left: 0, top: 0, right: 1016, bottom: 816, x: 0, y: 0, toJSON: () => ({})
    } as DOMRect);
    const target = document.createElement('div');
    document.body.append(target);
    const props = $state({ src: '/m/a', original: '/o/a.jpg', name: 'a.jpg', view: { s: 1, x: 0, y: 0 } });
    comp = mount(ImageView, { target, props });
    flushSync();
    const preview = target.querySelector('[data-testid="viewer-image"]') as HTMLImageElement;
    Object.defineProperty(preview, 'naturalWidth', { value: 2048 });
    Object.defineProperty(preview, 'naturalHeight', { value: 1365 });
    preview.dispatchEvent(new Event('load'));
    flushSync();
    const orig = () => target.querySelector('[data-testid="viewer-original"]') as HTMLImageElement | null;
    expect(orig()).toBeNull(); // 1000 px shown, 2048 px preview: sharp enough
    props.view = { s: 3, x: 0, y: 0 };
    flushSync();
    expect(orig()?.getAttribute('src')).toBe('/o/a.jpg');
    expect(orig()!.classList.contains('shown')).toBe(false);
    orig()!.dispatchEvent(new Event('load'));
    flushSync();
    expect(orig()!.classList.contains('shown')).toBe(true);
    props.view = { s: 1, x: 0, y: 0 };
    flushSync();
    expect(orig()).not.toBeNull(); // once fetched, it stays
  });

  it('with data saver on, offers the original on zoom instead of fetching it', () => {
    vi.spyOn(Element.prototype, 'getBoundingClientRect').mockReturnValue({
      width: 1016, height: 816, left: 0, top: 0, right: 1016, bottom: 816, x: 0, y: 0, toJSON: () => ({})
    } as DOMRect);
    const target = document.createElement('div');
    document.body.append(target);
    const props = $state({ src: '/m/a', original: '/o/a.jpg', name: 'a.jpg', saver: true, view: { s: 1, x: 0, y: 0 } });
    comp = mount(ImageView, { target, props });
    flushSync();
    const preview = target.querySelector('[data-testid="viewer-image"]') as HTMLImageElement;
    Object.defineProperty(preview, 'naturalWidth', { value: 2048 });
    Object.defineProperty(preview, 'naturalHeight', { value: 1365 });
    preview.dispatchEvent(new Event('load'));
    flushSync();
    const button = () => [...target.querySelectorAll('button')].find((b) => b.textContent === 'Load original');
    expect(button()).toBeUndefined();
    props.view = { s: 3, x: 0, y: 0 };
    flushSync();
    expect(target.querySelector('[data-testid="viewer-original"]')).toBeNull();
    button()!.click();
    flushSync();
    expect(target.querySelector('[data-testid="viewer-original"]')?.getAttribute('src')).toBe('/o/a.jpg');
    expect(button()).toBeUndefined();
  });

  it('never fetches an original when there is none', () => {
    const target = document.createElement('div');
    document.body.append(target);
    const props = $state({ src: '/m/a', name: 'a.cr3', view: { s: 8, x: 0, y: 0 } });
    comp = mount(ImageView, { target, props });
    flushSync();
    target.querySelector('[data-testid="viewer-image"]')!.dispatchEvent(new Event('load'));
    flushSync();
    expect(target.querySelector('[data-testid="viewer-original"]')).toBeNull();
  });
});
