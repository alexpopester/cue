<script lang="ts">
	import { goto } from '$app/navigation';
	import { api, ApiError, type ScriptDetail } from './api';

	let { script, values }: { script: ScriptDetail; values: Record<string, unknown> } = $props();

	let open = $state(false);
	let when = $state('0 9 * * 1-5');
	let name = $state('');
	let timezone = $state(Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC');
	let onMissed = $state<'skip' | 'run_once'>('skip');
	let error = $state('');
	let busy = $state(false);

	const hasSecret = $derived(script.params.some((p) => p.type === 'secret'));
	const examples = [
		['0 9 * * 1-5', 'weekdays at 09:00'],
		['@daily', 'every day at midnight'],
		['every 15m', 'every 15 minutes'],
		['0 2 1 * *', '02:00 on the 1st of each month']
	];

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		error = '';
		try {
			// Only send values the user can set; empty ones fall back to defaults.
			const params = Object.fromEntries(
				Object.entries(values).filter(([k, v]) => v !== '' && v !== null && v !== undefined && script.params.some((p) => p.name === k))
			);
			await api.createSchedule({ script: script.id, name: name.trim() || undefined, when, timezone, params, on_missed: onMissed });
			await goto('/schedules');
		} catch (err) {
			error = err instanceof ApiError ? Object.values(err.errors).join('; ') || err.detail || err.title : String(err);
		} finally {
			busy = false;
		}
	}
</script>

{#if script.permissions.includes('schedule')}
	<details class="card" bind:open>
		<summary>Schedule this</summary>
		{#if hasSecret}
			<p class="muted">This script has secret parameters, and Cue never stores secrets, so it can't be scheduled from here. An admin can define a schedule in its config file instead.</p>
		{:else}
			<form onsubmit={save}>
				<p class="muted">Runs with the values in the form above, as you.</p>
				<label>When <input bind:value={when} required placeholder="0 9 * * 1-5" class="mono" /></label>
				<div class="examples">
					{#each examples as [expr, label] (expr)}<button type="button" class="chip" onclick={() => (when = expr)} title={label}>{expr}</button>{/each}
				</div>
				<p class="muted small">Cron (minute hour day month weekday), <code>@daily</code>, <code>every 30m</code>, or <code>at 2026-12-24T18:00</code>.</p>
				<div class="grid2">
					<label>Time zone <input bind:value={timezone} required /></label>
					<label>Name <input bind:value={name} placeholder="optional" maxlength="100" /></label>
				</div>
				<label class="check"><input type="checkbox" checked={onMissed === 'run_once'} onchange={(e) => (onMissed = e.currentTarget.checked ? 'run_once' : 'skip')} /> If Cue was down at the scheduled time, run once when it's back</label>
				{#if error}<p class="error">{error}</p>{/if}
				<button type="submit" class="primary" disabled={busy}>{busy ? 'Saving…' : 'Create schedule'}</button>
			</form>
		{/if}
	</details>
{/if}

<style>
	details { margin-top: 1rem; }
	summary { cursor: pointer; font-weight: 600; }
	form { display: grid; gap: 0.6rem; margin-top: 0.75rem; }
	label { display: grid; gap: 0.25rem; font-size: 0.85rem; }
	label.check { display: flex; gap: 0.5rem; align-items: center; }
	.grid2 { display: grid; grid-template-columns: repeat(auto-fit, minmax(12rem, 1fr)); gap: 0.75rem; }
	.examples { display: flex; flex-wrap: wrap; gap: 0.4rem; }
	.chip { font-family: var(--mono); font-size: 0.75rem; padding: 0.15rem 0.5rem; }
	.small { font-size: 0.8rem; margin: 0; }
	.mono { font-family: var(--mono); }
	button.primary { justify-self: start; }
</style>
