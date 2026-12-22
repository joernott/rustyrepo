import { expect, test } from '@playwright/test';
import { env } from './helpers.js';

// The OpenAPI listener: Swagger UI from this server only, requests to the
// listener itself, the same authentication as the admin listener.
test('the API explorer works without other sites', async ({ page }) => {
  const base = env('RR_UI_OPENAPI');
  const other = [];
  page.on('request', (r) => { if (!r.url().startsWith(base)) other.push(r.url()); });
  await page.goto(`${base}/`);
  await expect(page.locator('.opblock').first()).toBeVisible();
  expect(await page.locator('.opblock').count()).toBeGreaterThan(40);
  // No validator badge (it would send the document to validator.swagger.io).
  await expect(page.locator('.swagger-ui .errors-wrapper, img[src*="validator"]')).toHaveCount(0);

  const status = page.locator('.opblock-get:has(.opblock-summary-path[data-path="/api/v1/status"])');
  const run = async () => {
    await status.getByRole('button', { name: 'Execute' }).click();
    const code = status.locator('.live-responses-table tbody .response-col_status').first();
    await expect(code).toBeVisible();
    return (await code.textContent()).trim();
  };
  await status.locator('.opblock-summary').click();
  await status.getByRole('button', { name: 'Try it out' }).click();
  expect(await run()).toBe('401');
  await expect(status.locator('.request-url pre')).toHaveText(`${base}/api/v1/status`);

  // Logged in (the session cookie of this listener): the same request works.
  const login = await page.request.post(`${base}/api/v1/auth/login`, { data: { username: 'root', password: env('RR_UI_ROOT_PASSWORD') } });
  expect(login.status()).toBe(200);
  expect(await run()).toBe('200');
  expect(other).toEqual([]);

  const r = await page.request.get(`${base}/openapi.json`);
  expect((await r.json()).servers).toEqual([{ url: '/', description: 'this listener' }]);
  expect(r.headers()['content-security-policy']).toContain("script-src 'self'");
  expect((await page.request.get(`${base}/vendor/LICENSE`)).status()).toBe(200);
});
