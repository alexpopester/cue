<script lang="ts">
	import { api, type ScriptSummary } from '$lib/api';

	let scripts = $state<ScriptSummary[] | null>(null);
	let error = $state('');
	let query = $state('');
	let tag = $state<string | null>(null);

	$effect(() => {
		api.scripts().then((r) => (scripts = r.items)).catch((e) => (error = e.message));
	});

	const tags = $derived([...new Set((scripts ?? []).flatMap((s) => s.tags))].sort());
	const filtered = $derived(
		(scripts ?? []).filter((s) => {
			const q = query.trim().toLowerCase();
			const hit = !q || [s.name, s.id, s.description ?? '', ...s.tags].some((x) => x.toLowerCase().includes(q));
			return hit && (!tag || s.tags.includes(tag));
		})
	);
	const groups = $derived.by(() => {
		const m = new Map<string, ScriptSummary[]>();
		for (const s of filtered) {
			const g = s.group ?? '';
			m.set(g, [...(m.get(g) ?? []), s]);
		}
		return [...m.entries()].sort(([a], [b]) => (a === '' ? 1 : b === '' ? -1 : a.localeCompare(b)));
	});
</script>

<svelte:head><title>Scripts · Cue</title></svelte:head>

<div class="row head">
	<h1>Scripts</h1>
	<span class="spacer"></span>
	<input class="search" type="search" placeholder="Search scripts…" bind:value={query} aria-label="Search scripts" />
</div>

{#if tags.length}
	<div class="row tags">
		<button class:on={tag === null} onclick={() => (tag = null)}>All</button>
		{#each tags as t (t)}
			<button class:on={tag === t} onclick={() => (tag = tag === t ? null : t)}>{t}</button>
		{/each}
	</div>
{/if}

{#if error}
	<p class="error">Could not load scripts: {error}</p>
{:else if scripts === null}
	<p class="muted">Loading…</p>
{:else if scripts.length === 0}
	<div class="card empty">
		<p><strong>No scripts yet.</strong></p>
		<p class="muted">Add a TOML file under <code>scripts/</code> in your config directory. Cue picks it up within a couple of seconds.</p>
	</div>
{:else if filtered.length === 0}
	<p class="muted">No scripts match.</p>
{:else}
	{#each groups as [group, items] (group)}
		{#if group}<h2>{group}</h2>{/if}
		<div class="grid">
			{#each items as s (s.id)}
				<a class="card script" href="/scripts/{s.id}">
					<strong>{s.name}</strong>
					{#if s.description}<p class="muted">{s.description}</p>{/if}
					{#if s.tags.length}
						<div class="row small">{#each s.tags as t (t)}<span class="tag">{t}</span>{/each}</div>
					{/if}
				</a>
			{/each}
		</div>
	{/each}
{/if}

<style>
	.head { margin-bottom: 1rem; }
	.search { max-width: 280px; }
	.tags { gap: 0.4rem; margin-bottom: 1rem; }
	.tags button { padding: 0.2rem 0.65rem; font-size: 0.85rem; border-radius: 999px; }
	.tags button.on { background: var(--text); color: var(--bg); border-color: var(--text); }
	.script { color: var(--text); display: flex; flex-direction: column; gap: 0.35rem; transition: border-color 0.1s; }
	.script:hover { border-color: var(--accent); text-decoration: none; }
	.script p { margin: 0; font-size: 0.9rem; }
	.small { gap: 0.3rem; }
	.empty p { margin: 0.25rem 0; }
</style>
