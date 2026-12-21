import { expect } from '@playwright/test';

export const env = (name) => {
  const v = process.env[name];
  if (!v) throw new Error(`${name} is not set: run the tests with tests/ui/run.sh`);
  return v;
};

/** Directory users of tests/compat/auth/openldap/data.ldif. */
export const users = {
  admin: ['alice', 'alice-pw'],
  operator: ['bob', 'bob-pw'],
  viewer: ['carol', 'carol-pw'],
  norole: ['mallory', 'mallory-pw'],
};

export async function ldapLogin(page, [user, password]) {
  await page.goto('/ui/#/login');
  await page.getByLabel('User name').fill(user);
  await page.getByLabel('Password', { exact: true }).fill(password);
  await page.getByRole('button', { name: 'Log in', exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Dashboard' })).toBeVisible();
}

export async function logout(page) {
  await page.getByRole('button', { name: 'Log out' }).click();
  await expect(page.getByRole('link', { name: /Log in with/ })).toBeVisible();
}

/** Waits on the job page until the job has finished; returns its state. */
export async function finishedJob(page) {
  await expect(page.getByRole('heading', { name: /^Jobs \/ #\d+$/ })).toBeVisible();
  const badge = page.locator('.head .badge');
  await expect(badge).toHaveText(/succeeded|warning|failed|cancelled/, { timeout: 60_000 });
  return badge.textContent();
}

/**
 * Clicks `button`, which starts a job, then the link in the toast that
 * announces it; returns the job's final state. Toasts of earlier jobs may
 * still be visible, so it waits for a job number newer than theirs.
 */
export async function startAndOpenJob(page, button) {
  const toasts = page.locator('.toasts .msg').filter({ hasText: /job #\d+ started/ });
  const newest = async () => Math.max(0, ...(await toasts.allTextContents()).map((t) => Number(/job #(\d+)/.exec(t)[1])));
  const before = await newest();
  await button.click();
  await expect.poll(newest, { timeout: 15_000 }).toBeGreaterThan(before);
  const id = await newest();
  await toasts.filter({ hasText: `job #${id} started` }).getByRole('link').click();
  return finishedJob(page);
}

export async function confirm(page, button) {
  const dialog = page.getByRole('dialog');
  await dialog.getByRole('button', { name: button, exact: true }).click();
  await expect(dialog).toHaveCount(0);
}
