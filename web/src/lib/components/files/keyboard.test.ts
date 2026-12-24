import { describe, expect, it } from 'vitest';
import { isTypeAhead, place, step, TypeAhead } from './keyboard';

describe('step', () => {
  it('moves in the list', () => {
    expect(step('ArrowDown', 0, 5)).toBe(1);
    expect(step('ArrowDown', 4, 5)).toBe(4);
    expect(step('ArrowUp', 0, 5)).toBe(0);
    expect(step('ArrowUp', 3, 5)).toBe(2);
    expect(step('Home', 3, 5)).toBe(0);
    expect(step('End', 1, 5)).toBe(4);
    expect(step('PageDown', 1, 50, 1, 10)).toBe(11);
    expect(step('PageUp', 5, 50, 1, 10)).toBe(0);
    // (Left and right do nothing in the list.)
    expect(step('ArrowRight', 1, 5)).toBeNull();
    expect(step('ArrowLeft', 1, 5)).toBeNull();
    expect(step('x', 1, 5)).toBeNull();
  });

  it('moves in the grid', () => {
    expect(step('ArrowRight', 0, 10, 4)).toBe(1);
    expect(step('ArrowLeft', 0, 10, 4)).toBe(0);
    expect(step('ArrowDown', 1, 10, 4)).toBe(5);
    expect(step('ArrowDown', 7, 10, 4)).toBe(9);
    expect(step('ArrowUp', 5, 10, 4)).toBe(1);
    expect(step('PageDown', 0, 100, 4, 2)).toBe(8);
  });

  it('starts at the first (or last) when nothing is focused', () => {
    expect(step('ArrowDown', -1, 5)).toBe(0);
    expect(step('ArrowUp', -1, 5)).toBe(0);
    expect(step('End', -1, 5)).toBe(4);
    expect(step('Enter', -1, 5)).toBeNull();
    expect(step('ArrowDown', 0, 0)).toBeNull();
  });
});

describe('type-ahead', () => {
  const names = ['Apple', 'apricot', 'Banana', 'blueberry', 'cherry'];
  it('finds the next name starting with what is typed', () => {
    let t = 0;
    const ta = new TypeAhead(700, () => t);
    expect(ta.find('b', 0, names)).toBe(2);
    t += 100;
    // (A longer prefix may stay on the focused name.)
    expect(ta.find('a', 2, names)).toBe(2);
    t += 100;
    expect(ta.find('x', 2, names)).toBe(-1);
  });

  it('cycles with the same letter and starts over after a pause', () => {
    let t = 0;
    const ta = new TypeAhead(700, () => t);
    expect(ta.find('a', -1, names)).toBe(0);
    t += 100;
    expect(ta.find('a', 0, names)).toBe(1);
    t += 100;
    expect(ta.find('a', 1, names)).toBe(0);
    t += 1000;
    expect(ta.find('c', 0, names)).toBe(4);
    t += 100;
    expect(ta.find('h', 4, names)).toBe(4);
  });

  it('uses the clock by default', () => {
    expect(new TypeAhead().find('c', 0, names)).toBe(4);
  });

  it('knows a printable key', () => {
    const k = (key: string, m: Partial<KeyboardEvent> = {}) => isTypeAhead({ key, ctrlKey: false, metaKey: false, altKey: false, ...m });
    expect(k('a')).toBe(true);
    expect(k('A')).toBe(true);
    expect(k(' ')).toBe(false);
    expect(k('Enter')).toBe(false);
    expect(k('a', { ctrlKey: true })).toBe(false);
    expect(k('a', { metaKey: true })).toBe(false);
    expect(k('a', { altKey: true })).toBe(false);
  });
});

describe('place', () => {
  it('opens down and right of the point when it fits', () => {
    expect(place(10, 20, 200, 300, 1000, 800)).toEqual({ left: 10, top: 20 });
  });
  it('flips near the right and bottom edges', () => {
    expect(place(950, 700, 200, 300, 1000, 800)).toEqual({ left: 750, top: 400 });
  });
  it('stays inside a viewport smaller than the menu', () => {
    expect(place(100, 100, 400, 900, 300, 600)).toEqual({ left: 8, top: 8 });
  });
});
