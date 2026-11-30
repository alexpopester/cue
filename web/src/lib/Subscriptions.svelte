<script lang="ts">
	import { api, ApiError, type ScriptSummary, type Subscription } from './api';

	const EVENTS = ['started', 'succeeded', 'failed', 'timed_out', 'stopped', 'killed', 'lost', 'skipped'];

	let items = $state<Subscription[]>([]);
	let prefixes = $state<string[]>([]);
	let scripts = $state<ScriptSummary[]>([]);
	let script = $state('');
	let events = $state<string[]>(['failed', 'timed_out', 'lost']);
	let kind = $state<'ntfy' | 'webhook'>('ntfy');
	let url = $state('');
	let error = $state('');

	async function refresh() {
		try {
			const r = await api.subscriptions();
			items = r.items;
			prefixes = r.url_prefixes;
			scripts = (await api.scripts()).items;
			if (!url && prefixes[0]) url = prefixes[0];
		} catch (e) {
			error = e instanceof ApiError ? e.detail || e.title : String(e);
		}
	}

	$effect(() => {
		refresh();
	});

	function toggle(e: string, on: boolean) {
		events = on ? [...events, e] : events.filter((x) => x !== e);
	}

	async function add(ev: SubmitEvent) {
		ev.preventDefault();
		error = '';
		try {
			await api.subscribe({ script, events, kind, url: url.trim() });
			await refresh();
		} catch (e) {
			error = e instanceof ApiError ? e.detail || e.title : String(e);
		}
	}

	async function remove(s: Subscription) {
		await api.unsubscribe(s.id).catch((e) => (error = String(e)));
		await refresh();
	}
</script>

<section class="card">
	<h2>Notifications</h2>
	{#if !prefixes.length}
		<p class="muted">Personal notifications are turned off on this server.</p>
	{:else}
		<p class="muted">Get told about runs you can see, on your own ntfy topic or webhook. Allowed destinations: {#each prefixes as p (p)}<code>{p}</code> {/each}</p>
		{#if items.length}
			<ul>
				{#each items as s (s.id)}
					<li class="row">
						<a href="/scripts/{s.script_id}">{s.script_id}</a>
						<span class="muted">{s.events.join(', ')} → {s.kind}</span>
						<code class="url">{s.url}</code>
						<span class="spacer"></span>
						<button onclick={() => remove(s)}>Remove</button>
					</li>
				{/each}
			</ul>
		{/if}
		<form onsubmit={add}>
			<div class="row">
				<select bind:value={script} required>
					<option value="" disabled>Script…</option>
					{#each scripts as sc (sc.id)}<option value={sc.id}>{sc.name}</option>{/each}
				</select>
				<select bind:value={kind}>
					<option value="ntfy">ntfy</option>
					<option value="webhook">webhook</option>
				</select>
				<input bind:value={url} required placeholder={prefixes[0] + 'my-topic'} />
			</div>
			<div class="row events">
				{#each EVENTS as e (e)}
					<label class="check"><input type="checkbox" checked={events.includes(e)} onchange={(x) => toggle(e, x.currentTarget.checked)} /> {e.replace('_', ' ')}</label>
				{/each}
			</div>
			{#if error}<p class="error">{error}</p>{/if}
			<button type="submit" class="primary" disabled={!script || !events.length}>Subscribe</button>
		</form>
	{/if}
</section>

<style>
	section { margin-top: 1.25rem; }
	h2 { margin: 0 0 0.25rem; font-size: 1.05rem; }
	ul { list-style: none; padding: 0; margin: 0.75rem 0; }
	li { gap: 0.75rem; padding: 0.4rem 0; border-bottom: 1px solid var(--border); flex-wrap: wrap; }
	.url { font-size: 0.8rem; word-break: break-all; }
	form { display: grid; gap: 0.6rem; margin-top: 0.75rem; }
	form .row { gap: 0.5rem; flex-wrap: wrap; }
	form input { flex: 1; min-width: 14rem; }
	.events { font-size: 0.85rem; }
	.check { display: inline-flex; gap: 0.3rem; align-items: center; }
	button.primary { justify-self: start; }
</style>
