<script lang="ts">
	import { api, ApiError, type AuditEvent, type Delivery, type Storage } from '$lib/api';
	import { formatBytes, relativeTime } from '$lib/format';
	import { session } from '$lib/session.svelte';

	let storage = $state<Storage | null>(null);
	let deliveries = $state<Delivery[]>([]);
	let audit = $state<AuditEvent[]>([]);
	let cursor = $state<string | null>(null);
	let error = $state('');
	let pruning = $state(false);
	let pruneResult = $state('');

	const fail = (e: unknown) => (error = e instanceof ApiError ? e.detail || e.title : String(e));

	async function refresh() {
		try {
			storage = await api.storage();
			deliveries = (await api.notifications()).items;
			const page = await api.audit();
			audit = page.items;
			cursor = page.next_cursor;
		} catch (e) {
			fail(e);
		}
	}

	$effect(() => {
		if (session.me?.admin) refresh();
	});

	async function more() {
		if (!cursor) return;
		const page = await api.audit(cursor).catch((e) => {
			fail(e);
			return null;
		});
		if (page) {
			audit = [...audit, ...page.items];
			cursor = page.next_cursor;
		}
	}

	async function prune() {
		pruning = true;
		try {
			const r = await api.runRetention();
			pruneResult = `Removed ${r.runs} run(s), ${r.artifact_dirs} artifact folder(s), ${r.audit} audit event(s).`;
			await refresh();
		} catch (e) {
			fail(e);
		} finally {
			pruning = false;
		}
	}
</script>

<svelte:head><title>Admin · cue</title></svelte:head>

<h1>Admin</h1>
{#if !session.me?.admin}
	<p class="muted">Administrators only.</p>
{:else}
	{#if error}<div class="banner error">{error}</div>{/if}

	{#if storage}
		<section class="card">
			<h2>Storage</h2>
			{#if storage.low_disk}<p class="banner error">Low disk space: new runs are refused below {formatBytes(storage.min_free_bytes)} free (<code>[runner] min_free_space</code>). Free some space or run a clean-up.</p>{/if}
			<div class="stats">
				<div><span class="muted">Runs</span><strong>{storage.runs}</strong></div>
				<div><span class="muted">Run data</span><strong>{formatBytes(storage.runs_bytes)}</strong></div>
				<div><span class="muted">Database</span><strong>{formatBytes(storage.database_bytes)}</strong></div>
				<div><span class="muted">Free disk</span><strong class:bad={storage.low_disk}>{formatBytes(storage.free_bytes)}</strong></div>
			</div>
			<p class="muted small">
				Keeping runs for {storage.retention.keep_days || '∞'} days (at most {storage.retention.keep_runs || '∞'} per script),
				artifacts for {storage.retention.keep_artifacts_days || '∞'} days, audit events for {storage.retention.audit_keep_days || '∞'} days.
				Cleanup runs hourly.
			</p>
			<button onclick={prune} disabled={pruning}>{pruning ? 'Cleaning up…' : 'Clean up now'}</button>
			{#if pruneResult}<span class="muted small">{pruneResult}</span>{/if}
		</section>
	{/if}

	<section class="card">
		<h2>Notifications</h2>
		{#if deliveries.length}
			<table>
				<thead><tr><th>When</th><th>Channel</th><th>Event</th><th>Run</th><th>Result</th></tr></thead>
				<tbody>
					{#each deliveries as d (d.id)}
						<tr>
							<td>{relativeTime(d.at)}</td>
							<td>{d.channel}</td>
							<td>{d.event}</td>
							<td><a class="mono" href="/runs/{d.run_id}">{d.run_id.slice(-8)}</a></td>
							<td class:error={!d.ok}>{d.ok ? 'delivered' : d.error}{d.attempts > 1 ? ` (${d.attempts} attempts)` : ''}</td>
						</tr>
					{/each}
				</tbody>
			</table>
		{:else}
			<p class="muted">No deliveries since the server started. Channels and rules are configured in <code>server.toml</code>.</p>
		{/if}
	</section>

	<section class="card">
		<h2>Audit log</h2>
		<table>
			<thead><tr><th>When</th><th>Who</th><th>Action</th><th>Target</th></tr></thead>
			<tbody>
				{#each audit as a (a.id)}
					<tr>
						<td title={new Date(a.at).toLocaleString()}>{relativeTime(a.at)}</td>
						<td>{a.actor}</td>
						<td><code>{a.action}</code></td>
						<td class="mono">{a.target ?? ''}</td>
					</tr>
				{/each}
			</tbody>
		</table>
		{#if cursor}<button onclick={more}>Load more</button>{/if}
	</section>
{/if}

<style>
	.bad { color: var(--bad); }
	section { margin-top: 1rem; }
	h2 { margin: 0 0 0.6rem; font-size: 1.05rem; }
	.stats { display: flex; gap: 2rem; flex-wrap: wrap; margin-bottom: 0.5rem; }
	.stats div { display: grid; }
	.stats strong { font-size: 1.3rem; }
	table { width: 100%; border-collapse: collapse; font-size: 0.85rem; margin-bottom: 0.5rem; }
	th { text-align: left; color: var(--muted); font-weight: 500; }
	th, td { padding: 0.45rem 0.5rem; border-bottom: 1px solid var(--border); }
	.small { font-size: 0.8rem; }
	.mono { font-family: var(--mono); }
	@media (max-width: 640px) { table { display: block; overflow-x: auto; } }
</style>
