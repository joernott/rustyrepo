import http from 'node:http';
import fs from 'node:fs';
import { expect, test } from '@playwright/test';
import { confirm, env, ldapLogin, users } from './helpers.js';

// A download page of "upstream": lists hello 1.0 and 1.2 and serves the
// packages. The repository "local" (02-operations) has hello 1.0.
let server;
let page_url;
test.beforeAll(async () => {
  const pkgs = `${env('RR_UI_FIXTURES')}/rpm/v2/Packages`;
  server = http.createServer((req, res) => {
    if (req.url === '/downloads/') {
      res.end('<a href="hello-1.0-1.noarch.rpm">1.0</a> <a href="hello-1.2-1.noarch.rpm">1.2</a>');
      return;
    }
    const m = /^\/downloads\/(hello-[0-9.]+-1\.noarch\.rpm)$/.exec(req.url);
    if (m && fs.existsSync(`${pkgs}/${m[1]}`)) {
      res.end(fs.readFileSync(`${pkgs}/${m[1]}`));
      return;
    }
    res.statusCode = 404;
    res.end('not found');
  });
  await new Promise((ok) => server.listen(0, '127.0.0.1', ok));
  page_url = `http://127.0.0.1:${server.address().port}/downloads/`;
});
test.afterAll(() => server && server.close());

