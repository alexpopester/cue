<script lang="ts">
	import { api, type Artifacts } from './api';
	import { formatBytes, previewKind } from './format';

	let { runId, active }: { runId: string; active: boolean } = $props();
	let data = $state<Artifacts | null>(null);
	let open = $state<string | null>(null);
	let text = $state('');
	let copied = $state<string | null>(null);

	$effect(() => {
		// Refresh when the run finishes (artifacts appear at the end).
		void active;
		api.artifacts(runId).then((d) => (data = d)).catch(() => (data = null));
	});

	const missing = $derived((data?.declared ?? []).filter((d) => !d.found));

	async function toggle(path: string, mime: string) {
		if (open === path) {
			open = null;
			return;
		}
		open = path;
		text = '';
		if (previewKind(mime) === 'text') {
			const r = await fetch(api.artifactUrl(runId, path));
			const t = await r.text();
			text = t.length > 100_000 ? t.slice(0, 100_000) + '\n… (truncated; download for the rest)' : t;
		}
	}

	async function share(path: string) {
		const { url } = await api.link(runId, path);
		await navigator.clipboard.writeText(new URL(url, location.origin).toString());
		copied = path;
		setTimeout(() => (copied = null), 2000);
	}
</script>

{#if data && (data.items.length || missing.length)}
	<section class="card">
		<h2>Artifacts</h2>
		<ul>
			{#each data.items as a (a.path)}
				<li>
					<div class="row">
						{#if previewKind(a.mime) === 'link'}
							<a class="mono" href={api.artifactUrl(runId, a.path)} target="_blank" rel="noopener">{a.path}</a>
						{:else}
							<button class="link mono" onclick={() => toggle(a.path, a.mime)}>{open === a.path ? '▾' : '▸'} {a.path}</button>
						{/if}
						<span class="muted">{formatBytes(a.size)}</span>
						<span class="spacer"></span>
						<a href={api.artifactUrl(runId, a.path)} download>Download</a>
						<button class="link" onclick={() => share(a.path)} title="Copy a link that works without logging in, for 10 minutes">
							{copied === a.path ? 'Copied' : 'Share link'}
						</button>
					</div>
					{#if open === a.path}
						{#if previewKind(a.mime) === 'image'}
							<img src={api.artifactUrl(runId, a.path)} alt={a.path} />
						{:else}
							<pre class="preview">{text || 'Loading…'}</pre>
						{/if}
					{/if}
				</li>
			{/each}
			{#each missing as m (m.pattern)}
				<li class="missing"><span class="mono">{m.pattern}</span> <span class="muted">expected, not produced{active ? ' yet' : ''}</span></li>
			{/each}
		</ul>
	</section>
{/if}

<style>
	h2 { margin: 0 0 0.5rem; font-size: 1rem; }
	ul { list-style: none; margin: 0; padding: 0; }
	li { padding: 0.4rem 0; border-bottom: 1px solid var(--border); }
	li:last-child { border-bottom: none; }
	.row { gap: 0.75rem; flex-wrap: wrap; }
	button.link { background: none; border: none; padding: 0; color: var(--accent); cursor: pointer; font: inherit; }
	button.link.mono { font-family: var(--mono); color: var(--text); }
	img { display: block; max-width: 100%; max-height: 32rem; margin-top: 0.5rem; border-radius: var(--radius); }
	.preview { max-height: 24rem; overflow: auto; margin: 0.5rem 0 0; padding: 0.75rem; background: var(--term-bg); color: var(--term-fg); border-radius: var(--radius); font-size: 0.8rem; white-space: pre-wrap; word-break: break-word; }
	.missing { color: var(--muted); }
	.mono { font-family: var(--mono); }
</style>
