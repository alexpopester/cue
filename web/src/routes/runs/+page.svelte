<script lang="ts">
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { api, type Run, type ScriptSummary } from '$lib/api';
	import { duration, relativeTime } from '$lib/format';
	import StateBadge from '$lib/StateBadge.svelte';

	const STATES = ['queued', 'running', 'succeeded', 'failed', 'stopped', 'killed', 'timed_out', 'lost', 'cancelled'];
	let runs = $state<Run[]>([]);
	let cursor = $state<string | null>(null);
	let loading = $state(false);
	let error = $state('');
	let scripts = $state<ScriptSummary[]>([]);
	let now = $state(Date.now());

	const filters = $derived({
		script: page.url.searchParams.get('script') ?? '',
		state: page.url.searchParams.get('state') ?? '',
		q: page.url.searchParams.get('q') ?? '',
		trigger: page.url.searchParams.get('trigger') ?? '',
		result: page.url.searchParams.get('result') ?? '',
		since: page.url.searchParams.get('since') ?? ''
	});

	async function load(reset: boolean) {
		loading = true;
		error = '';
		try {
			const r = await api.runs({ ...filters, cursor: reset ? undefined : (cursor ?? undefined), limit: '50' });
			runs = reset ? r.items : [...runs, ...r.items];
			cursor = r.next_cursor;
		} catch (e) {
			error = e instanceof Error ? e.message : String(e);
		} finally {
			loading = false;
		}
	}

	$effect(() => {
		void filters;
		load(true);
	});

	$effect(() => {
		api.scripts().then((r) => (scripts = r.items)).catch(() => {});
		const t = setInterval(() => (now = Date.now()), 1000);
		// Live updates: patch rows in place, prepend new matching runs.
		const es = new EventSource('/api/v1/events');
		es.addEventListener('run', (ev) => {
			const r: Run = JSON.parse((ev as MessageEvent).data);
			const i = runs.findIndex((x) => x.id === r.id);
			if (i >= 0) runs[i] = r;
			else if ((!filters.script || r.script_id === filters.script) && (!filters.state || r.state === filters.state) && !filters.q && !filters.trigger && !filters.result && !filters.since) runs.unshift(r);
		});
		return () => {
			clearInterval(t);
			es.close();
		};
	});

	function setFilter(key: string, value: string) {
		const q = new URLSearchParams(page.url.searchParams.toString());
		if (value) q.set(key, value);
		else q.delete(key);
		goto(`/runs?${q}`, { replace: true });
	}

	let qTimer: ReturnType<typeof setTimeout> | undefined;
	function onSearch(v: string) {
		clearTimeout(qTimer);
		qTimer = setTimeout(() => setFilter('q', v), 250);
	}
</script>

<svelte:head><title>History · Cue</title></svelte:head>

<div class="row head">
	<h1>History</h1>
	<span class="spacer"></span>
	<select aria-label="Script" value={filters.script} onchange={(e) => setFilter('script', e.currentTarget.value)}>
		<option value="">All scripts</option>
		{#each scripts as s (s.id)}<option value={s.id}>{s.name}</option>{/each}
	</select>
	<select aria-label="State" value={filters.state} onchange={(e) => setFilter('state', e.currentTarget.value)}>
		<option value="">Any state</option>
		{#each STATES as s (s)}<option value={s}>{s.replace('_', ' ')}</option>{/each}
	</select>
	<select aria-label="Trigger" value={filters.trigger} onchange={(e) => setFilter('trigger', e.currentTarget.value)}>
		<option value="">Any trigger</option>
		<option value="manual">manual</option>
		<option value="api">API</option>
		<option value="schedule">schedule</option>
		<option value="retry_of">retry</option>
	</select>
	<select aria-label="Result" value={filters.result} onchange={(e) => setFilter('result', e.currentTarget.value)}>
		<option value="">Any result</option>
		{#each ['ok', 'info', 'warning', 'error'] as s (s)}<option value={s}>{s}</option>{/each}
	</select>
	<input type="date" aria-label="Since" title="Created on or after (UTC)" value={filters.since} onchange={(e) => setFilter('since', e.currentTarget.value)} />
	<input type="search" placeholder="Search script or user…" value={filters.q} oninput={(e) => onSearch(e.currentTarget.value)} aria-label="Search" />
</div>

{#if error}<p class="error">{error}</p>{/if}

<div class="card table">
	<table>
		<thead><tr><th>State</th><th>Script</th><th>Started</th><th>Duration</th><th>By</th><th>Run</th></tr></thead>
		<tbody>
			{#each runs as r (r.id)}
				<tr onclick={() => goto(`/runs/${r.id}`)}>
					<td><StateBadge state={r.state} /></td>
					<td><a href="/runs/{r.id}" onclick={(e) => e.stopPropagation()}>{r.script_name}</a></td>
					<td class="muted" title={new Date(r.created_at).toLocaleString()}>{relativeTime(r.started_at ?? r.created_at, now)}</td>
					<td class="mono">{duration(r.started_at ? (r.ended_at ?? now) - r.started_at : null)}</td>
					<td class="muted">{r.user}<span class="trigger"> · {r.trigger}</span></td>
					<td><code class="muted">{r.id.slice(-8)}</code></td>
				</tr>
			{:else}
				<tr><td colspan="6" class="muted empty">{loading ? 'Loading…' : 'No runs yet.'}</td></tr>
			{/each}
		</tbody>
	</table>
</div>
{#if cursor}
	<div class="more"><button onclick={() => load(false)} disabled={loading}>{loading ? 'Loading…' : 'Load more'}</button></div>
{/if}

<style>
	.head { margin-bottom: 1rem; }
	.head select, .head input { width: auto; min-width: 150px; }
	.table { padding: 0; overflow-x: auto; }
	tbody tr { cursor: pointer; }
	.empty { text-align: center; padding: 2rem; }
	.trigger { font-size: 0.8rem; }
	.more { text-align: center; margin-top: 1rem; }
	@media (max-width: 640px) { .trigger { display: none; } }
</style>
