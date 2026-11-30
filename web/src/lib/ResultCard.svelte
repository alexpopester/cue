<script lang="ts">
	import type { RunResult } from './api';

	let { result, error }: { result: RunResult | null | undefined; error: string | null | undefined } = $props();
	const status = $derived(result?.status ?? 'info');
	// Only http(s) links are ever stored (the server validates), but stay strict here too.
	const safe = (url: string) => /^https?:\/\//.test(url);
</script>

{#if result && (result.summary || result.fields || result.links)}
	<section class="card result {status}">
		{#if result.summary}<p class="summary">{result.summary}</p>{/if}
		{#if result.fields && Object.keys(result.fields).length}
			<dl>
				{#each Object.entries(result.fields) as [k, v] (k)}
					<div><dt>{k}</dt><dd>{v === null ? '—' : String(v)}</dd></div>
				{/each}
			</dl>
		{/if}
		{#if result.links?.length}
			<div class="links">
				{#each result.links.filter((l) => safe(l.url)) as l (l.url)}
					<a href={l.url} target="_blank" rel="noopener noreferrer">{l.label} ↗</a>
				{/each}
			</div>
		{/if}
	</section>
{:else if error}
	<p class="warn">The script wrote a result file Cue couldn't use: {error}</p>
{/if}

<style>
	.result { border-left: 4px solid var(--muted); }
	.result.ok { border-left-color: var(--ok); }
	.result.warning { border-left-color: var(--warn); }
	.result.error { border-left-color: var(--bad); }
	.result.info { border-left-color: var(--accent); }
	.summary { margin: 0 0 0.5rem; font-size: 1.05rem; font-weight: 600; }
	dl { display: flex; flex-wrap: wrap; gap: 0.5rem 1.5rem; margin: 0; }
	dl div { display: grid; }
	dt { color: var(--muted); font-size: 0.8rem; }
	dd { margin: 0; font-family: var(--mono); }
	.links { display: flex; gap: 1rem; flex-wrap: wrap; margin-top: 0.75rem; }
	.warn { color: var(--warn); }
</style>
