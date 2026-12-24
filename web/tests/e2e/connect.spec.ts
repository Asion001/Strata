import { expect, test } from '@playwright/test';
import { enabled, login } from './helpers';

test.skip(!enabled, 'needs a server (STRATA_E2E_PASSWORD)');

const ua = 'Mozilla/5.0 (Android) Nextcloud-android/33.0.0';

test('a phone app signs in, works, and is disconnected', async ({ page, request }) => {
  const start = await (await request.post('/index.php/login/v2', { headers: { 'user-agent': ua } })).json();
  const poll = () => request.post(start.poll.endpoint, { form: { token: start.poll.token } });
  expect((await poll()).status()).toBe(404);

  // The page the app opens: signing in comes first, then back to it.
  await page.goto(start.login);
  await page.getByLabel('Username').fill(process.env.STRATA_E2E_USER ?? 'admin');
  await page.getByLabel('Password').fill(process.env.STRATA_E2E_PASSWORD!);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('heading', { name: 'Connect Nextcloud for Android?' })).toBeVisible();
  await page.getByRole('button', { name: 'Allow' }).click();
  await expect(page.getByRole('heading', { name: 'Connected' })).toBeVisible();

  const got = await poll();
  expect(got.status()).toBe(200);
  const { loginName, appPassword } = await got.json();
  const auth = { authorization: 'Basic ' + Buffer.from(`${loginName}:${appPassword}`).toString('base64') };
  const me = () => request.get('/ocs/v2.php/cloud/user?format=json', { headers: auth });
  expect((await me()).status()).toBe(200);

  await page.goto('/settings');
  await page.getByRole('button', { name: /^Disconnect Nextcloud for Android/ }).first().click();
  await page.getByRole('dialog').getByRole('button', { name: 'Disconnect' }).click();
  await expect.poll(async () => (await me()).status()).toBe(401);
});

test('an expired or made-up sign-in says so', async ({ page }) => {
  await login(page);
  await page.goto('/connect?flow=00ff');
  await expect(page.getByRole('heading', { name: 'This sign-in has expired' })).toBeVisible();
});

test('another account signs in first, then allows it', async ({ page, request }) => {
  const start = await (await request.post('/index.php/login/v2', { headers: { 'user-agent': ua } })).json();
  await login(page);
  await page.goto(start.login);
  await page.getByRole('button', { name: 'Use another account' }).click();
  await page.getByRole('button', { name: 'Sign out' }).click();
  await expect(page.getByRole('button', { name: 'Sign in' })).toBeVisible();
  expect((await page.request.get('/api/auth/me')).status()).toBe(401);
  await page.getByLabel('Username').fill(process.env.STRATA_E2E_USER ?? 'admin');
  await page.getByLabel('Password').fill(process.env.STRATA_E2E_PASSWORD!);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('heading', { name: 'Connect Nextcloud for Android?' })).toBeVisible();
});

test('a QR code connects a phone, and ends when closed', async ({ page, request }) => {
  await login(page);
  await page.goto('/settings');
  const codes: { link: string }[] = [];
  page.on('response', async (r) => {
    if (r.request().method() === 'POST' && r.url().endsWith('/api/app-passwords')) codes.push(await r.json());
  });
  const open = page.getByRole('button', { name: 'Connect a phone' });
  const qr = page.getByRole('img', { name: /QR code/ });
  const me = (link: string) => {
    const [, user, password, server] = /^nc:\/\/login\/user:(.+)&password:(.+)&server:(.+)$/.exec(link)!;
    const pair = Buffer.from(`${user}:${password}`).toString('base64');
    return request.get(`${server}/ocs/v2.php/cloud/user?format=json`, { headers: { 'user-agent': ua, authorization: `Basic ${pair}` } });
  };

  await open.click();
  await expect(qr).toBeVisible();
  await page.getByRole('button', { name: 'Close' }).click();
  await expect(qr).toBeHidden();
  await expect.poll(async () => (await me(codes[0].link)).status()).toBe(401);

  // Leaving the page ends it too.
  await open.click();
  await expect(qr).toBeVisible();
  await page.reload();
  await expect.poll(async () => (await me(codes[1].link)).status()).toBe(401);

  await open.click();
  await expect(qr).toBeVisible();
  await expect.poll(() => codes.length).toBe(3);
  expect((await me(codes[2].link)).status()).toBe(200);
  await expect(page.getByText('Nextcloud for Android is connected')).toBeVisible();
  await expect(qr).toBeHidden();
  // (Still signed in once the code is gone from the page.)
  expect((await me(codes[2].link)).status()).toBe(200);
  await page.getByRole('button', { name: /^Disconnect Nextcloud for Android/ }).first().click();
  await page.getByRole('dialog').getByRole('button', { name: 'Disconnect' }).click();
  await expect.poll(async () => (await me(codes[2].link)).status()).toBe(401);
});
