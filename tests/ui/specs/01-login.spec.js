import { test, expect } from '@playwright/test';
import { env, ldapLogin, logout, users } from './helpers.js';

test('the login page offers OIDC, LDAP and root', async ({ page }) => {
  await page.goto('/');
  await expect(page).toHaveURL(/\/ui\/#\/login$/);
  await expect(page.getByRole('link', { name: 'Log in with Keycloak' })).toBeVisible();
  await expect(page.getByLabel('User name')).toBeVisible();
  await expect(page.getByText('Break-glass account (root)')).toBeVisible();
});

test('wrong passwords and users without a role are refused', async ({ page }) => {
  await page.goto('/ui/#/login');
  await page.getByLabel('User name').fill('alice');
  await page.getByLabel('Password', { exact: true }).fill('wrong');
  await page.getByRole('button', { name: 'Log in', exact: true }).click();
  await expect(page.getByRole('alert')).toContainText('invalid username or password');

  await page.getByLabel('User name').fill(users.norole[0]);
  await page.getByLabel('Password', { exact: true }).fill(users.norole[1]);
  await page.getByRole('button', { name: 'Log in', exact: true }).click();
  await expect(page.getByRole('alert')).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Dashboard' })).toHaveCount(0);
});

test('LDAP login, session and logout', async ({ page }) => {
  await ldapLogin(page, users.admin);
  await expect(page.locator('.who')).toContainText('ldap:alice');
  await expect(page.locator('.who')).toContainText('admin');
  // The session survives a reload.
  await page.reload();
  await expect(page.getByRole('heading', { name: 'Dashboard' })).toBeVisible();
  await logout(page);
  // Afterwards the API refuses the old cookie.
  await page.goto('/ui/#/jobs');
  await expect(page).toHaveURL(/#\/login$/);
});

test('break-glass root login shows a banner and is reported', async ({ page }) => {
  await page.goto('/ui/#/login');
  await page.getByText('Break-glass account (root)').click();
  await page.getByLabel('Root password').fill(env('RR_UI_ROOT_PASSWORD'));
  await page.getByRole('button', { name: 'Log in as root' }).click();
  await expect(page.locator('.banner')).toContainText('Break-glass login as root');
  await expect(page.getByText(/break-glass root login\(s\) in the last 24 hours/)).toBeVisible();
  await logout(page);
});