test('a release monitor finds a version, publishes it, and entries can be acknowledged', async ({ page }) => {
  // Several steps, one of them waiting for an upload job: slow on CI runners.
  test.setTimeout(180_000);
  await ldapLogin(page, users.admin);

  await test.step('create a monitor for a download page', async () => {
    await page.getByRole('link', { name: 'Monitors' }).click();
    await expect(page.getByText('No monitors yet.')).toBeVisible();
    await page.getByRole('link', { name: 'New monitor' }).click();
    await page.getByLabel('Name', { exact: true }).fill('hello');
    await page.getByLabel('Repository', { exact: true }).selectOption('local');

    // GitHub: pattern and API URL are derived until "Custom" is ticked.
    await expect(page.getByLabel('Pattern', { exact: true })).toBeDisabled();
    await expect(page.getByLabel('Pattern', { exact: true })).toHaveValue(/release-/);
    await page.getByLabel('URL', { exact: true }).fill('https://ghe.example.com/owner/project');
    await expect(page.getByLabel('API URL', { exact: true }).first()).toHaveValue('https://ghe.example.com/api/v3');
    await expect(page.getByLabel('API URL', { exact: true }).first()).toBeDisabled();
    await page.getByLabel('URL', { exact: true }).fill('https://ghe.example.com/owner');
    await page.getByLabel('URL', { exact: true }).blur();
    await expect(page.getByText('Expected the project’s address')).toBeVisible();

    // Fields are checked when left; the schedule by the server.
    await expect(page.getByLabel('Schedule (cron)')).toHaveValue('0 6 * * *');
    await page.getByLabel('Schedule (cron)').fill('61 * * * *');
    await page.getByLabel('Schedule (cron)').blur();
    await expect(page.getByText(/out of range 0-59/)).toBeVisible();
    await page.getByLabel('Schedule (cron)').fill('0 6 * * *');
    await page.getByLabel('Schedule (cron)').blur();
    await expect(page.getByText(/^Next: /)).toBeVisible();

    // The package is picked from the repository.
    await page.getByRole('button', { name: 'Search packages' }).click();
    const search = page.getByRole('dialog', { name: 'Search packages' });
    await search.getByLabel('Part of the name').fill('hel');
    await search.getByRole('link', { name: 'hello', exact: true }).click();
    await expect(page.getByLabel('Package', { exact: true })).toHaveValue('hello');
    await expect(page.getByText('In the repository: version 1.0.')).toBeVisible();

    // Release assets: common patterns of the repository's format.
    await page.getByLabel('Action', { exact: true }).selectOption('download');
    await page.getByLabel('Common patterns').selectOption('\\.noarch\\.rpm$');
    await expect(page.getByLabel('Release assets (regular expression)')).toHaveValue('\\.noarch\\.rpm$');
    await page.getByLabel('Action', { exact: true }).selectOption('');

    await page.getByLabel('Kind', { exact: true }).selectOption('regex');
    await expect(page.getByLabel('Count pre-releases')).toBeHidden();
    await page.getByLabel('URL', { exact: true }).fill(page_url);
    await page.getByLabel('Pattern', { exact: true }).fill('hello-([0-9.]+)-1\\.noarch');
    await expect(page.getByLabel('Or URLs (one per line)')).toBeHidden();
    await page.getByLabel('Action', { exact: true }).selectOption('download');
    // Release assets need a release source.
    await expect(page.getByLabel('Release assets (regular expression)')).toBeDisabled();
    await page.getByLabel('Or URLs (one per line)').fill(`${page_url}hello-{version}-1.noarch.rpm`);
    await page.getByRole('button', { name: 'Save' }).click();
    await expect(page).toHaveURL(/#\/monitors\/hello$/);
    await expect(page.locator('.head .badge')).toHaveText('not checked yet');
  });

  await test.step('check: version 1.2 is new', async () => {
    await page.getByRole('button', { name: 'Check now' }).click();
    await expect(page.locator('.head .badge')).toHaveText('new version');
    const status = page.locator('dl.kv').first();
    await expect(status).toContainText('1.0');
    await expect(status).toContainText('1.2');
  });

  await test.step('run the action from "needs attention"', async () => {
    await page.getByRole('link', { name: 'Dashboard' }).click();
    const entry = page.locator('.warnings li').filter({ hasText: 'hello 1.2 is available upstream (local has 1.0).' });
    await expect(entry).toBeVisible();
    await entry.getByRole('button', { name: 'Run action' }).click();
    await expect(page.locator('.toasts')).toContainText('upload job');
    await expect(entry).toHaveCount(0);
    // The upload job publishes 1.2. Wait for it through the API, so that a
    // failure tells the job's state and log, and what else was running.
    const jobs = async () => (await page.request.get('/api/v1/jobs?limit=20')).json();
    let job;
    await expect.poll(async () => {
      job = (await jobs()).find((j) => j.requested_by === 'monitor:hello');
      return job ? job.state : 'not queued';
    }, { timeout: 90_000, message: 'upload job of the monitor finishes' }).toMatch(/^(succeeded|warning|failed|cancelled)$/)
      .catch(async (e) => {
        const all = (await jobs()).map((j) => `#${j.id} ${j.kind} ${j.state} by ${j.requested_by}${j.error ? `: ${j.error}` : ''}`);
        throw new Error(`${e.message}\njobs:\n${all.join('\n')}`);
      });
    if (job.state !== 'succeeded') {
      const log = await (await page.request.get(`/api/v1/jobs/${job.id}/log`)).text();
      throw new Error(`upload job #${job.id} ${job.state}: ${job.error}\n${log.slice(-3000)}`);
    }
    // The monitor sees 1.2 in the repository.
    await expect.poll(async () => {
      await page.goto('/ui/#/monitors');
      return page.getByRole('row').filter({ hasText: 'hello' }).getByRole('cell').nth(4).textContent();
    }, { timeout: 30_000 }).toBe('1.2');
    await expect(page.getByRole('row').filter({ hasText: 'hello' }).locator('.badge')).toHaveText('up to date');
  });

  await test.step('acknowledge another entry', async () => {
    // 01-login logged in as root: reported until acknowledged.
    await page.getByRole('link', { name: 'Dashboard' }).click();
    const root = page.locator('.warnings li').filter({ hasText: 'break-glass root login' });
    await expect(root).toBeVisible();
    await root.getByRole('button', { name: 'Acknowledge' }).click();
    await expect(root).toHaveCount(0);
    await page.reload();
    await expect(page.getByRole('heading', { name: 'Dashboard' })).toBeVisible();
    await expect(page.locator('.warnings li').filter({ hasText: 'break-glass root login' })).toHaveCount(0);
  });

  await test.step('edit and delete the monitor', async () => {
    await page.goto('/ui/#/monitors/hello');
    await page.getByRole('link', { name: 'Edit' }).click();
    await expect(page.getByLabel('Pattern', { exact: true })).toHaveValue('hello-([0-9.]+)-1\\.noarch');
    await page.getByLabel(/Report new versions/).uncheck();
    await page.getByRole('button', { name: 'Save' }).click();
    await expect(page).toHaveURL(/#\/monitors\/hello$/);
    await expect(page.getByText('run the action at once')).toBeVisible();
    await page.getByRole('button', { name: 'Delete' }).click();
    await confirm(page, 'Delete');
    await expect(page).toHaveURL(/#\/monitors$/);
    await expect(page.getByText('No monitors yet.')).toBeVisible();
  });
});
