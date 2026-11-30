<script lang="ts">
	import '../app.css';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { api, setUnauthorizedHandler, type ConfigStatus } from '$lib/api';
	import { loginPath } from '$lib/format';
	import { loadSession, session, setMe } from '$lib/session.svelte';

	let { children } = $props();
	let status = $state<ConfigStatus | null>(null);
	let loadError = $state('');

	const onLogin = $derived(page.url.pathname === '/login');
	const needsLogin = $derived(session.loaded && !session.me && session.info?.mode !== 'none');

	setUnauthorizedHandler(() => {
		setMe(null);
		if (page.url.pathname !== '/login') goto(loginPath(page.url.pathname, page.url.search), { replace: true });
	});

	$effect(() => {
		loadSession().catch((e) => (loadError = e.message ?? 'cannot reach the server'));
	});

	$effect(() => {
		if (needsLogin && !onLogin) goto(loginPath(page.url.pathname, page.url.search), { replace: true });
	});

	// Config errors are admin information.
	$effect(() => {
		if (!session.me?.admin) {
			status = null;
			return;
		}
		const refresh = () => api.configStatus().then((s) => (status = s)).catch(() => {});
		refresh();
		const t = setInterval(refresh, 10_000);
		return () => clearInterval(t);
	});

	async function logout() {
		const res = await api.logout().catch(() => null);
		setMe(null);
		// SSO: end the identity provider's session too; it sends us back to /login.
		if (res?.logout_url) window.location.href = res.logout_url;
		else goto('/login', { replace: true });
	}

	const active = (prefix: string) => (prefix === '/' ? page.url.pathname === '/' || page.url.pathname.startsWith('/scripts') : page.url.pathname.startsWith(prefix));
</script>

<header>
	<nav class="container row">
		<a href="/" class="brand">cue</a>
		{#if session.me}
			<a href="/" class:active={active('/')}>Scripts</a>
			<a href="/runs" class:active={active('/runs')}>History</a>
			<a href="/schedules" class:active={active('/schedules')}>Schedules</a>
			{#if session.me.admin}<a href="/admin" class:active={active('/admin')}>Admin</a>{/if}
			<span class="spacer"></span>
			{#if session.info?.mode !== 'none'}
				<a href="/profile" class="user" class:active={active('/profile')} title="Profile and API tokens">
					{session.me.display_name ?? session.me.user}{#if session.me.admin}<span class="tag">admin</span>{/if}
				</a>
				{#if session.me.kind === 'session'}<button class="link" onclick={logout}>Log out</button>{/if}
			{/if}
		{/if}
	</nav>
</header>

<main class="container">
	{#if loadError}
		<div class="banner error">Cannot reach the Cue server: {loadError}</div>
	{:else if !session.loaded}
		<p class="muted">Loading…</p>
	{:else if session.me || onLogin}
		{#if status && status.errors.length > 0}
			<details class="banner">
				<summary>{status.errors.length} config error{status.errors.length === 1 ? '' : 's'}: affected scripts are hidden</summary>
				<ul class="mono">
					{#each status.errors as e (e.file + e.message)}
						<li><strong>{e.file.split('/').slice(-2).join('/')}</strong>: {e.message}</li>
					{/each}
				</ul>
			</details>
		{/if}
		{@render children()}
	{/if}
</main>

<style>
	header { border-bottom: 1px solid var(--border); background: var(--surface); }
	nav { padding-top: 0.75rem; padding-bottom: 0.75rem; gap: 1.25rem; }
	nav a { color: var(--muted); font-weight: 500; }
	nav a.active, nav a:hover { color: var(--text); text-decoration: none; }
	.brand { color: var(--text); font-weight: 800; font-size: 1.15rem; letter-spacing: -0.03em; margin-right: 0.5rem; }
	.user { display: inline-flex; align-items: center; gap: 0.4rem; }
	button.link { background: none; border: none; padding: 0; color: var(--muted); font: inherit; font-weight: 500; cursor: pointer; }
	button.link:hover { color: var(--text); }
	details ul { margin: 0.5rem 0 0; padding-left: 1.2rem; font-size: 0.8rem; }
	summary { cursor: pointer; }
</style>
