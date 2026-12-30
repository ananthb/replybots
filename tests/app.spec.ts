import { test, expect, waitForBoot, devLogin } from './_helpers/fixtures';
import { checkTapTargets } from './_helpers/layout';

/**
 * The Elm app: does it boot, route, run the demo, and drive the wizard & dashboard.
 *
 * Every assertion here waits on rendered content rather than a timeout,
 * because with a single-page app "the HTML came back" says nothing — the
 * shell is the same four hundred bytes on every route. If the bundle fails
 * to load or a decoder rejects the API's shape, the page stays empty and
 * these fail, which is the point.
 *
 * `consoleErrors` matters more than usual here: Elm reports a decoder
 * mismatch to the console, so a drifted API contract shows up as a console
 * error rather than a visibly broken page.
 */

const app = (page: import('@playwright/test').Page) => page.locator('main.site-main');

test.describe('shell', () => {
  test('/ serves the shell and Elm mounts into it', async ({ page, consoleErrors }) => {
    await page.goto('/');
    await expect(app(page).locator('.landing')).toBeVisible();
    await expect(page.locator('.site-header .brand')).toBeVisible();
    expect(consoleErrors, consoleErrors.join('\n')).toEqual([]);
  });

  test('boot.js sets data-theme automatically from prefers-color-scheme', async ({ page }) => {
    await page.emulateMedia({ colorScheme: 'dark' });
    await page.goto('/');
    await waitForBoot(page);
    await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');

    await page.emulateMedia({ colorScheme: 'light' });
    await page.goto('/');
    await waitForBoot(page);
    await expect(page.locator('html')).toHaveAttribute('data-theme', 'light');
  });

  test('the shell carries no body copy of its own', async ({ request }) => {
    const body = await (await request.get('/wizard')).text();
    expect(body).toContain('/app.js');
    expect(body).toContain('/boot.js');
    expect(body).toMatch(/<body>\s*<\/body>/);
  });

  test('an unknown path gets the shell under a 404', async ({ page, request }) => {
    const resp = await request.get('/no-such-page');
    expect(resp.status()).toBe(404);

    await page.goto('/no-such-page');
    await expect(app(page).getByText('Nothing here')).toBeVisible();
  });

  test('static assets are served outside the worker', async ({ request }) => {
    const js = await request.get('/app.js');
    expect(js.status()).toBe(200);
    expect(js.headers()['content-type']).toContain('javascript');

    const boot = await request.get('/boot.js');
    expect(boot.status()).toBe(200);
  });

  test('every asset the shell loads carries an integrity hash', async ({ request }) => {
    const shell = await (await request.get('/wizard')).text();

    const tags = [
      ...shell.matchAll(/<link rel="stylesheet"[^>]*>/g),
      // Only same-origin scripts carry SRI hashes; third-party beacons like
      // static.cloudflareinsights.com/beacon.min.js are unversioned upstream.
      ...shell.matchAll(/<script[^>]*src="\/[^"]*"[^>]*>/g),
    ].map((m) => m[0]);

    expect(tags.length, 'shell should reference assets').toBeGreaterThan(0);
    for (const tag of tags) {
      expect(tag, `missing integrity: ${tag}`).toMatch(/\bintegrity="sha384-[A-Za-z0-9+/=]+"/);
      expect(tag, `missing crossorigin: ${tag}`).toMatch(/\bcrossorigin="anonymous"/);
    }
  });

  test('the integrity hashes match what is served', async ({ page }) => {
    const errors: string[] = [];
    page.on('console', (m) => {
      if (m.type() === 'error') errors.push(m.text());
    });

    await page.goto('/wizard');
    await waitForBoot(page);

    const integrityFailures = errors.filter((e) =>
      /integrity|Failed to find a valid digest/i.test(e),
    );
    expect(integrityFailures, integrityFailures.join('\n')).toEqual([]);
  });

  test('every stylesheet the shell references actually loads', async ({ page, request }) => {
    const shell = await (await request.get('/wizard')).text();
    const hrefs = [...shell.matchAll(/<link rel="stylesheet" href="([^"]+)"/g)].map((m) => m[1]);
    expect(hrefs.length, 'shell should reference stylesheets').toBeGreaterThan(0);

    for (const href of hrefs) {
      const resp = await request.get(href);
      expect(resp.status(), `${href} should load`).toBe(200);
      expect(resp.headers()['content-type'], `${href} should be CSS`).toContain('css');
    }

    await page.goto('/');
    await page.locator('main.site-main').waitFor();
    const accepted = await page.evaluate(
      () =>
        Array.from(document.styleSheets).filter((s) => {
          try {
            return s.href !== null && s.cssRules.length >= 0;
          } catch {
            return false;
          }
        }).length,
    );
    expect(accepted, 'every referenced stylesheet should be applied').toBe(hrefs.length);
  });
});

test.describe('prerendered pages', () => {
  const STATIC = ['/', '/demo', '/terms', '/privacy'];

  for (const path of STATIC) {
    test(`${path} carries its copy without JavaScript`, async ({ request }) => {
      const body = await (await request.get(path)).text();
      expect(body).toContain('site-main');
      expect(body.length, `${path} looks like an empty shell`).toBeGreaterThan(2000);
    });

    test(`${path} comes alive when scripts do run`, async ({ page }) => {
      await page.goto(path);
      await waitForBoot(page);
    });
  }

  test('a prerendered page still navigates as a SPA', async ({ page }) => {
    await page.goto('/terms');
    await waitForBoot(page);
    await page.evaluate(() => {
      (window as unknown as { __stillHere: boolean }).__stillHere = true;
    });

    await page.locator('.footer-links a[href="/demo"]').click();
    await expect(page.locator('main.site-main').getByRole('heading', { level: 1 })).toHaveText(
      /Live demo/,
    );

    const stillHere = await page.evaluate(
      () => (window as unknown as { __stillHere?: boolean }).__stillHere === true,
    );
    expect(stillHere, 'navigating away from a prerendered page reloaded the document').toBe(true);
  });
});

