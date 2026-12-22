import { test } from '@playwright/test';
import { ldapLogin, users } from './helpers.js';

// Screenshots of the main pages (in all colour schemes) into results/screenshots,
// for reviews and documentation. Only with RR_UI_SCREENSHOTS=1.
test.skip(!process.env.RR_UI_SCREENSHOTS, 'set RR_UI_SCREENSHOTS=1');

for (const scheme of ['fancy', 'bright', 'dark']) {
  test(`screenshots (${scheme})`, async ({ page }) => {
    await page.addInitScript((t) => localStorage.setItem('rr-theme', t), scheme);
    await page.setViewportSize({ width: 1360, height: 860 });
    await page.goto('/ui/#/login');
    await page.screenshot({ path: `results/screenshots/${scheme}-login.png` });
    await ldapLogin(page, users.admin);
    const pages = [
      ['dashboard', '#/'],
      ['repository', '#/repositories/el9'],
      ['snapshots', '#/repositories/el9?tab=snapshots'],
      ['remote', '#/remotes/fixtures'],
      ['remote-edit', '#/remotes/fixtures/edit'],
      ['repository-edit', '#/repositories/el9/edit'],
      ['repository-new', '#/repositories/new'],
      ['repositories', '#/repositories'],
      ['docs', '#/docs'],
      ['docs-guide', '#/docs/admin-guide'],
      ['docs-chapter', '#/docs/admin-guide/06.Remotes-repositories-and-signing-keys/strategies'],
      ['publications', '#/publications'],
      ['keys', '#/keys'],
      ['jobs', '#/jobs'],
      ['access', '#/access'],
      ['storage', '#/storage'],
    ];
    for (const [name, hash] of pages) {
      await page.goto(`/ui/${hash}`);
      await page.waitForLoadState('networkidle');
      await page.screenshot({ path: `results/screenshots/${scheme}-${name}.png`, fullPage: !name.startsWith('docs-') });
    }
    await page.goto('/ui/#/jobs');
    await page.locator('tbody a').first().click();
    await page.waitForTimeout(800);
    await page.screenshot({ path: `results/screenshots/${scheme}-job.png`, fullPage: true });
    await page.goto('/ui/#/repositories/el9?tab=snapshots');
    await page.getByRole('button', { name: 'Show differences' }).click();
    await page.waitForLoadState('networkidle');
    await page.screenshot({ path: `results/screenshots/${scheme}-diff.png`, fullPage: true });
    await page.goto('/ui/#/repositories/el9?tab=deps');
    await page.getByRole('button', { name: 'Check dependencies' }).click();
    await page.waitForLoadState('networkidle');
    await page.screenshot({ path: `results/screenshots/${scheme}-deps.png`, fullPage: true });
  });
}
