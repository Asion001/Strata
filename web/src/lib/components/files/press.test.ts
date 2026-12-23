// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { longPress } from './press';

function pointer(type: string, x: number, y: number, pointerType = 'touch') {
  const e = new MouseEvent(type, { bubbles: true, cancelable: true, clientX: x, clientY: y });
  Object.defineProperty(e, 'pointerType', { value: pointerType });
  return e;
}

describe('longPress', () => {
  let node: HTMLElement;
  let cb: ReturnType<typeof vi.fn<(x: number, y: number) => void>>;
  let action: ReturnType<typeof longPress>;
  beforeEach(() => {
    vi.useFakeTimers();
    node = document.createElement('div');
    document.body.append(node);
    cb = vi.fn<(x: number, y: number) => void>();
    action = longPress(node, cb);
  });
  afterEach(() => {
    action.destroy();
    node.remove();
    vi.useRealTimers();
  });

  it('fires after a still hold and swallows the click that ends it, wherever it lands', () => {
    node.dispatchEvent(pointer('pointerdown', 5, 6));
    vi.advanceTimersByTime(499);
    expect(cb).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(cb).toHaveBeenCalledWith(5, 6);
    // (The menu's backdrop is now under the finger.)
    const backdrop = document.createElement('div');
    document.body.append(backdrop);
    const onClick = vi.fn();
    backdrop.addEventListener('click', onClick);
    backdrop.dispatchEvent(pointer('pointerup', 5, 6));
    backdrop.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
    expect(onClick).not.toHaveBeenCalled();
    // The next click goes through.
    backdrop.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
    expect(onClick).toHaveBeenCalledTimes(1);
    backdrop.remove();
  });

  it('stops swallowing a moment after the finger lifts with no click', () => {
    node.dispatchEvent(pointer('pointerdown', 1, 1));
    vi.advanceTimersByTime(500);
    document.dispatchEvent(pointer('pointercancel', 1, 1));
    vi.advanceTimersByTime(400);
    const onClick = vi.fn();
    node.addEventListener('click', onClick);
    node.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    expect(onClick).toHaveBeenCalledTimes(1);
  });

  it('ignores a mouse, a moving finger, an early lift and a native menu', () => {
    node.dispatchEvent(pointer('pointerdown', 0, 0, 'mouse'));
    vi.advanceTimersByTime(600);
    node.dispatchEvent(pointer('pointerdown', 0, 0));
    node.dispatchEvent(pointer('pointermove', 4, 4));
    node.dispatchEvent(pointer('pointermove', 20, 0));
    vi.advanceTimersByTime(600);
    node.dispatchEvent(pointer('pointerdown', 0, 0));
    node.dispatchEvent(pointer('pointerup', 0, 0));
    vi.advanceTimersByTime(600);
    node.dispatchEvent(pointer('pointerdown', 0, 0));
    node.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true }));
    vi.advanceTimersByTime(600);
    expect(cb).not.toHaveBeenCalled();
    // (A new callback is used from then on.)
    const next = vi.fn();
    action.update?.(next);
    node.dispatchEvent(pointer('pointerdown', 2, 3));
    vi.advanceTimersByTime(500);
    expect(next).toHaveBeenCalledWith(2, 3);
  });
});
