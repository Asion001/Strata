import { expect, test } from '@playwright/test';
import { enabled, newSession, putFile } from './helpers';

test.skip(!enabled, 'set STRATA_E2E_URL / STRATA_E2E_USER / STRATA_E2E_PASSWORD');

test('the list by keyboard alone: move, select, menu, open, up a folder', async ({ browser }) => {
  const { ctx, page } = await newSession(browser);
  const dir = `keys-${Date.now()}`;
  for (const n of ['apple.txt', 'banana.txt', 'cherry.txt']) await putFile(page, `${dir}/${n}`, n);
  await putFile(page, `${dir}/sub/inner.txt`, 'x');
  await page.goto(`/?p=${encodeURIComponent(dir)}`);
  const row = (n: string) => page.locator(`[data-entry="${n}"]`);
  await expect(row('cherry.txt')).toBeVisible();

  // Arrows from the page start in the list; one tab stop.
  await page.keyboard.press('ArrowDown');
  await expect(row('sub')).toBeFocused();
  await page.keyboard.press('ArrowDown');
  await expect(row('apple.txt')).toBeFocused();
  // Type-ahead.
  await page.keyboard.press('c');
  await expect(row('cherry.txt')).toBeFocused();
  // Space selects; Shift+Up extends.
  await page.keyboard.press('Space');
  await page.keyboard.press('Shift+ArrowUp');
  await expect(row('banana.txt')).toHaveAttribute('aria-selected', 'true');
  await expect(row('cherry.txt')).toHaveAttribute('aria-selected', 'true');
  await expect(page.getByText('2 selected')).toBeVisible();

  // Shift+F10 on a selected item: the menu for the selection; Escape gives focus back.
  await page.keyboard.press('Shift+F10');
  const menu = page.getByRole('menu');
  await expect(menu).toHaveAccessibleName('Actions for 2 items');
  await expect(menu.getByRole('menuitem').first()).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(menu).toBeHidden();
  await expect(row('banana.txt')).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(page.getByText('2 selected')).toBeHidden();

  // Details with Alt+Enter, then the shortcuts sheet with ?.
  await page.keyboard.press('Alt+Enter');
  await expect(page.getByRole('heading', { name: 'banana.txt' })).toBeVisible();
  await page.keyboard.press('Alt+Enter');
  await page.keyboard.press('?');
  await expect(page.getByRole('dialog', { name: 'Keyboard shortcuts' })).toBeVisible();
  await page.keyboard.press('Escape');

  // F2 renames; focus stays on the item under its new name.
  await expect(row('banana.txt')).toBeFocused();
  await page.keyboard.press('F2');
  const box = page.getByRole('dialog').getByRole('textbox');
  await box.fill('blueberry.txt');
  await box.press('Enter');
  await expect(row('blueberry.txt')).toBeFocused();

  // Enter on a folder opens it; Backspace comes back.
  await page.keyboard.press('Home');
  await expect(row('sub')).toBeFocused();
  await page.keyboard.press('Enter');
  await expect(row('inner.txt')).toBeFocused();
  await page.keyboard.press('Backspace');
  // (Back on the folder we came out of.)
  await expect(row('sub')).toBeFocused();
  await expect(row('apple.txt')).toBeVisible();

  // A click on the list's blank space keeps the keys in the list.
  const area = (await page.getByRole('grid', { name: 'Files' }).boundingBox())!;
  await page.mouse.click(area.x + area.width / 2, area.y + area.height - 20);
  await page.keyboard.press('End');
  await expect(row('cherry.txt')).toBeFocused();
  await ctx.close();
});

test('right-click: an item, a selection and empty space', async ({ browser }) => {
  const { ctx, page } = await newSession(browser);
  const dir = `rclick-${Date.now()}`;
  for (const n of ['one.txt', 'two.txt']) await putFile(page, `${dir}/${n}`, n);
  await page.goto(`/?p=${encodeURIComponent(dir)}`);
  const row = (n: string) => page.locator(`[data-entry="${n}"]`);
  const menu = page.getByRole('menu');

  await row('one.txt').click({ button: 'right' });
  await expect(menu).toHaveAccessibleName('Actions for one.txt');
  await expect(menu.getByRole('menuitem', { name: /^Rename/ })).toBeVisible();
  // Inside the window, whatever the point.
  const box = (await menu.boundingBox())!;
  const vp = page.viewportSize()!;
  expect(box.x + box.width).toBeLessThanOrEqual(vp.width);
  expect(box.y + box.height).toBeLessThanOrEqual(vp.height);
  // A click outside closes it.
  await page.mouse.click(5, vp.height - 5);
  await expect(menu).toBeHidden();

  for (const n of ['one.txt', 'two.txt']) await page.getByRole('checkbox', { name: `Select ${n}`, exact: true }).check();
  await row('two.txt').click({ button: 'right' });
  await expect(menu).toHaveAccessibleName('Actions for 2 items');
  await expect(menu.getByRole('menuitem', { name: /^Copy/ })).toBeVisible();
  await page.keyboard.press('Escape');
  await page.keyboard.press('Escape');

  // Empty space: the folder's own actions.
  const list = page.getByRole('grid', { name: 'Files' });
  const lb = (await list.boundingBox())!;
  await page.mouse.click(lb.x + lb.width / 2, lb.y + lb.height - 20, { button: 'right' });
  await expect(menu).toHaveAccessibleName('Folder actions');
  await menu.getByRole('menuitem', { name: /^Select all/ }).click();
  await expect(page.getByText('2 selected')).toBeVisible();
  await ctx.close();
});

test('grid: focus stays on its card when the columns change', async ({ browser }) => {
  const { ctx, page } = await newSession(browser);
  const dir = `grid-keys-${Date.now()}`;
  for (let i = 1; i <= 12; i++) await putFile(page, `${dir}/f${String(i).padStart(2, '0')}.txt`, 'x');
  await page.setViewportSize({ width: 1400, height: 900 });
  await page.goto(`/?p=${encodeURIComponent(dir)}`);
  await page.getByRole('button', { name: 'Grid view' }).click();
  const card = (n: string) => page.locator(`[data-entry="${n}"]`);
  await expect(card('f12.txt')).toBeVisible();
  await card('f06.txt').focus();
  await page.setViewportSize({ width: 900, height: 900 });
  await expect(card('f06.txt')).toBeFocused();
  await page.keyboard.press('ArrowRight');
  await expect(card('f07.txt')).toBeFocused();
  await ctx.close();
});
