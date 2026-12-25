import { test as base, expect } from '@playwright/test';

/**
 * Auto-collected console errors / page errors / CSP violations.
 *
 * Every test gets a `consoleErrors` array populated as the page runs;
 * specs assert it's empty (or filter what they expect to ignore) at
 * the relevant point. CSP-related console messages are routed here
 * too so a fresh `'unsafe-inline'`-needing line in a template fails
 * the suite instead of slipping past unnoticed.
 */
export const test = base.extend<{ consoleErrors: string[] }>({
  page: async ({ page }, use) => {
    // Stub Cloudflare Web Analytics so localhost test runs don't phone home or
    // trigger CORS errors against cloudflareinsights.com/cdn-cgi/rum.
    await page.route('**/*cloudflareinsights.com/**', (route) =>
      route.fulfill({ status: 200, contentType: 'application/javascript', body: '' }),
    );
    await use(page);
  },
  consoleErrors: async ({ page }, use) => {
    const errors: string[] = [];
    page.on('pageerror', (e) => errors.push(`pageerror: ${e.message}`));
    page.on('console', (msg) => {
      const text = msg.text();
      const lower = text.toLowerCase();
      if (msg.type() === 'error') errors.push(`console: ${text}`);
      else if (lower.includes('content security policy') || lower.includes('refused to')) {
        errors.push(`csp: ${text}`);
      }
    });
    await use(errors);
  },
});

export { expect };

/**
 * Wait until the Elm app has actually booted.
 *
 * Necessary because the marketing routes are prerendered: their markup is a
 * snapshot of Elm's own output, so every selector you might wait on is already
 * present in the static HTML before the bundle has run. Waiting on markup
 * therefore proves nothing and races the bundle — a click landing in that
 * window gets handled by the browser as a plain link, not by Elm's router.
 *
 * `window.__replybotsBooted` is set by `public/boot.js` after
 * `Elm.Main.init` returns. A JS global can't be captured by a DOM snapshot,
 * which is exactly why it's used instead of an attribute.
 */
export async function waitForBoot(page: import('@playwright/test').Page) {
  await page.waitForFunction(
    () => (window as unknown as { __replybotsBooted?: boolean }).__replybotsBooted === true,
  );
}

/**
 * Sign in via `POST /auth/dev-login` (active when `DEV_MODE=1`).
 * Stores the `HttpOnly` session cookie in `request`'s cookie jar.
 */
export async function devLogin(
  request: import('@playwright/test').APIRequestContext,
  email = `test-${Date.now()}@local.test`,
): Promise<string> {
  const resp = await request.post('/auth/dev-login', {
    data: { email },
    maxRedirects: 0,
  });
  expect(resp.status(), 'dev-login should redirect with session cookie').toBe(302);
  return email;
}