test.describe('routing', () => {
  const routes: Array<[string, string]> = [
    ['/demo', 'Live demo'],
    ['/terms', 'Terms of Service'],
    ['/privacy', 'Privacy Policy'],
    ['/data-deletion', 'Data Deletion'],
  ];

  for (const [path, heading] of routes) {
    test(`${path} renders on a cold load`, async ({ page, consoleErrors }) => {
      await page.goto(path);
      await expect(app(page).getByRole('heading', { name: heading, level: 1 })).toBeVisible();
      expect(consoleErrors, consoleErrors.join('\n')).toEqual([]);
    });
  }

  test('in-app navigation does not reload the page', async ({ page }) => {
    await page.goto('/');
    await waitForBoot(page);
    await page.evaluate(() => {
      (window as unknown as { __stillHere: boolean }).__stillHere = true;
    });

    await page.locator('.footer-links a[href="/demo"]').click();
    await expect(app(page).getByRole('heading', { name: /Live demo/ })).toBeVisible();

    const stillHere = await page.evaluate(
      () => (window as unknown as { __stillHere?: boolean }).__stillHere === true,
    );
    expect(stillHere, 'navigation caused a full page load').toBe(true);
  });

  test('the back button returns to the previous route', async ({ page }) => {
    await page.goto('/');
    await waitForBoot(page);
    await page.locator('.footer-links a[href="/demo"]').click();
    await expect(app(page).getByRole('heading', { name: /Live demo/ })).toBeVisible();
    await page.goBack();
    await expect(app(page).locator('.landing')).toBeVisible();
  });

  test('signed-out visitors are sent to sign in, not into the app', async ({ page }) => {
    await page.goto('/dashboard');
    await expect(app(page).locator('.landing')).toBeVisible();
    await expect(app(page).getByRole('button', { name: 'Sign in' }).first()).toBeVisible();
  });
});

test.describe('pricing', () => {
  test('the rate comes from the API, not hardcoded copy', async ({ page }) => {
    const bootstrap = await page.request.get('/api/bootstrap');
    const { pricing } = await bootstrap.json();

    await page.goto('/#pricing');
    await expect(app(page).locator('#pricing')).toBeVisible();

    for (const rate of pricing.currencies) {
      await expect(app(page).locator('#pricing').getByRole('heading', { name: rate.code })).toBeVisible();
    }
  });

  test('Indian amounts use lakh grouping', async ({ page }) => {
    await page.goto('/#pricing');
    const body = await app(page).textContent();
    expect(body).not.toMatch(/₹1,000,000/);
  });
});

test.describe('demo chat', () => {
  test('renders shared BotEditor with zero WhatsApp copy and no visible timer', async ({
    page,
    consoleErrors,
  }) => {
    const boot = await (await page.request.get('/api/bootstrap')).json();
    test.skip(!boot.demo.enabled || boot.demo.personas.length === 0, 'demo is disabled');

    await page.goto('/demo');
    const demoPage = page.locator('.page-demo');
    await expect(demoPage).toBeVisible();
    await expect(demoPage).not.toContainText(/whatsapp/i);
    await expect(demoPage).not.toContainText(/turns|idle|Demo resets in/i);

    const firstPersona = page.locator('.persona-btn').first();
    await expect(firstPersona).toBeVisible();
    await expect(firstPersona).toHaveClass(/is-active/);
    await expect(page.locator('#demo-business-name')).toBeVisible();
    await expect(page.locator('#demo-bot-prompt')).toBeVisible();
    await expect(page.getByRole('button', { name: 'Rule-matched reply' })).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'AI reply' })).toHaveCount(0);

    // Add a static rule, verify its inputs appear, then remove it.
    const initialRules = await page.locator('.rule-card').count();
    await page.getByRole('button', { name: '+ Add static rule' }).click();
    await expect(page.locator('.rule-card')).toHaveCount(initialRules + 1);
    await page.locator(`#demo-rule-${initialRules}-match`).fill('Customer asks for hours');
    await page.locator(`#demo-rule-${initialRules}-reply`).fill('Open 9am to 6pm.');
    await page.locator('.rule-card').last().getByRole('button', { name: 'Remove' }).click();
    await expect(page.locator('.rule-card')).toHaveCount(initialRules);

    // Scrolling to the bottom keeps .demo-dock (or .demo-launcher) above .site-footer.
    await page.evaluate(() => window.scrollTo(0, document.body.scrollHeight));
    const dockZ = await page.locator('.demo-dock').evaluate((el) => getComputedStyle(el).zIndex);
    const footerZ = await page.locator('.site-footer').evaluate((el) => getComputedStyle(el).zIndex);
    expect(Number(dockZ)).toBeGreaterThan(Number(footerZ));

    expect(consoleErrors, consoleErrors.join('\n')).toEqual([]);
  });

  test('a visitor can chat in the floating customer widget', async ({ page, consoleErrors }) => {
    const boot = await (await page.request.get('/api/bootstrap')).json();
    test.skip(!boot.demo.enabled || boot.demo.personas.length === 0, 'demo is disabled');

    await page.goto('/demo');
    await page.locator('.persona-btn').first().waitFor();

    // On mobile (< 960px), open the drawer via the launcher button first.
    const launcher = page.locator('.demo-launcher');
    if (await launcher.isVisible()) {
      await launcher.click();
    }

    await expect(page.locator('.demo-widget')).toBeVisible();
    await expect(page.locator('.demo-widget-kicker')).toHaveText(
      "Chat as if you're the customer",
    );
    await expect(page.locator('.demo-transcript .bubble-assistant')).toHaveCount(0);
    await expect(page.locator('.demo-transcript .demo-empty')).toBeVisible();

    await page.locator('#demo-input').fill('What time do you open?');
    await page.locator('.demo-composer button[type="submit"]').click();

    await expect(page.locator('.demo-transcript .bubble-user')).toHaveText(
      'What time do you open?',
    );
    await expect(page.locator('.demo-transcript .bubble-assistant').first()).toBeVisible({
      timeout: 30_000,
    });
    expect(consoleErrors, consoleErrors.join('\n')).toEqual([]);
  });

  test('send is refused while empty', async ({ page }) => {
    const boot = await (await page.request.get('/api/bootstrap')).json();
    test.skip(!boot.demo.enabled || boot.demo.personas.length === 0, 'demo is disabled');

    await page.goto('/demo');
    await page.locator('.persona-btn').first().waitFor();
    const launcher = page.locator('.demo-launcher');
    if (await launcher.isVisible()) {
      await launcher.click();
    }
    await expect(page.locator('.demo-composer button[type="submit"]')).toBeDisabled();
  });

  test('landing page keeps marketing sections', async ({ page }) => {
    await page.goto('/');
    await expect(page.locator('#how-it-works')).toBeVisible();
    await expect(page.locator('#features')).toBeVisible();
    await expect(page.locator('#pricing')).toBeVisible();
  });
});

