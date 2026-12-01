import { expect, test, type Page } from '@playwright/test';

// End-to-end browser tests against a real Cue (see e2e/serve.sh).

async function login(page: Page, user: string, password: string) {
	await page.goto('/');
	await expect(page).toHaveURL(/\/login/);
	await page.getByLabel('Username').fill(user);
	await page.getByLabel('Password').fill(password);
	await page.getByRole('button', { name: 'Log in' }).click();
	await expect(page.getByRole('heading', { name: 'Scripts' })).toBeVisible();
}

test('login, catalog and logout', async ({ page }) => {
	await login(page, 'admin', 'admin-pass-1234');
	await expect(page.getByRole('link', { name: /Greet/ })).toBeVisible();
	await expect(page.getByRole('link', { name: /Admin only/ })).toBeVisible();
	await page.getByRole('button', { name: 'Log out' }).click();
	await expect(page).toHaveURL(/\/login/);
	// Wrong password shows an error and stays on the login page.
	await page.getByLabel('Username').fill('admin');
	await page.getByLabel('Password').fill('nope');
	await page.getByRole('button', { name: 'Log in' }).click();
	await expect(page.getByRole('alert')).toContainText(/wrong username or password/i);
});

test('permissions shape what alice sees', async ({ page }) => {
	await login(page, 'alice', 'alice-pass-1234');
	await expect(page.getByRole('link', { name: /Greet/ })).toBeVisible();
	await expect(page.getByRole('link', { name: /Admin only/ })).toHaveCount(0);
	await expect(page.getByRole('link', { name: 'Admin' })).toHaveCount(0);
});

test('run a script and watch its output', async ({ page }) => {
	await login(page, 'alice', 'alice-pass-1234');
	await page.getByRole('link', { name: /Greet/ }).click();
	const who = page.getByLabel(/Who/);
	await who.fill('playwright');
	// The live preview shows the exact command.
	await expect(page.getByText(/hello, \$1/).first()).toBeVisible();
	await page.getByRole('button', { name: 'Run', exact: true }).click();
	await expect(page).toHaveURL(/\/runs\//);
	await expect(page.getByRole('log')).toContainText('hello, playwright');
	await expect(page.locator('.badge').first()).toHaveText(/succeeded/i);
	// It shows up in history.
	await page.getByRole('link', { name: 'History' }).click();
	await expect(page.getByText('Greet').first()).toBeVisible();
});

test('interactive run in the browser terminal', async ({ page }) => {
	await login(page, 'admin', 'admin-pass-1234');
	await page.getByRole('link', { name: /Ask/ }).click();
	await page.getByRole('button', { name: 'Run', exact: true }).click();
	const term = page.getByTestId('terminal');
	await expect(term).toContainText('name?');
	await term.click();
	await page.keyboard.type('Playwright');
	await page.keyboard.press('Enter');
	await expect(term).toContainText('nice to meet you, Playwright');
	await expect(page.locator('.badge').first()).toHaveText(/succeeded/i);
});

test('schedule a script from its page', async ({ page }) => {
	await login(page, 'alice', 'alice-pass-1234');
	await page.getByRole('link', { name: /Greet/ }).click();
	await page.getByText('Schedule this').click();
	await page.getByLabel('When', { exact: true }).fill('0 9 * * 1-5');
	await page.getByLabel('Time zone', { exact: true }).fill('UTC');
	await page.getByLabel('Name', { exact: true }).fill('weekday greeting');
	await page.getByRole('button', { name: 'Create schedule' }).click();
	await expect(page).toHaveURL(/\/schedules/);
	const row = page.getByRole('row', { name: /weekday greeting/ });
	await expect(row).toContainText('0 9 * * 1-5');
	page.once('dialog', (d) => d.accept());
	await row.getByRole('button', { name: 'Delete' }).click();
	await expect(page.getByRole('row', { name: /weekday greeting/ })).toHaveCount(0);
});

test('create and revoke an API token', async ({ page }) => {
	await login(page, 'alice', 'alice-pass-1234');
	await page.getByRole('link', { name: /Alice/ }).click();
	await page.getByPlaceholder(/Token name/).fill('ci');
	await page.getByRole('button', { name: 'Create token' }).click();
	const secret = page.locator('code.secret');
	await expect(secret).toContainText(/^cue_/);
	const token = (await secret.textContent()) ?? '';
	// The token works against the API.
	const me = await page.request.get('/api/v1/me', { headers: { Authorization: `Bearer ${token}` } });
	expect((await me.json()).user).toBe('alice');
	await page.getByRole('button', { name: 'Done' }).click();
	page.once('dialog', (d) => d.accept());
	await page.getByRole('button', { name: 'Revoke' }).click();
	await expect(page.getByRole('row', { name: /ci/ })).toContainText('revoked');
	const after = await page.request.get('/api/v1/me', { headers: { Authorization: `Bearer ${token}` } });
	expect(after.status()).toBe(401);
});

test('upload a file for a run', async ({ page }) => {
	await login(page, 'alice', 'alice-pass-1234');
	await page.getByRole('link', { name: /Count lines/ }).click();
	await page.getByLabel(/Data file/).setInputFiles({ name: 'my data.csv', mimeType: 'text/csv', buffer: Buffer.from('a\nb\nc\n') });
	await expect(page.getByTestId('uploaded')).toContainText('my_data.csv');
	await page.getByRole('button', { name: 'Run', exact: true }).click();
	await expect(page).toHaveURL(/\/runs\//);
	await expect(page.getByRole('log')).toContainText('3 lines in my_data.csv');
	await expect(page.getByText('data=my_data.csv')).toBeVisible();
});

test('retry a run and find it by trigger', async ({ page }) => {
	await login(page, 'alice', 'alice-pass-1234');
	await page.getByRole('link', { name: /Greet/ }).click();
	await page.getByLabel(/Who/).fill('again');
	await page.getByRole('button', { name: 'Run', exact: true }).click();
	await expect(page.locator('.badge').first()).toHaveText(/succeeded/i);
	const first = page.url();
	await page.getByRole('button', { name: 'Retry' }).click();
	await expect(page).not.toHaveURL(first);
	await expect(page.getByRole('log')).toContainText('hello, again');
	await expect(page.getByText(/retry of/)).toBeVisible();
	await page.getByRole('link', { name: 'History' }).click();
	await page.getByLabel('Trigger').selectOption('retry_of');
	await expect(page).toHaveURL(/trigger=retry_of/);
	await expect(page.locator('tbody tr')).toHaveCount(1);
});
