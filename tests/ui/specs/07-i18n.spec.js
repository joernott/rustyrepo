import { expect, test } from '@playwright/test';
import { users } from './helpers.js';

// A browser that prefers German.
test.use({ locale: 'de-DE' });

test('the UI follows the browser language and can be switched', async ({ page }) => {
  await page.goto('/ui/#/login');
  expect(await page.evaluate(() => document.documentElement.lang)).toBe('de');
  await expect(page.getByRole('button', { name: 'Anmelden', exact: true })).toBeVisible();
  await expect(page.locator('.credit')).toContainText('Rustyrepo auf GitHub');

  // Chosen on the login page, remembered across reloads.
  await page.getByLabel('Sprache').selectOption('en');
  await expect(page.getByRole('button', { name: 'Log in', exact: true })).toBeVisible();
  expect(await page.evaluate(() => document.documentElement.lang)).toBe('en');
  await page.reload();
  await expect(page.getByLabel('Language')).toHaveValue('en');
  await page.getByLabel('Language').selectOption('de');

  await page.getByLabel('Benutzername').fill(users.operator[0]);
  await page.getByLabel('Passwort', { exact: true }).fill(users.operator[1]);
  await page.getByRole('button', { name: 'Anmelden', exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Übersicht' })).toBeVisible();
  await expect(page.getByRole('navigation', { name: 'Hauptmenü' }).getByRole('link', { name: 'Veröffentlichungen' })).toBeVisible();
  await expect(page.locator('header')).toContainText('Operator');

  // Values from the server are shown translated, the filter still sends them as they are.
  await page.goto('/ui/#/jobs');
  await expect(page.getByRole('heading', { name: 'Jobs' })).toBeVisible();
  await page.getByLabel('Status').selectOption({ label: 'erfolgreich' });
  await expect(page).toHaveURL(/state=succeeded/);
  const states = page.locator('table .badge[class*="state-"]');
  if (await states.count()) await expect(states.first()).toHaveText('erfolgreich');

  // Documentation stays English, and says so.
  await page.goto('/ui/#/docs');
  await expect(page.getByRole('heading', { name: 'Dokumentation' })).toBeVisible();
  await expect(page.getByText('Sie ist auf Englisch geschrieben.')).toBeVisible();

  // Switching in the header re-renders the page in the other language.
  await page.getByLabel('Sprache').selectOption('en');
  await expect(page.getByRole('heading', { name: 'Documentation' })).toBeVisible();
  await expect(page.getByText('It is written in English.')).toHaveCount(0);
  await page.getByRole('button', { name: 'Log out' }).click();
});
