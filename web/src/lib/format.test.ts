import { test } from 'node:test';
import assert from 'node:assert/strict';
import { duration, stateTone, isActive, prefillFromQuery, toQuery } from './format.ts';

test('duration formats ms into compact human units', () => {
	assert.equal(duration(450), '450ms');
	assert.equal(duration(1_500), '1.5s');
	assert.equal(duration(65_000), '1m 5s');
	assert.equal(duration(3_725_000), '1h 2m');
	assert.equal(duration(null), '—');
});

test('state tones and activity', () => {
	assert.equal(stateTone('succeeded'), 'ok');
	assert.equal(stateTone('failed'), 'bad');
	assert.equal(stateTone('timed_out'), 'bad');
	assert.equal(stateTone('running'), 'live');
	assert.equal(stateTone('stopped'), 'muted');
	assert.ok(isActive('queued'));
	assert.ok(!isActive('succeeded'));
});

test('prefill: query params become typed values by param type', () => {
	const params = [
		{ name: 'env', type: 'choice' },
		{ name: 'svc', type: 'multi_choice' },
		{ name: 'n', type: 'int' },
		{ name: 'dry', type: 'bool' },
		{ name: 'token', type: 'secret' },
		{ name: 'f', type: 'file' }
	];
	const q = new URLSearchParams('env=prod&svc=api&svc=web&n=3&dry=true&token=x&f=a.csv&unknown=1');
	assert.deepEqual(prefillFromQuery(params, q), { env: 'prod', svc: ['api', 'web'], n: '3', dry: true });
});

test('toQuery round-trips non-secret values', () => {
	const params = [
		{ name: 'env', type: 'choice' },
		{ name: 'svc', type: 'multi_choice' },
		{ name: 'token', type: 'secret' },
		{ name: 'f', type: 'file' }
	];
	const q = toQuery(params, { env: 'prod', svc: ['a', 'b'], token: 'nope', f: 'upl_123' });
	assert.equal(q, 'env=prod&svc=a&svc=b');
});

test('safeNext only allows same-origin paths', async () => {
	const { safeNext } = await import('./format.ts');
	assert.equal(safeNext('/runs?state=failed'), '/runs?state=failed');
	assert.equal(safeNext('/scripts/deploy'), '/scripts/deploy');
	assert.equal(safeNext(null), '/');
	assert.equal(safeNext(''), '/');
	assert.equal(safeNext('https://evil.example'), '/');
	assert.equal(safeNext('//evil.example/x'), '/');
	assert.equal(safeNext('/\\evil.example'), '/');
	assert.equal(safeNext('javascript:alert(1)'), '/');
	assert.equal(safeNext('/login?next=/x'), '/', 'never loop back to login');
});

test('loginPath carries the current location', async () => {
	const { loginPath } = await import('./format.ts');
	assert.equal(loginPath('/runs', '?state=failed'), '/login?next=%2Fruns%3Fstate%3Dfailed');
	assert.equal(loginPath('/', ''), '/login');
	assert.equal(loginPath('/login', '?next=/x'), '/login?next=%2Fx');
});

test('oidcLoginHref sends the browser to the server-side OIDC start', async () => {
	const { oidcLoginHref } = await import('./format.ts');
	assert.equal(oidcLoginHref('/'), '/api/v1/auth/oidc/login');
	assert.equal(oidcLoginHref('/runs?state=failed'), '/api/v1/auth/oidc/login?next=%2Fruns%3Fstate%3Dfailed');
	assert.equal(oidcLoginHref('//evil.example'), '/api/v1/auth/oidc/login');
});

test('formatBytes uses binary units', async () => {
	const { formatBytes } = await import('./format.ts');
	assert.equal(formatBytes(0), '0 B');
	assert.equal(formatBytes(1023), '1023 B');
	assert.equal(formatBytes(1536), '1.5 KB');
	assert.equal(formatBytes(5 * 1024 * 1024), '5.0 MB');
	assert.equal(formatBytes(3 * 1024 ** 3), '3.0 GB');
});

test('triggerLabel makes schedule triggers readable', async () => {
	const { triggerLabel } = await import('./format.ts');
	assert.equal(triggerLabel('manual'), 'manual');
	assert.equal(triggerLabel('api'), 'API');
	assert.equal(triggerLabel('schedule:file:backup:nightly'), 'schedule: nightly');
	assert.equal(triggerLabel('schedule:user:12'), 'schedule #12');
	assert.equal(triggerLabel('retry_of:01M8QDRQB69FHWM0YWGR6G2YQ3'), 'retry of …G2YQ3');
});

test('previewKind picks a safe inline preview', async () => {
	const { previewKind } = await import('./format.ts');
	assert.equal(previewKind('image/png'), 'image');
	assert.equal(previewKind('image/svg+xml'), 'link', 'SVG can carry script: open it sandboxed instead');
	assert.equal(previewKind('text/plain; charset=utf-8'), 'text');
	assert.equal(previewKind('text/csv; charset=utf-8'), 'text');
	assert.equal(previewKind('application/json'), 'text');
	assert.equal(previewKind('text/html; charset=utf-8'), 'link');
	assert.equal(previewKind('application/zip'), 'link');
});