test.describe('authenticated wizard and dashboard', () => {
  test('3-step wizard renders basics -> channels -> back to basics', async ({
    page,
    consoleErrors,
  }) => {
    await devLogin(page.request, `wizard-ui-${Date.now()}@local.test`);

    await page.goto('/wizard');
    await expect(app(page).locator('.wizard-progress li')).toHaveCount(3);
    await expect(app(page).getByRole('heading', { name: 'Tell us about your business' })).toBeVisible();

    await page.locator('#name').fill('Nutmeg & Crumb');
    await expect(page.locator('#phone')).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Individual' })).toBeVisible();
    await page.getByRole('button', { name: 'Sole proprietorship' }).click();
    await page.getByRole('button', { name: 'Continue' }).click();

    await expect(
      app(page).getByRole('heading', { name: 'Connect your WhatsApp Business number' }),
    ).toBeVisible();
    await expect(app(page).getByRole('button', { name: 'Connect with Meta' })).toBeVisible();

    await page.getByRole('button', { name: 'Back' }).click();
    await expect(app(page).locator('#name')).toHaveValue('Nutmeg & Crumb');
    expect(consoleErrors, consoleErrors.join('\n')).toEqual([]);
  });

  test('dashboard renders Bots, Credits, and Settings against real API', async ({
    page,
    consoleErrors,
  }) => {
    await devLogin(page.request, `dash-ui-${Date.now()}@local.test`);

    // Allow reaching /dashboard directly in UI tests while keeping all /api/{whatsapp,billing,settings}
    // requests backed by the live local Worker + D1.
    await page.route('**/api/bootstrap', async (route) => {
      const resp = await route.fetch();
      const json = await resp.json();
      if (json.session) {
        json.session.destination = 'dashboard';
        json.session.onboarding_step = null;
      }
      await route.fulfill({ response: resp, json });
    });

    await page.goto('/dashboard');
    await expect(page.locator('.site-header').getByRole('button', { name: 'Sign out' })).toBeVisible();
    await expect(page.locator('.site-header .nav-link')).toHaveCount(0);
    await expect(app(page).locator('.tabs .tab')).toHaveCount(4);
    await expect(app(page).getByRole('heading', { name: 'WhatsApp Business' })).toBeVisible();
    await expect(app(page).getByRole('button', { name: 'Connect WhatsApp number' })).toBeVisible();

    // Conversations tab (empty state)
    await app(page).locator('.tabs a', { hasText: 'Conversations' }).click();
    await expect(app(page).getByRole('heading', { name: 'No conversations yet' })).toBeVisible();

    // Credits tab
    await app(page).locator('.tabs a', { hasText: 'Credits' }).click();
    await expect(app(page).getByRole('heading', { name: 'Balance' })).toBeVisible();
    await expect(app(page).getByRole('heading', { name: 'Buy credits' })).toBeVisible();
    await expect(app(page).locator('.balance')).toHaveText('0 credits');
    await expect(app(page).locator('.credit-input')).toBeVisible();

    // Settings tab: master toggle, Start all / Stop all, and individual channels persist to Worker
    await app(page).locator('.tabs a', { hasText: 'Settings' }).click();
    await expect(app(page).getByRole('heading', { name: 'Conversation timing' })).toBeVisible();
    await expect(app(page).locator('#handoff_cooldown_mins')).toHaveCount(0);
    const masterCheckbox = app(page).locator('#notifications_enabled');
    const handoffCheckbox = app(page).locator('#handoff_email');
    const waCheckbox = app(page).locator('#handoff_whatsapp');
    const webPushCheckbox = app(page).locator('#handoff_web_push');

    await expect(masterCheckbox).toBeChecked();
    await expect(handoffCheckbox).toBeChecked();
    await expect(waCheckbox).toBeChecked();
    await expect(webPushCheckbox).toBeChecked();

    await app(page).getByRole('button', { name: 'Stop all' }).click();
    await expect(masterCheckbox).not.toBeChecked();
    await expect(handoffCheckbox).not.toBeChecked();
    await expect(waCheckbox).not.toBeChecked();
    await expect(webPushCheckbox).not.toBeChecked();
    await expect(app(page).getByText(/All notifications .* are paused/)).toBeVisible();

    await app(page).getByRole('button', { name: 'Start all' }).click();
    await expect(masterCheckbox).toBeChecked();
    await expect(handoffCheckbox).toBeChecked();
    await expect(waCheckbox).toBeChecked();
    await expect(webPushCheckbox).toBeChecked();

    await handoffCheckbox.uncheck();
    await webPushCheckbox.uncheck();
    await expect(app(page).locator('#whatsapp_phones')).toHaveCount(0);
    await app(page).getByRole('button', { name: 'Save notifications' }).click();
    await expect(app(page).locator('.banner.success')).toContainText('Saved.');

    await page.reload();
    await expect(app(page).locator('#notifications_enabled')).toBeChecked();
    await expect(app(page).locator('#handoff_email')).not.toBeChecked();
    await expect(app(page).locator('#handoff_whatsapp')).toBeChecked();
    await expect(app(page).locator('#handoff_web_push')).not.toBeChecked();
    await expect(app(page).locator('#whatsapp_phones')).toHaveCount(0);
    expect(consoleErrors, consoleErrors.join('\n')).toEqual([]);
  });

  test('email notifications toggle stays disabled until a valid email address is entered', async ({
    page,
    consoleErrors,
  }) => {
    const unique = Date.now();
    await devLogin(page.request, `dash-email-guard-${unique}@local.test`);

    await page.route('**/api/bootstrap', async (route) => {
      const resp = await route.fetch();
      const json = await resp.json();
      if (json.session) {
        json.session.destination = 'dashboard';
        json.session.onboarding_step = null;
      }
      await route.fulfill({ response: resp, json });
    });

    await page.goto('/dashboard');
    await app(page).locator('.tabs a', { hasText: 'Settings' }).click();

    const emailInput = app(page).locator('#notification_email_0');
    const handoffEmail = app(page).locator('#handoff_email');
    const hint = app(page).getByText(
      'Add an email address to enable email notifications.',
    );

    await expect(emailInput).toHaveAttribute('type', 'email');
    await expect(handoffEmail).toBeEnabled();
    await expect(handoffEmail).toBeChecked();
    await expect(hint).toHaveCount(0);

    // Invalid email text automatically turns Email off and disables the toggle.
    await emailInput.fill('not-an-email');
    await expect(handoffEmail).not.toBeChecked();
    await expect(handoffEmail).toBeDisabled();
    await expect(hint).toBeVisible();

    // Additional email inputs also use type="email", and adding a valid email enables the toggle.
    await app(page).getByRole('button', { name: '+ Add email' }).click();
    const secondEmailInput = app(page).locator('#notification_email_1');
    await expect(secondEmailInput).toHaveAttribute('type', 'email');
    await secondEmailInput.fill('ops@example.com');
    await expect(handoffEmail).toBeEnabled();
    await expect(hint).toHaveCount(0);

    await app(page)
      .locator('.email-row')
      .nth(1)
      .getByRole('button', { name: 'Remove' })
      .click();
    await expect(handoffEmail).toBeDisabled();
    await expect(hint).toBeVisible();

    // Clearing the email input keeps Email off and disabled.
    await emailInput.fill('');
    await expect(handoffEmail).not.toBeChecked();
    await expect(handoffEmail).toBeDisabled();
    await expect(hint).toBeVisible();
    await expect(emailInput).toBeEditable();

    // Start all turns on WhatsApp and Web push, while Email remains off with no valid address.
    await app(page).getByRole('button', { name: 'Start all' }).click();
    await expect(app(page).locator('#notifications_enabled')).toBeChecked();
    await expect(app(page).locator('#handoff_whatsapp')).toBeChecked();
    await expect(app(page).locator('#handoff_web_push')).toBeChecked();
    await expect(handoffEmail).not.toBeChecked();
    await expect(handoffEmail).toBeDisabled();

    await app(page).getByRole('button', { name: 'Save notifications' }).click();
    await expect(app(page).locator('.banner.success')).toContainText('Saved.');

    await page.reload();
    await expect(app(page).locator('#handoff_email')).not.toBeChecked();
    await expect(app(page).locator('#handoff_email')).toBeDisabled();
    await expect(hint).toBeVisible();

    // Entering a valid email enables the toggle so the user can turn Email notifications on.
    const nextEmail = `alerts-${unique}@local.test`;
    await app(page).locator('#notification_email_0').fill(nextEmail);
    await expect(hint).toHaveCount(0);
    await expect(app(page).locator('#handoff_email')).toBeEnabled();
    await app(page).locator('#handoff_email').check();
    await expect(app(page).locator('#handoff_email')).toBeChecked();

    await app(page).getByRole('button', { name: 'Save notifications' }).click();
    await expect(app(page).locator('.banner.success')).toContainText('Saved.');

    await page.reload();
    await expect(app(page).locator('#notification_email_0')).toHaveValue(nextEmail);
    await expect(app(page).locator('#handoff_email')).toBeEnabled();
    await expect(app(page).locator('#handoff_email')).toBeChecked();
    expect(consoleErrors, consoleErrors.join('\n')).toEqual([]);
  });

  test('dashboard bot card shows single next-action UI based on phone_status', async ({
    page,
    consoleErrors,
  }) => {
    await devLogin(page.request, `dash-status-${Date.now()}@local.test`);

    await page.route('**/api/bootstrap', async (route) => {
      const resp = await route.fetch();
      const json = await resp.json();
      if (json.session) {
        json.session.destination = 'dashboard';
        json.session.onboarding_step = null;
      }
      await route.fulfill({ response: resp, json });
    });

    let accounts = [
      {
        id: 'wa-conn',
        name: 'Connected Bot',
        phone_number: '+91 98200 11111',
        phone_number_id: 'pn-conn',
        waba_id: 'waba-1',
        phone_status: 'connected',
        reply: { enabled: true, bot_prompt: 'Hello!', rules: [], wait_seconds: 0 },
        canned_safety_status: 'approved',
        created_at: '2026-11-28T00:00:00Z',
      },
      {
        id: 'wa-act',
        name: 'Activation Bot',
        phone_number: '+91 98200 22222',
        phone_number_id: 'pn-act',
        waba_id: 'waba-1',
        phone_status: 'needs_activation',
        reply: { enabled: true, bot_prompt: 'Hello!', rules: [], wait_seconds: 0 },
        canned_safety_status: 'approved',
        created_at: '2026-11-28T00:00:00Z',
      },
      {
        id: 'wa-ver',
        name: 'Verification Bot',
        phone_number: '+91 98200 33333',
        phone_number_id: 'pn-ver',
        waba_id: 'waba-1',
        phone_status: 'needs_verification',
        reply: { enabled: true, bot_prompt: 'Hello!', rules: [], wait_seconds: 0 },
        canned_safety_status: 'approved',
        created_at: '2026-11-28T00:00:00Z',
      },
    ];

    await page.route('**/api/whatsapp', async (route) => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ accounts, signup: null, bot_presets: [] }),
      });
    });
    await page.route('**/api/whatsapp/wa-act/register', async (route) => {
      accounts = accounts.map((a) =>
        a.id === 'wa-act' ? { ...a, phone_status: 'connected' } : a,
      );
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ ok: true }),
      });
    });
    await page.route('**/api/whatsapp/wa-ver/request-code', async (route) => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ ok: true }),
      });
    });
    await page.route('**/api/whatsapp/wa-ver/verify-code', async (route) => {
      accounts = accounts.map((a) =>
        a.id === 'wa-ver' ? { ...a, phone_status: 'connected' } : a,
      );
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ ok: true }),
      });
    });

    await page.goto('/dashboard');
    await expect(app(page).getByRole('heading', { name: 'Connected Bot' })).toBeVisible();
    await expect(app(page).getByRole('button', { name: 'Verify number' })).toHaveCount(0);

    const connCard = app(page).locator('.card', { hasText: 'Connected Bot' });
    await expect(connCard.getByRole('button', { name: 'Activate number' })).toHaveCount(0);
    await expect(connCard.getByRole('button', { name: 'Send verification code' })).toHaveCount(0);

    const actCard = app(page).locator('.card', { hasText: 'Activation Bot' });
    await expect(
      actCard.getByText('This number is verified with Meta and ready to activate on Cloud API.'),
    ).toBeVisible();
    await actCard.getByRole('button', { name: 'Activate number' }).click();
    await expect(actCard.getByRole('button', { name: 'Activate number' })).toHaveCount(0);

    const verCard = app(page).locator('.card', { hasText: 'Verification Bot' });
    await verCard.getByRole('button', { name: 'Send verification code' }).click();
    await expect(verCard.locator('#verify-code-wa-ver')).toBeVisible();
    await expect(verCard.getByRole('button', { name: 'Call with code instead' })).toBeVisible();
    await verCard.locator('#verify-code-wa-ver').fill('123456');
    await verCard.getByRole('button', { name: 'Verify & activate' }).click();
    await expect(verCard.locator('#verify-code-wa-ver')).toHaveCount(0);
    await expect(verCard.getByRole('button', { name: 'Send verification code' })).toHaveCount(0);

    expect(consoleErrors, consoleErrors.join('\n')).toEqual([]);
  });

  test('dashboard shows per-number stats, deep-linkable edit bot URL, and conversations tab with grouping, badges, pagination, and resolve', async ({
    page,
    consoleErrors,
  }) => {
    await devLogin(page.request, `dash-conversations-${Date.now()}@local.test`);

    await page.addInitScript(() => {
      const fired: Array<{ title: string; body: string; tag: string }> = [];
      (window as unknown as { __firedNotifications: typeof fired }).__firedNotifications = fired;
      (window as unknown as { __permissionPrompts: number }).__permissionPrompts = 0;
      class FakeNotification {
        static permission = 'default';
        static requestPermission() {
          (window as unknown as { __permissionPrompts: number }).__permissionPrompts += 1;
          FakeNotification.permission = 'granted';
          return Promise.resolve('granted');
        }
        constructor(title: string, opts?: { body?: string; tag?: string }) {
          fired.push({ title, body: opts?.body || '', tag: opts?.tag || '' });
        }
        close() {}
      }
      Object.defineProperty(window, 'Notification', {
        configurable: true,
        writable: true,
        value: FakeNotification,
      });
    });

    await page.route('**/api/bootstrap', async (route) => {
      const resp = await route.fetch();
      const json = await resp.json();
      if (json.session) {
        json.session.destination = 'dashboard';
        json.session.onboarding_step = null;
      }
      await route.fulfill({ response: resp, json });
    });

    let accounts = [
      {
        id: 'wa-bakery',
        name: 'Nutmeg Bakery',
        phone_number: '+91 98200 12345',
        phone_number_id: 'pn-bakery',
        waba_id: 'waba-1',
        phone_status: 'connected',
        reply: {
          enabled: true,
          bot_prompt: 'Friendly bakery helper.',
          rules: [],
          wait_seconds: 1.5,
        },
        canned_safety_status: 'approved',
        stats: {
          active_sessions: 3,
          credits_used: 42,
          pending_handovers: 1,
        },
        created_at: '2026-12-01T00:00:00Z',
      },
    ];

    let allConversations: Array<Record<string, unknown>> = [
      {
        id: 'conv-handover-1',
        account_id: 'wa-bakery',
        account_name: 'Nutmeg Bakery',
        display_phone_number: '+91 98200 12345',
        customer_phone: '+91 98200 99999',
        customer_name: 'Asha',
        status: 'handover',
        last_inbound_at: '2026-12-04T15:30:00Z',
        signaled_at: '2026-12-04T15:30:00Z',
        holding_replies_sent: 1,
        reason: 'money_word',
        expired: false,
      },
      {
        id: 'conv-ignored-1',
        account_id: 'wa-bakery',
        account_name: 'Nutmeg Bakery',
        display_phone_number: '+91 98200 12345',
        customer_phone: '+91 98200 88888',
        customer_name: 'Rohan',
        status: 'ignored',
        last_inbound_at: '2026-12-04T15:20:00Z',
        signaled_at: null,
        holding_replies_sent: 0,
        reason: null,
        expired: false,
      },
      {
        id: 'conv-safety-1',
        account_id: 'wa-clinic',
        account_name: 'Lotus Clinic',
        display_phone_number: '+91 98200 54321',
        customer_phone: '+91 98200 77777',
        customer_name: 'Meera',
        status: 'ignored_safety',
        last_inbound_at: '2026-12-04T15:10:00Z',
        signaled_at: null,
        holding_replies_sent: 0,
        reason: null,
        expired: false,
      },
      {
        id: 'conv-active-1',
        account_id: 'wa-clinic',
        account_name: 'Lotus Clinic',
        display_phone_number: '+91 98200 54321',
        customer_phone: '+91 98200 66666',
        customer_name: 'Vikram',
        status: 'active',
        last_inbound_at: '2026-12-04T15:00:00Z',
        signaled_at: null,
        holding_replies_sent: 0,
        reason: null,
        expired: false,
      },
      {
        id: 'conv-expired-1',
        account_id: 'wa-clinic',
        account_name: 'Lotus Clinic',
        display_phone_number: '+91 98200 54321',
        customer_phone: '+91 98200 55555',
        customer_name: 'Old Customer',
        status: null,
        last_inbound_at: '2026-12-01T10:00:00Z',
        signaled_at: null,
        holding_replies_sent: 0,
        reason: null,
        expired: true,
      },
    ];

    // Add 18 extra active conversations so pagination (> 20 items) is exercised.
    for (let i = 1; i <= 18; i++) {
      allConversations.push({
        id: `conv-page-${i}`,
        account_id: 'wa-clinic',
        account_name: 'Lotus Clinic',
        display_phone_number: '+91 98200 54321',
        customer_phone: `+91 98200 100${String(i).padStart(2, '0')}`,
        customer_name: `Customer ${i}`,
        status: 'active',
        last_inbound_at: `2026-12-04T14:${String(60 - i).padStart(2, '0')}:00Z`,
        signaled_at: null,
        holding_replies_sent: 0,
        reason: null,
        expired: false,
      });
    }

    await page.route('**/api/whatsapp', async (route) => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ accounts, signup: null, bot_presets: [] }),
      });
    });
    await page.route('**/api/whatsapp/wa-bakery', async (route) => {
      if (route.request().method() === 'PUT') {
        const body = route.request().postDataJSON();
        accounts = accounts.map((a) =>
          a.id === 'wa-bakery'
            ? {
                ...a,
                reply: {
                  ...a.reply,
                  enabled: body.enabled,
                  bot_prompt: body.bot_prompt,
                  rules: body.rules,
                },
              }
            : a,
        );
        await route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify(accounts[0]),
        });
        return;
      }
      await route.fallback();
    });
    await page.route('**/api/whatsapp/conversations**', async (route) => {
      const url = new URL(route.request().url());
      if (route.request().method() === 'POST' && url.pathname.endsWith('/resolve')) {
        const parts = url.pathname.split('/');
        const targetId = parts[parts.length - 2];
        allConversations = allConversations.filter((c) => c.id !== targetId);
        if (targetId === 'conv-handover-1') {
          accounts = accounts.map((a) => ({
            ...a,
            stats: { ...a.stats, pending_handovers: 0 },
          }));
        }
        await route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify({ ok: true }),
        });
        return;
      }
      const limit = Number(url.searchParams.get('limit') || '20');
      const offset = Number(url.searchParams.get('offset') || '0');
      const includeExpired = url.searchParams.get('include_expired') === 'true';
      const filtered = allConversations.filter((c) => includeExpired || c.status !== null);
      const pendingHandovers = filtered.filter((c) => c.status === 'handover').length;
      const items = filtered.slice(offset, offset + limit);
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          conversations: items,
          total: filtered.length,
          limit,
          offset,
          has_more: offset + items.length < filtered.length,
          pending_handovers: pendingHandovers,
        }),
      });
    });

    // 1. Bots tab renders per-number stats and Conversations badge count, and auto-prompts browser notifications once
    await page.goto('/dashboard');
    await expect(app(page).locator('.tabs a', { hasText: 'Conversations (1)' })).toBeVisible();
    await expect
      .poll(() =>
        page.evaluate(() => ({
          prompts: (window as unknown as { __permissionPrompts: number }).__permissionPrompts,
          flag: window.localStorage.getItem('replybots_notification_prompted'),
        })),
      )
      .toEqual({ prompts: 1, flag: '1' });
    const botCard = app(page).locator('.card', { hasText: 'Nutmeg Bakery' });
    await expect(botCard.locator('.bot-stat', { hasText: 'Active sessions' })).toContainText('3');
    await expect(botCard.locator('.bot-stat', { hasText: 'Credits used' })).toContainText('42');
    const pendingStat = botCard.locator('a.bot-stat-alert', { hasText: 'Pending handovers' });
    await expect(pendingStat).toContainText('1');
    await expect(pendingStat).toHaveAttribute('href', '/dashboard/conversations');

    // 2. Clicking Edit bot navigates to /dashboard/bots/wa-bakery/edit
    await botCard.getByRole('link', { name: 'Edit bot' }).click();
    await expect(page).toHaveURL(/\/dashboard\/bots\/wa-bakery\/edit$/);
    await expect(page.locator('#wa-wa-bakery-bot-prompt')).toHaveValue('Friendly bakery helper.');

    // Cancel returns cleanly to /dashboard
    await page.getByRole('button', { name: 'Cancel' }).click();
    await expect(page).toHaveURL(/\/dashboard$/);
    await expect(page.locator('#wa-wa-bakery-bot-prompt')).toHaveCount(0);

    // 3. Direct cold load to /dashboard/bots/wa-bakery/edit opens edit mode and Save returns to /dashboard
    await page.goto('/dashboard/bots/wa-bakery/edit');
    await expect(page.locator('#wa-wa-bakery-bot-prompt')).toHaveValue('Friendly bakery helper.');
    await page.locator('#wa-wa-bakery-bot-prompt').fill('Updated bakery helper.');
    await page.getByRole('button', { name: 'Save' }).click();
    await expect(page).toHaveURL(/\/dashboard$/);
    await expect(app(page).locator('.banner.success')).toContainText('Saved.');
    await expect(app(page).locator('.bot-card-prompt')).toContainText('Updated bakery helper.');

    // 4. Direct load to unknown bot edit URL shows friendly message
    await page.goto('/dashboard/bots/does-not-exist/edit');
    await expect(app(page).getByRole('heading', { name: 'Bot not found' })).toBeVisible();
    await app(page).getByRole('link', { name: 'Back to bots' }).click();
    await expect(page).toHaveURL(/\/dashboard$/);

    // 5. Conversations tab: after reload with permission still default and already prompted once,
    // no second auto-prompt fires; manual Enable button + Test notification still work.
    await app(page).locator('.tabs a', { hasText: 'Conversations (1)' }).click();
    await expect(page).toHaveURL(/\/dashboard\/conversations$/);
    const repromptCount = await page.evaluate(
      () => (window as unknown as { __permissionPrompts: number }).__permissionPrompts,
    );
    expect(repromptCount).toBe(0);
    await expect(app(page).getByRole('button', { name: 'Enable browser notifications' })).toBeVisible();
    await app(page).getByRole('button', { name: 'Enable browser notifications' }).click();
    await expect(app(page).getByText('Browser notifications on')).toBeVisible();
    await app(page).getByRole('button', { name: 'Test notification' }).click();
    const firedCount = await page.evaluate(
      () => (window as unknown as { __firedNotifications: unknown[] }).__firedNotifications.length,
    );
    expect(firedCount).toBe(1);

    // Grouped by WhatsApp number
    await expect(app(page).locator('.conversation-group-title', { hasText: 'Nutmeg Bakery' })).toBeVisible();
    await expect(app(page).locator('.conversation-group-title', { hasText: 'Lotus Clinic' })).toBeVisible();

    // Status badges
    const handoverCard = app(page).locator('.card', { hasText: 'Asha' });
    await expect(handoverCard).toContainText('+91 98200 99999');
    await expect(handoverCard.locator('.pill')).toHaveText('Handover');
    await expect(handoverCard).toContainText('Pricing / money');
    const waLink = handoverCard.getByRole('link', { name: 'Open in WhatsApp' });
    await expect(waLink).toHaveAttribute('href', 'https://wa.me/919820099999');

    const ignoredCard = app(page).locator('.card', { hasText: 'Rohan' });
    await expect(ignoredCard.locator('.pill')).toHaveText('Ignored');
    await expect(ignoredCard).toContainText('User-initiated');

    const safetyCard = app(page).locator('.card', { hasText: 'Meera' });
    await expect(safetyCard.locator('.pill')).toHaveText('Ignored (safety)');
    await expect(safetyCard).toContainText('Safety violation');
    await expect(safetyCard.getByRole('button', { name: 'Mark safe' })).toBeVisible();

    const activeCard = app(page).locator('.card', { hasText: 'Vikram' });
    await expect(activeCard.locator('.pill')).toHaveText('Active');

    // Expired conversation is hidden by default
    await expect(app(page).locator('.card', { hasText: 'Old Customer' })).toHaveCount(0);

    // Pagination controls (22 active conversations -> Showing 1–20 of 22)
    await expect(app(page).locator('.conversations-pagination-info')).toHaveText('Showing 1–20 of 22');
    await app(page).getByRole('button', { name: 'Next' }).click();
    await expect(app(page).locator('.conversations-pagination-info')).toHaveText('Showing 21–22 of 22');
    await app(page).getByRole('button', { name: 'Previous' }).click();
    await expect(app(page).locator('.conversations-pagination-info')).toHaveText('Showing 1–20 of 22');

    // Show expired checkbox reveals unlabeled expired conversation (no badge)
    await app(page).getByLabel('Show expired').check();
    await app(page).getByRole('button', { name: 'Next' }).click();
    const expiredCard = app(page).locator('.card', { hasText: 'Old Customer' });
    await expect(expiredCard).toBeVisible();
    await expect(expiredCard.locator('.pill')).toHaveCount(0);
    await app(page).getByLabel('Show expired').uncheck();

    // Mark resolved on handover and Reset chat on ignored conversation
    await handoverCard.getByRole('button', { name: 'Mark resolved' }).click();
    await expect(app(page).locator('.card', { hasText: 'Asha' })).toHaveCount(0);
    await expect(app(page).locator('.tabs a', { hasText: /^Conversations$/ })).toBeVisible();

    await app(page).locator('.card', { hasText: 'Rohan' }).getByRole('button', { name: 'Reset chat' }).click();
    await expect(app(page).locator('.card', { hasText: 'Rohan' })).toHaveCount(0);

    // 6. Real-time push over /api/events WebSocket (TenantEventsDO broadcast)
    // fires a browser notification and refreshes Conversations immediately.
    await page.waitForTimeout(300);
    allConversations.unshift({
      id: 'conv-realtime-1',
      account_id: 'wa-bakery',
      account_name: 'Nutmeg Bakery',
      display_phone_number: '+91 98200 12345',
      customer_phone: '+91 98200 44444',
      customer_name: 'Kavya',
      status: 'handover',
      last_inbound_at: '2026-12-05T12:40:00Z',
      signaled_at: '2026-12-05T12:40:00Z',
      holding_replies_sent: 0,
      reason: 'requested_human',
      expired: false,
    });
    const broadcastResp = await page.request.post('/api/events/test-broadcast', {
      data: {
        kind: 'handover',
        conversation_id: 'conv-realtime-1',
        account_id: 'wa-bakery',
        customer: 'Kavya',
        bot: 'Nutmeg Bakery',
        at: '2026-12-05T12:40:00Z',
      },
      headers: { 'X-Replybots-Request': '1' },
    });
    expect(broadcastResp.status()).toBe(200);

    await expect(app(page).locator('.card', { hasText: 'Kavya' })).toBeVisible();
    await expect(app(page).locator('.tabs a', { hasText: 'Conversations (1)' })).toBeVisible();
    const firedTitles = await page.evaluate(
      () =>
        (window as unknown as { __firedNotifications: Array<{ title: string; body: string }> })
          .__firedNotifications,
    );
    expect(firedTitles.some((n) => n.title === 'Handover requested' && n.body.includes('Kavya'))).toBe(
      true,
    );

    // safety_reply fires "Safety-blocked conversation" notification
    const safetyResp = await page.request.post('/api/events/test-broadcast', {
      data: {
        kind: 'safety_reply',
        conversation_id: 'conv-safety-1',
        account_id: 'wa-clinic',
        customer: 'Meera',
        bot: 'Lotus Clinic',
        at: '2026-12-05T12:41:00Z',
      },
      headers: { 'X-Replybots-Request': '1' },
    });
    expect(safetyResp.status()).toBe(200);
    await expect
      .poll(async () =>
        page.evaluate(
          () =>
            (window as unknown as { __firedNotifications: Array<{ title: string; body: string }> })
              .__firedNotifications,
        ),
      )
      .toContainEqual(
        expect.objectContaining({
          title: 'Safety-blocked conversation',
          body: 'Meera sent a new message on Lotus Clinic — mark safe to resume',
        }),
      );

    // "updated" event refreshes silently without firing a browser notification
    const countBeforeUpdated = await page.evaluate(
      () => (window as unknown as { __firedNotifications: unknown[] }).__firedNotifications.length,
    );
    const updatedResp = await page.request.post('/api/events/test-broadcast', {
      data: {
        kind: 'updated',
        conversation_id: 'conv-safety-1',
        account_id: 'wa-clinic',
        customer: '',
        bot: '',
        at: '2026-12-05T12:42:00Z',
      },
      headers: { 'X-Replybots-Request': '1' },
    });
    expect(updatedResp.status()).toBe(200);
    await page.waitForTimeout(200);
    const countAfterUpdated = await page.evaluate(
      () => (window as unknown as { __firedNotifications: unknown[] }).__firedNotifications.length,
    );
    expect(countAfterUpdated).toBe(countBeforeUpdated);

    // 6b. Disabling notifications in Settings stops browser push notifications and updates Conversations bar
    await app(page).locator('.tabs a', { hasText: 'Settings' }).click();
    await expect(app(page).locator('#notifications_enabled')).toBeChecked();
    await app(page).locator('#notifications_enabled').uncheck();
    await app(page).getByRole('button', { name: 'Save notifications' }).click();
    await expect(app(page).locator('.banner.success')).toContainText('Saved.');

    await app(page).locator('.tabs a', { hasText: 'Conversations' }).click();
    await expect(app(page).getByText('Browser notifications paused in Settings')).toBeVisible();
    await expect(app(page).getByText('Browser notifications on')).toHaveCount(0);

    const countBeforeMutedBroadcast = await page.evaluate(
      () => (window as unknown as { __firedNotifications: unknown[] }).__firedNotifications.length,
    );
    const mutedBroadcastResp = await page.request.post('/api/events/test-broadcast', {
      data: {
        kind: 'handover',
        conversation_id: 'conv-muted-1',
        account_id: 'wa-bakery',
        customer: 'Vikram',
        bot: 'Nutmeg Bakery',
        at: '2026-12-05T12:45:00Z',
      },
      headers: { 'X-Replybots-Request': '1' },
    });
    expect(mutedBroadcastResp.status()).toBe(200);
    await page.waitForTimeout(250);
    const countAfterMutedBroadcast = await page.evaluate(
      () => (window as unknown as { __firedNotifications: unknown[] }).__firedNotifications.length,
    );
    expect(countAfterMutedBroadcast).toBe(countBeforeMutedBroadcast);

    // 7. Backwards-compatible /dashboard/handovers route opens Conversations tab
    await page.goto('/dashboard/handovers');
    await expect(app(page).locator('.tabs a.is-active', { hasText: 'Conversations' })).toBeVisible();

    expect(consoleErrors, consoleErrors.join('\n')).toEqual([]);
  });
});

test.describe('mobile ergonomics', () => {
  test('landing page tap targets clear the floor at 375px', async ({ page }) => {
    await page.setViewportSize({ width: 375, height: 812 });
    await page.goto('/');
    await expect(app(page).locator('.landing')).toBeVisible();

    const issues = await checkTapTargets(page, { min: 36 });
    const real = issues.filter((i) => !i.includes('a.brand'));
    expect(real, real.join('\n  ')).toEqual([]);
  });
});
