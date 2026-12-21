import { expect, test } from '@playwright/test';
import { env, ldapLogin, logout, users } from './helpers.js';

const theme = (page) => page.evaluate(() => document.documentElement.dataset.theme);

test('the colour scheme defaults to fancy, can be switched and is remembered', async ({ page }) => {
  await page.goto('/ui/#/login');
  expect(await theme(page)).toBe('fancy');
  // The fancy scheme credits the author of the texture, as its licence asks.
  await expect(page.locator('.credit')).toContainText('designed by ArthurHidden - Magnific.com');

  // On the login page.
  await page.getByLabel('Colour scheme').selectOption('dark');
  expect(await theme(page)).toBe('dark');
  await expect(page.locator('.credit .fancy-only')).toBeHidden();
  // The other credits stay in every scheme.
  await expect(page.locator('.credit')).toContainText('Rustyrepo on GitHub');
  await expect(page.locator('.credit')).toContainText('Alte DIN 1451 Mittelschrift');
  await expect(page.locator('.credit')).toContainText('Rust with Claude');
  await page.reload();
  expect(await theme(page)).toBe('dark');
  await expect(page.getByLabel('Colour scheme')).toHaveValue('dark');

  // In the header after login; kept across pages, reloads and logout.
  await ldapLogin(page, users.viewer);
  await expect(page.getByLabel('Colour scheme')).toHaveValue('dark');
  await page.getByLabel('Colour scheme').selectOption('bright');
  expect(await theme(page)).toBe('bright');
  expect(await page.evaluate(() => localStorage.getItem('rr-theme'))).toBe('bright');
  await page.goto('/ui/#/jobs');
  await page.reload();
  await expect(page.getByRole('heading', { name: 'Jobs' })).toBeVisible();
  expect(await theme(page)).toBe('bright');
  const light = await page.evaluate(() => getComputedStyle(document.body).backgroundColor);
  await page.getByLabel('Colour scheme').selectOption('fancy');
  const fancy = await page.evaluate(() => getComputedStyle(document.body).backgroundImage);
  expect(fancy).toContain('rust-dark.webp');
  expect(light).not.toBe(await page.evaluate(() => getComputedStyle(document.body).backgroundColor));
  await logout(page);
  expect(await theme(page)).toBe('fancy');
});

test('an unknown stored scheme falls back to fancy', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('rr-theme', 'neon'));
  await page.goto('/ui/#/login');
  expect(await theme(page)).toBe('fancy');
});

test('fonts and textures come from this server and load', async ({ page, request }) => {
  const other = [];
  page.on('request', (r) => { if (!r.url().startsWith(env('RR_UI_BASE'))) other.push(r.url()); });
  await page.goto('/ui/#/login');
  await page.evaluate(() => document.fonts.ready);
  expect(await page.evaluate(() => document.fonts.check('15px "Alte DIN 1451 Mittelschrift"'))).toBe(true);
  expect(other).toEqual([]);
  for (const [path, type] of [['din1451alt.ttf', 'font/ttf'], ['din1451alt_g.ttf', 'font/ttf'], ['rust-dark.webp', 'image/webp'],
    ['rust-plate.webp', 'image/webp'], ['OFL.txt', 'text/plain; charset=utf-8'], ['README.md', 'text/plain; charset=utf-8']]) {
    const r = await request.get(`/ui/assets/${path}`);
    expect(r.status(), path).toBe(200);
    expect(r.headers()['content-type'], path).toBe(type);
  }
});

test('the break-glass notice is a bar at the bottom of the window', async ({ page }) => {
  for (const scheme of ['fancy', 'bright', 'dark']) {
    await page.goto('/ui/#/login');
    await page.getByLabel('Colour scheme').selectOption(scheme);
    await page.getByText('Break-glass account (root)').click();
    await page.getByLabel('Root password').fill(env('RR_UI_ROOT_PASSWORD'));
    await page.getByRole('button', { name: 'Log in as root' }).click();
    const banner = page.locator('.notices .banner');
    await expect(banner).toContainText('Break-glass login as root');
    const box = await banner.boundingBox();
    const view = page.viewportSize();
    expect(Math.round(box.y + box.height), scheme).toBe(view.height);
    expect(Math.round(box.width), scheme).toBe(view.width);
    // It stays there when the page scrolls, and nothing is hidden behind it.
    await page.goto('/ui/#/audit');
    await expect(page.getByRole('heading', { name: 'Audit log' })).toBeVisible();
    await expect(page.locator('main tbody tr').first()).toBeVisible();
    await page.evaluate(() => window.scrollTo(0, document.documentElement.scrollHeight));
    const after = await banner.boundingBox();
    expect(Math.round(after.y + after.height), scheme).toBe(view.height);
    const last = await page.locator('main').boundingBox();
    expect(last.y + last.height, scheme).toBeLessThanOrEqual(after.y + 1);
    // Toasts appear above the bar.
    await page.goto('/ui/#/');
    await page.getByRole('button', { name: 'Collect garbage' }).click();
    const toast = await page.locator('.toasts .msg').first().boundingBox();
    expect(toast.y + toast.height, scheme).toBeLessThanOrEqual(after.y);
    await logout(page);
  }
  // Other users have no bar.
  await ldapLogin(page, users.viewer);
  await expect(page.locator('.notices .banner')).toHaveCount(0);
  await logout(page);
});

test('the documentation is part of the program', async ({ page }) => {
  await ldapLogin(page, users.viewer);
  await page.getByRole('link', { name: 'Documentation', exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Documentation', exact: true })).toBeVisible();
  await page.getByRole('link', { name: 'Administration guide' }).first().click();
  await expect(page.getByRole('heading', { name: 'Documentation / Administration guide' })).toBeVisible();
  await expect(page.locator('.doc pre').first()).toBeVisible();
  await expect(page.locator('.doc table').first()).toBeVisible();
  // A link between documents stays inside the UI.
  expect(await page.locator('.doc a[href^="#/docs/security"]').count()).toBeGreaterThan(0);

  // The "?" next to a headline opens the matching chapter.
  await page.goto('/ui/#/repositories');
  const [docs] = await Promise.all([page.waitForEvent('popup'), page.locator('.head a.help').click()]);
  await expect(docs).toHaveURL(/#\/docs\/admin-guide\/repositoriesname$/);
  await expect(docs.locator('#doc-repositoriesname')).toBeInViewport();
});
