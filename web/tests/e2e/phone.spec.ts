import { devices, expect, test } from '@playwright/test';
import { enabled, newSession, putFile } from './helpers';

test.skip(!enabled, 'set STRATA_E2E_URL / STRATA_E2E_USER / STRATA_E2E_PASSWORD');

// A phone in each engine: Safari on an iPhone, Chrome on an Android.
const phone = ({ browserName }: { browserName: string }) => {
  const { defaultBrowserType: _, ...d } = browserName === 'webkit' ? devices['iPhone 13'] : devices['Pixel 7'];
  return d;
};

test('a phone: the folder title, the + button, selecting from the sheet', async ({ browser, browserName }) => {
  const { ctx, page } = await newSession(browser, phone({ browserName }));
  const dir = `phone-${browserName}-${Date.now()}`;
  for (const n of ['a.txt', 'b.txt', 'c.txt']) await putFile(page, `${dir}/deep/${n}`, n);
  await page.goto(`/?p=${encodeURIComponent(`${dir}/deep`)}`);
  const row = (n: string) => page.locator(`[data-entry="${n}"]`);
  await expect(row('c.txt')).toBeVisible();

  // The folder's name as the title, and a way back up; no sort header (the
  // sort menu says it) and no checkboxes until something is selected.
  await expect(page.getByRole('heading', { level: 1 })).toHaveText('deep');
  await expect(page.getByRole('columnheader', { name: /Name/ })).toBeHidden();
  await expect(row('a.txt').getByRole('checkbox')).toBeHidden();
  // Adding is the + button's: its sheet has the camera too.
  await expect(page.getByRole('button', { name: 'Upload', exact: true })).toBeHidden();
  await page.getByRole('button', { name: 'Add' }).tap();
  const sheet = page.getByRole('menu', { name: 'Folder actions' });
  await expect(sheet.getByRole('menuitem', { name: 'Take a photo or video…' })).toBeVisible();
  await sheet.getByRole('menuitem', { name: 'New folder' }).tap();
  const name = page.getByRole('dialog').getByRole('textbox');
  await name.fill('made');
  await name.press('Enter');
  await expect(row('made')).toBeVisible();

  // Select from an item's sheet; then taps add to the selection, and the bar
  // sits at the bottom, by the thumb.
  await page.getByRole('button', { name: 'Actions for b.txt', exact: true }).tap();
  await page.getByRole('menuitem', { name: 'Select', exact: true }).tap();
  await expect(row('b.txt')).toHaveAttribute('aria-selected', 'true');
  await expect(row('a.txt').getByRole('checkbox')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Add' })).toBeHidden();
  await row('c.txt').tap();
  await expect(page.getByText('2 selected')).toBeVisible();
  const bar = await page.getByRole('toolbar', { name: 'Selected items' }).boundingBox();
  const last = await row('c.txt').boundingBox();
  expect(bar!.y).toBeGreaterThan(last!.y + last!.height);
  await page.getByRole('button', { name: 'Clear selection' }).tap();
  await expect(page.getByText('2 selected')).toBeHidden();

  // Back up a level.
  await page.getByRole('link', { name: `Back to ${dir}` }).tap();
  await expect(page.getByRole('heading', { level: 1 })).toHaveText(dir);
  await ctx.close();
});

test('a phone: a folder opens where it was left; a missing one says so', async ({ browser, browserName }) => {
  const { ctx, page } = await newSession(browser, phone({ browserName }));
  const dir = `phone-scroll-${browserName}-${Date.now()}`;
  for (let i = 0; i < 40; i++) await putFile(page, `${dir}/f${String(i).padStart(2, '0')}.txt`, 'x');
  await page.goto(`/?p=${encodeURIComponent(dir)}`);
  await expect(page.locator('[data-entry="f00.txt"]')).toBeVisible();
  // Scrolled down, up a level, then back: the list is where it was.
  const list = page.locator('.viewport');
  await list.evaluate((el) => el.scrollTo(0, 900));
  await expect(page.locator('[data-entry="f00.txt"]')).toBeHidden();
  await page.getByRole('link', { name: /^Back to / }).tap();
  await expect(page.getByRole('heading', { level: 1 })).toHaveText('Home');
  await page.goBack();
  await expect(page.locator('[data-entry="f20.txt"]')).toBeAttached();
  await expect.poll(() => list.evaluate((el) => el.scrollTop)).toBe(900);

  await page.goto(`/?p=${encodeURIComponent(`${dir}/nope`)}`);
  await expect(page.getByText("This folder isn't here")).toBeVisible();
  await page.getByRole('link', { name: 'Go to Home' }).tap();
  await expect(page.getByRole('heading', { level: 1 })).toHaveText('Home');
  await ctx.close();
});
