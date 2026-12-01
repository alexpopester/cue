<script lang="ts">
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { api, ApiError, shellQuote, type Run } from '$lib/api';
	import { AnsiParser, type Segment } from '$lib/ansi';
	import { duration, isActive, triggerLabel } from '$lib/format';
	import ResultCard from '$lib/ResultCard.svelte';
	import ArtifactList from '$lib/ArtifactList.svelte';
	import Terminal from '$lib/Terminal.svelte';
	import StateBadge from '$lib/StateBadge.svelte';

	type Stream = 'stdout' | 'stderr' | 'system' | 'pty';
	type Line = { stream: Stream; ts: number; segs: Segment[]; open: boolean };

	const MAX_LINES = 5000;
	const id = $derived(page.params.id ?? '');
	let run = $state<Run | null>(null);
	let loadError = $state('');
	let lines = $state<Line[]>([]);
	let dropped = $state(0);
	let show = $state({ stdout: true, stderr: true, system: true });
	let timestamps = $state(false);
	let follow = $state(true);
	let now = $state(Date.now());
	let actionError = $state('');
	let termEl: HTMLElement | undefined = $state();

	function append(stream: Stream, ts: number, text: string, parser: AnsiParser) {
		for (const seg of parser.push(text)) {
			const parts = seg.text.split('\n');
			parts.forEach((part, i) => {
				let last = lines[lines.length - 1];
				if (!last || !last.open || last.stream !== stream) {
					last = { stream, ts, segs: [], open: true };
					lines.push(last);
				}
				if (part) last.segs.push({ text: part, cls: seg.cls });
				if (i < parts.length - 1) last.open = false;
			});
		}
		if (lines.length > MAX_LINES) {
			dropped += lines.length - MAX_LINES;
			lines.splice(0, lines.length - MAX_LINES);
		}
	}

	$effect(() => {
		const rid = id;
		run = null;
		lines = [];
		dropped = 0;
		loadError = '';
		api.run(rid).then((r) => (run = r)).catch((e) => (loadError = e instanceof ApiError && e.status === 404 ? 'Run not found.' : e.message));

		const parsers: Record<string, AnsiParser> = {};
		const es = new EventSource(`/api/v1/runs/${rid}/output`);
		es.addEventListener('output', (ev) => {
			const { s, t, ts } = JSON.parse((ev as MessageEvent).data) as { s: Stream; t: string; ts: number };
			append(s, Math.floor(ts / 1000), t, (parsers[s] ??= new AnsiParser()));
		});
		es.addEventListener('end', (ev) => {
			run = JSON.parse((ev as MessageEvent).data);
			es.close();
		});
		// EventSource reconnects on its own and resumes via Last-Event-ID.
		return () => es.close();
	});

	$effect(() => {
		if (!run || !isActive(run.state)) return;
		const t = setInterval(() => {
			now = Date.now();
			if (run && run.state === 'queued') api.run(run.id).then((r) => (run = r)).catch(() => {});
		}, 1000);
		return () => clearInterval(t);
	});

	$effect(() => {
		void lines.length;
		if (follow && termEl) queueMicrotask(() => termEl && (termEl.scrollTop = termEl.scrollHeight));
	});

	function onScroll() {
		if (!termEl) return;
		follow = termEl.scrollHeight - termEl.scrollTop - termEl.clientHeight < 40;
	}

	async function act(kind: 'stop' | 'kill') {
		if (!run) return;
		actionError = '';
		try {
			run = await (kind === 'stop' ? api.stop(run.id) : api.kill(run.id));
		} catch (e) {
			actionError = e instanceof Error ? e.message : String(e);
		}
	}

	async function retry() {
		if (!run) return;
		actionError = '';
		try {
			const r = await api.retry(run.id);
			await goto(`/runs/${r.id}`);
		} catch (e) {
			actionError = e instanceof ApiError ? e.detail || e.title : String(e);
		}
	}

	const elapsed = $derived(run?.started_at ? (run.ended_at ?? now) - run.started_at : null);
	const rerunHref = $derived.by(() => {
		if (!run) return '#';
		const q = new URLSearchParams();
		for (const [k, v] of Object.entries(run.params)) {
			if (v === '••••') continue;
			if (Array.isArray(v)) v.forEach((x) => q.append(k, String(x)));
			else if (v !== null && v !== undefined) q.append(k, String(v));
		}
		return `/scripts/${run.script_id}?${q}`;
	});
	const visibleLines = $derived(lines.filter((l) => l.stream === 'pty' || show[l.stream as 'stdout' | 'stderr' | 'system']));
	const fmtTime = (ms: number) => new Date(ms).toLocaleTimeString([], { hour12: false });
</script>

<svelte:head><title>{run ? `${run.script_name} · ${run.state}` : 'Run'} · Cue</title></svelte:head>

