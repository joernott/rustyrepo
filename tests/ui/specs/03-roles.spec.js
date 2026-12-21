import { test, expect } from '@playwright/test';
import { ldapLogin, users } from './helpers.js';

// Runs after 02-operations.spec.js: the repository el9 and the remote
// fixtures exist.

test('viewers can look but not act', async ({ page }) => {
  await ldapLogin(page, users.viewer);
  await expect(page.locator('.who')).toContainText('viewer');
  await expect(page.getByRole('row').filter({ hasText: 'el9' }).first()).toBeVisible();
  await expect(page.getByRole('button', { name: 'Sync' })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Collect garbage' })).toHaveCount(0);
  await expect(page.getByRole('link', { name: 'Storage' })).toHaveCount(0);
  await expect(page.getByRole('link', { name: 'Access' })).toHaveCount(0);
  await page.goto('/ui/#/repositories/el9');
  await expect(page.getByRole('heading', { name: 'el9' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Sync now' })).toHaveCount(0);
  await expect(page.getByRole('link', { name: 'Edit' })).toHaveCount(0);
  await page.goto('/ui/#/access');
  await expect(page.getByText('This page needs the admin role.')).toBeVisible();
  // The API refuses as well (the UI only hides what it cannot do).
  const r = await page.request.post('/api/v1/repositories/el9/sync', { data: {} });
  expect(r.status()).toBe(403);
});

test('operators sync and test, but do not configure', async ({ page }) => {
  await ldapLogin(page, users.operator);
  await page.goto('/ui/#/repositories/el9');
  await expect(page.getByRole('button', { name: 'Sync now' })).toBeVisible();
  await expect(page.getByRole('link', { name: 'Edit' })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Delete' })).toHaveCount(0);
  await page.goto('/ui/#/remotes/fixtures');
  await page.getByRole('button', { name: 'Test connection' }).click();
  await expect(page.getByText('Connection works')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Delete' })).toHaveCount(0);
  await page.goto('/ui/#/repositories/new');
  await expect(page.getByText('Editing repositories needs the admin role.')).toBeVisible();
});

test('requests without the CSRF token are refused', async ({ page }) => {
  await ldapLogin(page, users.operator);
  const r = await page.request.post('/api/v1/repositories/el9/sync', { data: {} });
  expect(r.status()).toBe(403);
  expect((await r.json()).error).toContain('CSRF');
});
