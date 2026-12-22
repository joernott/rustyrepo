import { test, expect } from '@playwright/test';
import { confirm, env, finishedJob, ldapLogin, startAndOpenJob, users } from './helpers.js';

// The daily work of an admin, in order: keys, remotes, repositories, syncs,
// snapshot differences, promotion, uploads, access and the audit log.
test('admin operations', async ({ page, request }) => {
  const upstream = env('RR_UI_UPSTREAM');
  await ldapLogin(page, users.admin);

  await test.step('generate a signing key', async () => {
    await page.getByRole('link', { name: 'Signing keys' }).click();
    await page.getByLabel('Name', { exact: true }).fill('repo');
    await page.getByLabel('User id').fill('UI Test <ui@example.invalid>');
    // RSA 4096 is the default; Ed25519 is much faster to generate in a debug build.
    await expect(page.getByLabel('Algorithm')).toHaveValue('rsa4096');
    await page.getByLabel('Algorithm').selectOption('ed25519');
    await page.getByRole('button', { name: 'Generate' }).click();
    const row = page.getByRole('row').filter({ hasText: 'repo' });
    await expect(row).toBeVisible();
    await expect(row.getByRole('link', { name: 'Public key' })).toHaveAttribute('href', '/api/v1/keys/repo');
  });

  await test.step('import an existing, passphrase-protected key', async () => {
    const dir = `${env('RR_UI_FIXTURES')}/keys`;
    // Not a secret key: refused in the browser.
    await page.getByLabel('Key file').setInputFiles(`${dir}/subkey-protected.pub.asc`);
    await expect(page.getByText('not an ASCII-armored secret key')).toBeVisible();
    await page.getByLabel('Key file').setInputFiles(`${dir}/subkey-protected.sec.asc`);
    await expect(page.getByLabel('Key name')).toHaveValue('subkey-protected.sec');
    await page.getByLabel('Key name').fill('theirs');
    // Without the passphrase the server refuses and says why.
    await page.getByRole('button', { name: 'Import' }).click();
    await expect(page.getByText('protected by a passphrase')).toBeVisible();
    await page.getByLabel('Passphrase').fill('fixture-passphrase');
    await page.getByRole('button', { name: 'Import' }).click();
    const row = page.getByRole('row').filter({ hasText: 'theirs' });
    await expect(row).toContainText(/A594F6943F7D154D0F27FAB6AB77302D93D7F683/i);
    await expect(page.getByLabel('Secret key (ASCII-armored)')).toHaveValue('');
  });

  await test.step('create a remote and test the connection', async () => {
    await page.getByRole('link', { name: 'Remotes' }).click();
    await page.getByRole('link', { name: 'New remote' }).click();
    await page.getByLabel('Name', { exact: true }).fill('fixtures');
    await page.getByLabel('URL', { exact: true }).fill(`file://${upstream}/v1/`);
    await page.getByLabel('signature keys').fill(env('RR_UI_GPG_KEY'));
    await page.getByRole('button', { name: 'Dry run' }).click();
    await expect(page.getByText('Dry run, nothing was saved. The settings are valid; saving would do this: create remote fixtures.')).toBeVisible();
    await expect(page.locator('details.dry-run pre')).toContainText('name: fixtures');
    await page.getByRole('button', { name: 'Save' }).click();
    await expect(page).toHaveURL(/#\/remotes\/fixtures$/);
    await page.getByRole('button', { name: 'Test connection' }).click();
    await expect(page.getByText('Connection works')).toBeVisible();
    await expect(page.getByText(/verified, key [0-9A-F]{40}/)).toBeVisible();
    await expect(page.getByText('No inaccessible packages.')).toBeVisible();
  });

  await test.step('create a repository with two publications', async () => {
    await page.getByRole('link', { name: 'Repositories' }).click();
    await page.getByRole('link', { name: 'New repository' }).click();
    await page.getByLabel('Name', { exact: true }).fill('el9');
    // Without a remote only "hosted" fits; with one, the strategies that sync.
    await expect(page.getByLabel('Strategy', { exact: true }).locator('option')).toHaveText([/^hosted/]);
    await page.getByLabel('Packages come from').selectOption('fixtures');
    await expect(page.getByLabel('Strategy', { exact: true }).locator('option')).toHaveText([/^mirror/, /^prune/, /^rebuild/]);
    await expect(page.getByLabel('Type', { exact: true })).toBeDisabled();
    await expect(page.getByLabel('Architectures')).toBeHidden();
    await page.getByLabel('Strategy', { exact: true }).selectOption('prune');
    // Architectures: suggestions of the type, or anything typed.
    await page.getByLabel('Architectures').fill('x86_64');
    await page.getByLabel('Architectures').fill('loongarch64');
    await page.getByLabel('Architectures').press('Enter');
    await expect(page.locator('.chip')).toHaveText(['x86_64×', 'loongarch64×']);
    await page.getByLabel('Strategy', { exact: true }).selectOption('mirror');
    await page.getByLabel('publication path').fill('el9/os');
    await page.getByRole('button', { name: 'Add publication' }).click();
    await page.getByLabel('publication path').nth(1).fill('el9/prod');
    await page.getByLabel('follow latest').nth(1).uncheck();
    await page.getByRole('button', { name: 'Save' }).click();
    await expect(page).toHaveURL(/#\/repositories\/el9$/);
    await expect(page.getByRole('cell', { name: 'el9/prod' })).toBeVisible();
    // The headline carries the way back and the logo guessed from the name.
    await expect(page.getByRole('heading', { name: /^Repositories \/ .*el9$/ })).toBeVisible();
    await expect(page.locator('h1 img.os')).toHaveAttribute('src', 'assets/os/redhat.svg');
    await page.getByRole('heading').getByRole('link', { name: 'Repositories' }).click();
    await expect(page.locator('td img.os')).toHaveCount(1);
    await page.getByRole('link', { name: 'el9' }).click();
  });

  await test.step('sync and follow the job log', async () => {
    expect(await startAndOpenJob(page, page.getByRole('button', { name: 'Sync now' }))).toBe('succeeded');
    await expect(page.locator('#job-log')).toContainText('published');
  });

  await test.step('point the remote at a newer upstream and sync again', async () => {
    await page.goto('/ui/#/remotes/fixtures/edit');
    await page.getByLabel('URL', { exact: true }).fill(`file://${upstream}/v2/`);
    await page.getByRole('button', { name: 'Save' }).click();
    await expect(page).toHaveURL(/#\/remotes\/fixtures$/);
    await page.goto('/ui/#/repositories/el9');
    expect(await startAndOpenJob(page, page.getByRole('button', { name: 'Sync now' }))).toBe('succeeded');
  });

  await test.step('compare the two snapshots', async () => {
    await page.goto('/ui/#/repositories/el9?tab=snapshots');
    await page.getByRole('button', { name: 'Show differences' }).click();
    await expect(page.getByRole('heading', { name: /^Changes since snapshot #\d+$/ })).toBeVisible();
    const updated = page.getByRole('heading', { name: 'Updated' }).locator('xpath=following-sibling::*[1]');
    await expect(updated.getByRole('cell', { name: 'hello', exact: true })).toBeVisible();
    await expect(updated.getByRole('cell', { name: 'secret-tool', exact: true })).toBeVisible();
  });

  await test.step('check dependencies', async () => {
    await page.goto('/ui/#/repositories/el9?tab=deps');
    await page.getByRole('button', { name: 'Check dependencies' }).click();
    await expect(page.getByText(/checked \d+ packages?\. Every dependency is satisfied\./)).toBeVisible();
  });

  await test.step('promote the first snapshot to the pinned publication', async () => {
    await page.getByRole('link', { name: 'Publications' }).click();
    const row = page.getByRole('row').filter({ hasText: 'el9/prod' });
    await expect(row.getByText('pinned')).toBeVisible();
    const sel = row.getByLabel('snapshot for el9/prod');
    await sel.focus();
    await expect(sel.locator('option')).toHaveCount(3);
    const first = await sel.locator('option').last().getAttribute('value');
    await sel.selectOption(first);
    await row.getByRole('button', { name: 'Promote' }).click();
    await expect(page.getByText(`el9/prod now serves snapshot #${first}.`)).toBeVisible();
    await expect(page.getByRole('row').filter({ hasText: 'el9/prod' }).getByRole('link', { name: `#${first}` })).toBeVisible();
    const content = await request.get(`${env('RR_UI_CONTENT')}/el9/prod/repodata/repomd.xml`);
    expect(content.status()).toBe(200);
  });

  await test.step('upload packages to a rebuild repository and remove one', async () => {
    await page.goto('/ui/#/repositories/new');
    await page.getByLabel('Name', { exact: true }).fill('local');
    // The example path follows the type.
    await page.getByLabel('Type', { exact: true }).selectOption('deb');
    await expect(page.getByLabel('publication path')).toHaveAttribute('placeholder', 'debian/trixie');
    await page.getByLabel('Type', { exact: true }).selectOption('rpm');
    await expect(page.getByLabel('publication path')).toHaveAttribute('placeholder', 'el9/os/x86_64');
    await expect(page.getByLabel('Strategy', { exact: true })).toHaveValue('hosted');
    await expect(page.getByLabel('Schedule (cron)')).toBeHidden();
    await page.getByLabel('Signing key').selectOption('repo');
    await page.getByLabel('publication path').fill('local');
    await page.getByRole('button', { name: 'Save' }).click();
    await expect(page).toHaveURL(/#\/repositories\/local$/);
    await page.getByRole('link', { name: 'Uploads' }).click();
    const pkgs = `${env('RR_UI_FIXTURES')}/rpm/v1/Packages`;
    await page.locator('#upload-files').setInputFiles([`${pkgs}/hello-1.0-1.noarch.rpm`, `${pkgs}/world-2.0-1.noarch.rpm`]);
    expect(await finishedJob(page)).toBe('succeeded');
    await page.goto('/ui/#/repositories/local?tab=uploads');
    await expect(page.getByRole('row')).toHaveCount(3);
    await page.getByLabel(/select .*world/).check();
    await page.getByRole('button', { name: 'Remove selected' }).click();
    await confirm(page, 'Remove');
    expect(await finishedJob(page)).toBe('succeeded');
    await page.goto('/ui/#/repositories/local?tab=uploads');
    await expect(page.getByRole('row')).toHaveCount(2);
  });

  await test.step('service token, content user and sessions', async () => {
    await page.getByRole('link', { name: 'Access' }).click();
    const service = page.locator('section').filter({ has: page.getByRole('heading', { name: 'Service accounts' }) });
    await service.getByLabel('Name', { exact: true }).fill('ci');
    await service.getByLabel('Role').selectOption('operator');
    await service.getByLabel('Limit to repositories').fill('el9');
    await service.getByRole('button', { name: 'Create token' }).click();
    const secret = page.getByRole('dialog').getByLabel('secret');
    await expect(secret).toHaveValue(/^rr_[0-9a-f]{64}$/);
    const token = await secret.inputValue();
    await page.getByRole('button', { name: 'Done' }).click();
    // The new token works with its scope.
    const ok = await request.get('/api/v1/repositories/el9', { headers: { authorization: `Bearer ${token}` } });
    expect(ok.status()).toBe(200);
    const other = await request.get('/api/v1/repositories/local', { headers: { authorization: `Bearer ${token}` } });
    expect(other.status()).toBe(403);
    const row = page.getByRole('row').filter({ hasText: 'ci' }).filter({ hasText: 'operator' });
    await row.getByRole('button', { name: 'Revoke' }).click();
    await confirm(page, 'Revoke');
    await expect(row).toHaveCount(0);
    expect((await request.get('/api/v1/repositories/el9', { headers: { authorization: `Bearer ${token}` } })).status()).toBe(401);

    await page.getByLabel('User', { exact: true }).fill('pkgclient');
    await page.getByLabel('Password (min. 8)').fill('client-password');
    await page.getByRole('button', { name: 'Set password' }).click();
    await expect(page.getByRole('cell', { name: 'pkgclient' })).toBeVisible();
    await expect(page.getByRole('cell', { name: 'ldap:alice' }).first()).toBeVisible();
  });

  await test.step('audit log', async () => {
    await page.getByRole('link', { name: 'Audit log' }).click();
    await page.getByLabel('action').fill('token.');
    await page.getByRole('button', { name: 'Filter' }).click();
    await expect(page.getByRole('cell', { name: 'token.create' })).toBeVisible();
    await expect(page.getByRole('cell', { name: 'token.delete' })).toBeVisible();
    await expect(page.getByRole('cell', { name: 'publish', exact: true })).toHaveCount(0);
  });

  await test.step('dashboard', async () => {
    await page.getByRole('link', { name: 'Dashboard' }).click();
    for (const name of ['el9', 'local']) {
      await expect(page.getByRole('row').filter({ has: page.getByRole('link', { name, exact: true }) }).first().getByText('succeeded')).toBeVisible();
    }
    await expect(page.getByText('Disk free')).toBeVisible();
  });

  await test.step('storage: usage, verification and a garbage collection dry run', async () => {
    await page.getByRole('link', { name: 'Storage' }).click();
    const el9 = page.getByRole('row').filter({ has: page.getByRole('link', { name: 'el9', exact: true }) });
    await expect(el9.getByRole('cell').nth(1)).toHaveText(/^[1-9]\d*$/);
    await expect(page.getByText('Unreferenced', { exact: true })).toBeVisible();
    expect(await startAndOpenJob(page, page.getByRole('button', { name: 'Verify pool' }))).toBe('succeeded');
    await expect(page.getByText('"missing": []')).toBeAttached();
    await page.goto('/ui/#/storage');
    expect(await startAndOpenJob(page, page.getByRole('button', { name: 'Dry run' }))).toBe('succeeded');
    await expect(page.getByText('"trees_removed"')).toBeAttached();
  });
});