{#if loadError}
	<p class="error">{loadError}</p>
	<a href="/runs">← History</a>
{:else if run}
	<div class="row head">
		<div>
			<a href="/scripts/{run.script_id}" class="muted small">← {run.script_name}</a>
			<h1 class="row"><span>Run</span> <code class="rid">{run.id}</code> <StateBadge state={run.state} /></h1>
		</div>
		<span class="spacer"></span>
		{#if isActive(run.state) && run.can_stop !== false}
			<button onclick={() => act('stop')}>{run.state === 'queued' ? 'Cancel' : 'Stop'}</button>
			{#if run.state !== 'queued'}<button class="danger" onclick={() => act('kill')}>Kill</button>{/if}
		{:else if !isActive(run.state)}
			<button onclick={retry} title="Start it again now with the same parameters">Retry</button>
			<a class="btn primary" href={rerunHref}>Run again</a>
		{/if}
	</div>
	{#if actionError}<p class="error">{actionError}</p>{/if}

	<ResultCard result={run.result} error={run.result_error} />

	<div class="meta card">
		<div><span class="muted">Duration</span><strong>{duration(elapsed)}</strong></div>
		<div><span class="muted">Exit</span><strong>{run.exit_code ?? (run.signal ? `signal ${run.signal}` : '—')}</strong></div>
		<div><span class="muted">Started</span><strong>{run.started_at ? new Date(run.started_at).toLocaleString() : 'not yet'}</strong></div>
		<div><span class="muted">By</span><strong>{run.user} · {triggerLabel(run.trigger)}</strong></div>
		{#if Object.keys(run.params).length}
			<div class="wide">
				<span class="muted">Parameters</span>
				<div class="params">
					{#each Object.entries(run.params) as [k, v] (k)}<span><code>{k}</code>={Array.isArray(v) ? v.join(', ') : String(v)}</span>{/each}
				</div>
			</div>
		{/if}
		<div class="wide"><span class="muted">Command</span><code class="cmd">{shellQuote(run.display_argv)}</code></div>
		{#if run.error}<div class="wide error">{run.error}</div>{/if}
		{#if run.truncated}<div class="wide warn">Output was truncated at the script's max_output limit.</div>{/if}
	</div>

	<ArtifactList runId={run.id} active={isActive(run.state)} />

	{#if run.interactive}
		<Terminal runId={run.id} live={isActive(run.state)} />
	{:else}
	<div class="row toolbar">
		<label class="check"><input type="checkbox" bind:checked={show.stdout} /> stdout</label>
		<label class="check"><input type="checkbox" bind:checked={show.stderr} /> stderr</label>
		<label class="check"><input type="checkbox" bind:checked={show.system} /> cue</label>
		<label class="check"><input type="checkbox" bind:checked={timestamps} /> timestamps</label>
		<span class="spacer"></span>
		{#if !follow && isActive(run.state)}<button onclick={() => { follow = true; if (termEl) termEl.scrollTop = termEl.scrollHeight; }}>Follow ↓</button>{/if}
		<a href="/api/v1/runs/{run.id}/output" target="_blank" rel="noopener">Raw log</a>
	</div>
	<div class="term" bind:this={termEl} onscroll={onScroll} role="log" aria-live="polite">
		{#if dropped}<div class="line system">… {dropped} earlier lines hidden — open the raw log for everything</div>{/if}
		{#each visibleLines as l, i (i)}
			<div class="line {l.stream}">{#if timestamps}<span class="ts">{fmtTime(l.ts)}</span>{/if}{#each l.segs as s, j (j)}<span class={s.cls}>{s.text}</span>{/each}</div>
		{:else}
			<div class="line system">{run.state === 'queued' ? 'Waiting for a free slot…' : isActive(run.state) ? 'Waiting for output…' : 'No output.'}</div>
		{/each}
	</div>
	{/if}
{:else}
	<p class="muted">Loading…</p>
{/if}

<style>
	.small { font-size: 0.85rem; }
	.head h1 { gap: 0.6rem; }
	.rid { font-size: 0.9rem; color: var(--muted); font-weight: 400; }
	.meta { display: grid; grid-template-columns: repeat(auto-fit, minmax(160px, 1fr)); gap: 0.9rem 1.5rem; margin: 1rem 0; }
	.meta > div { display: flex; flex-direction: column; gap: 0.15rem; min-width: 0; }
	.meta span.muted { font-size: 0.75rem; text-transform: uppercase; letter-spacing: 0.04em; }
	.meta .wide { grid-column: 1 / -1; }
	.params { display: flex; flex-wrap: wrap; gap: 0.3rem 1rem; font-size: 0.9rem; }
	.cmd { white-space: pre-wrap; word-break: break-all; }
	.warn { color: var(--warn); }
	.toolbar { margin-bottom: 0.5rem; font-size: 0.88rem; gap: 1rem; }
	.check { display: flex; gap: 0.35rem; align-items: center; }
	.term { height: min(65vh, 720px); }
</style>
