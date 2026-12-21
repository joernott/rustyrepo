import { test, expect } from '@playwright/test';

async function keycloakLogin(page, user) {
  await page.goto('/ui/#/login');
  await page.getByRole('link', { name: 'Log in with Keycloak' }).click();
  await page.locator('#username').fill(user);
  await page.locator('#password').fill(`${user}-pw`);
  await page.locator('#kc-login').click();
}

test('single sign-on with Keycloak, personal token, logout at the provider', async ({ page }) => {
  await keycloakLogin(page, 'kc-alice');
  await expect(page.getByRole('heading', { name: 'Dashboard' })).toBeVisible();
  await expect(page.locator('.who')).toContainText('oidc:kc-alice');
  await expect(page.locator('.who')).toContainText('admin');

  await page.locator('.who').getByRole('link').click();
  await expect(page.getByRole('heading', { name: 'My account' })).toBeVisible();
  await page.getByLabel('Name', { exact: true }).fill('laptop');
  await page.getByLabel('Role').selectOption('viewer');
  await page.getByRole('button', { name: 'Create token' }).click();
  await expect(page.getByRole('dialog').getByLabel('secret')).toHaveValue(/^rr_/);
  await page.getByRole('button', { name: 'Done' }).click();
  await expect(page.getByRole('cell', { name: 'laptop' })).toBeVisible();

  // Logout ends the Keycloak session too: the next login asks again.
  await page.getByRole('button', { name: 'Log out' }).click();
  await expect(page.getByRole('link', { name: 'Log in with Keycloak' })).toBeVisible();
  await page.getByRole('link', { name: 'Log in with Keycloak' }).click();
  await expect(page.locator('#username')).toBeVisible();
});

test('a user without a mapped group gets an error on the login page', async ({ page }) => {
  await keycloakLogin(page, 'kc-carol');
  await expect(page).toHaveURL(/#\/login\?error=/);
  await expect(page.getByRole('alert')).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Dashboard' })).toHaveCount(0);
});
