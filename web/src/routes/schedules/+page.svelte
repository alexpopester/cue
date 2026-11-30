<script lang="ts">
	import { api, ApiError, type Schedule } from '$lib/api';
	import { relativeTime } from '$lib/format';

	let items = $state<Schedule[]>([]);
	let loaded = $state(false);
	let error = $state('');

	async function refresh() {
		try {
			items = (await api.schedules()).items;
		} catch (e) {
			error = e instanceof ApiError ? e.detail || e.title : String(e);
		} finally {
			loaded = true;
		}
	}

	$effect(() => {
		refresh();
		const t = setInterval(refresh, 15_000);
		return () => clearInterval(t);
	});

	async function toggle(s: Schedule) {
		if (s.id === null) return;
		await api.setScheduleEnabled(s.id, !s.enabled).catch((e) => (error = String(e)));
		await refresh();
	}

	async function remove(s: Schedule) {
		if (s.id === null || !confirm(`Delete schedule "${s.name}"?`)) return;
		await api.deleteSchedule(s.id).catch((e) => (error = String(e)));
		await refresh();
	}

	const when = (ms: number | null) => (ms ? new Date(ms).toLocaleString() : '—');
	const params = (p: Record<string, unknown>) =>
		Object.entries(p)
			.map(([k, v]) => `${k}=${Array.isArray(v) ? v.join(',') : String(v)}`)
			.join(' ');
</script>

<svelte:head><title>Schedules · cue</title></svelte:head>

<h1>Schedules</h1>
<p class="muted">Create one from a script's page with <strong>Schedule this</strong>. Schedules defined in config files are read-only here.</p>
{#if error}<div class="banner error">{error}</div>{/if}

{#if loaded && !items.length}
	<p class="muted">No schedules yet.</p>
{:else if items.length}
	<div class="table">
		<table>
			<thead>
				<tr><th>Name</th><th>Script</th><th>When</th><th>Next run</th><th>Last run</th><th>Owner</th><th></th></tr>
			</thead>
			<tbody>
				{#each items as s (s.key)}
					<tr class:paused={!s.enabled}>
						<td>
							{s.name}
							{#if s.kind === 'file'}<span class="tag" title="Defined in the script's config file">config</span>{/if}
							{#if !s.enabled}<span class="tag">{s.next_at === null && s.last_fired_at ? 'done' : 'paused'}</span>{/if}
							{#if Object.keys(s.params).length}<div class="muted mono small">{params(s.params)}</div>{/if}
						</td>
						<td><a href="/scripts/{s.script}">{s.script}</a></td>
						<td><code>{s.when}</code><div class="muted small">{s.timezone}</div></td>
						<td>{when(s.next_at)}</td>
						<td>
							{#if s.last_run_id}<a href="/runs/{s.last_run_id}">{s.last_fired_at ? relativeTime(s.last_fired_at) : 'view'}</a>{:else}—{/if}
							{#if s.last_error}<div class="error small" title={s.last_error}>{s.last_error}</div>{/if}
						</td>
						<td>{s.owner}</td>
						<td class="actions">
							{#if s.can_edit}
								{#if !(s.next_at === null && s.last_fired_at && !s.enabled && s.when.startsWith('at '))}
									<button onclick={() => toggle(s)}>{s.enabled ? 'Pause' : 'Resume'}</button>
								{/if}
								<button class="danger" onclick={() => remove(s)}>Delete</button>
							{/if}
						</td>
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
{/if}

<style>
	.table { overflow-x: auto; }
	table { width: 100%; border-collapse: collapse; font-size: 0.875rem; }
	th { text-align: left; color: var(--muted); font-weight: 500; }
	th, td { padding: 0.55rem 0.5rem; border-bottom: 1px solid var(--border); vertical-align: top; }
	tr.paused td { color: var(--muted); }
	.actions { white-space: nowrap; text-align: right; }
	.actions button { margin-left: 0.4rem; }
	.small { font-size: 0.78rem; }
	.mono { font-family: var(--mono); }
	.error.small { max-width: 18rem; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
</style>
