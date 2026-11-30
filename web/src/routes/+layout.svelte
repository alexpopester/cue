<script lang="ts">
	import '../app.css';
	import { page } from '$app/state';
	import { api, type ConfigStatus } from '$lib/api';

	let { children } = $props();
	let status = $state<ConfigStatus | null>(null);

	$effect(() => {
		api.configStatus().then((s) => (status = s)).catch(() => {});
		const t = setInterval(() => api.configStatus().then((s) => (status = s)).catch(() => {}), 10_000);
		return () => clearInterval(t);
	});

	const active = (prefix: string) => (prefix === '/' ? page.url.pathname === '/' || page.url.pathname.startsWith('/scripts') : page.url.pathname.startsWith(prefix));
</script>

<header>
	<nav class="container row">
		<a href="/" class="brand">cue</a>
		<a href="/" class:active={active('/')}>Scripts</a>
		<a href="/runs" class:active={active('/runs')}>History</a>
	</nav>
</header>

<main class="container">
	{#if status && status.errors.length > 0}
		<details class="banner">
			<summary>{status.errors.length} script config error{status.errors.length === 1 ? '' : 's'} — affected scripts are hidden</summary>
			<ul class="mono">
				{#each status.errors as e (e.file + e.message)}
					<li><strong>{e.file.split('/').slice(-2).join('/')}</strong>: {e.message}</li>
				{/each}
			</ul>
		</details>
	{/if}
	{@render children()}
</main>

<style>
	header { border-bottom: 1px solid var(--border); background: var(--surface); }
	nav { padding-top: 0.75rem; padding-bottom: 0.75rem; gap: 1.25rem; }
	nav a { color: var(--muted); font-weight: 500; }
	nav a.active, nav a:hover { color: var(--text); text-decoration: none; }
	.brand { color: var(--text); font-weight: 800; font-size: 1.15rem; letter-spacing: -0.03em; margin-right: 0.5rem; }
	details ul { margin: 0.5rem 0 0; padding-left: 1.2rem; font-size: 0.8rem; }
	summary { cursor: pointer; }
</style>
