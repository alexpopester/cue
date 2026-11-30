<script lang="ts">
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { api, ApiError, shellQuote, type Param, type Resolution, type ScriptDetail } from '$lib/api';
	import { prefillFromQuery, toQuery } from '$lib/format';
	import ScheduleForm from '$lib/ScheduleForm.svelte';

	const id = $derived(page.params.id ?? '');
	let script = $state<ScriptDetail | null>(null);
	let loadError = $state('');
	let values = $state<Record<string, unknown>>({});
	let res = $state<Resolution | null>(null);
	let resolving = $state(false);
	let submitting = $state(false);
	let submitError = $state('');
	let serverErrors = $state<Record<string, string>>({});
	let touched = $state<Record<string, boolean>>({});
	let copied = $state(false);
	const canRun = $derived(script?.permissions?.includes('run') ?? false);

	$effect(() => {
		const sid = id;
		script = null;
		loadError = '';
		api.script(sid)
			.then((s) => {
				script = s;
				const initial: Record<string, unknown> = {};
				for (const p of s.params) if (p.default !== null && p.default !== undefined) initial[p.name] = p.default;
				values = { ...initial, ...prefillFromQuery(s.params, page.url.searchParams) };
			})
			.catch((e) => (loadError = e instanceof ApiError && e.status === 404 ? 'Script not found.' : e.message));
	});

	// Debounced live resolution whenever values change.
	let seq = 0;
	$effect(() => {
		if (!script || !canRun) return;
		const snapshot = $state.snapshot(values);
		const mine = ++seq;
		resolving = true;
		const t = setTimeout(async () => {
			try {
				const r = await api.resolve(script!.id, snapshot);
				if (mine === seq) res = r;
			} catch {
				/* keep last resolution */
			} finally {
				if (mine === seq) resolving = false;
			}
		}, 200);
		return () => clearTimeout(t);
	});

	const groups = $derived.by(() => {
		const m = new Map<string, Param[]>();
		for (const p of script?.params ?? []) m.set(p.group ?? '', [...(m.get(p.group ?? '') ?? []), p]);
		return [...m.entries()];
	});

	const visible = (p: Param) => res?.fields[p.name]?.visible ?? !p.visible_if;
	const options = (p: Param) => res?.fields[p.name]?.options ?? p.options ?? [];
	const fieldError = (p: Param) => serverErrors[p.name] ?? (touched[p.name] ? res?.errors[p.name] : res?.fields[p.name]?.error && res.errors[p.name] !== 'required' ? res.errors[p.name] : undefined);

	function setValue(name: string, v: unknown) {
		values[name] = v;
		touched[name] = true;
		delete serverErrors[name];
	}

	// file params: the file is uploaded as soon as it's picked; the value is the upload id.
	let uploads = $state<Record<string, { name: string; size: number } | 'uploading'>>({});
	const fmtSize = (n: number) => (n >= 1 << 20 ? `${(n / (1 << 20)).toFixed(1)} MB` : n >= 1024 ? `${(n / 1024).toFixed(1)} KB` : `${n} bytes`);

	async function pickFile(p: Param, input: HTMLInputElement) {
		const file = input.files?.[0];
		setValue(p.name, undefined);
		delete uploads[p.name];
		if (!file || !script) return;
		if (p.max_bytes !== undefined && file.size > p.max_bytes) {
			serverErrors[p.name] = `File too large (limit ${fmtSize(p.max_bytes)})`;
			input.value = '';
			return;
		}
		uploads[p.name] = 'uploading';
		try {
			const up = await api.upload(script.id, p.name, file);
			uploads[p.name] = { name: up.name, size: up.size };
			setValue(p.name, up.id);
		} catch (err) {
			delete uploads[p.name];
			input.value = '';
			serverErrors[p.name] = err instanceof ApiError ? err.detail || err.title : String(err);
		}
	}

	function toggleMulti(name: string, value: string, on: boolean) {
		const cur = Array.isArray(values[name]) ? (values[name] as string[]) : [];
		setValue(name, on ? [...cur, value] : cur.filter((x) => x !== value));
	}

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		if (!script) return;
		submitting = true;
		submitError = '';
		for (const p of script.params) touched[p.name] = true;
		try {
			const run = await api.startRun(script.id, $state.snapshot(values));
			await goto(`/runs/${run.id}`);
		} catch (err) {
			if (err instanceof ApiError) {
				serverErrors = err.errors;
				submitError = Object.keys(err.errors).length ? 'Some parameters need attention.' : err.detail || err.title;
			} else submitError = String(err);
		} finally {
			submitting = false;
		}
	}

	async function copyLink() {
		if (!script) return;
		const q = toQuery(script.params, $state.snapshot(values));
		await navigator.clipboard?.writeText(`${location.origin}/scripts/${script.id}${q ? `?${q}` : ''}`);
		copied = true;
		setTimeout(() => (copied = false), 1500);
	}

	const inputId = (p: Param) => `param-${p.name}`;
	const str = (v: unknown) => (v === undefined || v === null ? '' : String(v));
</script>

<svelte:head><title>{script?.name ?? 'Script'} · Cue</title></svelte:head>

{#if loadError}
	<p class="error">{loadError}</p>
	<a href="/">← All scripts</a>
{:else if !script}
	<p class="muted">Loading…</p>
{:else}
	<div class="row">
		<div>
			<a href="/" class="muted small">← Scripts</a>
			<h1>{script.name}</h1>
			{#if script.description}<p class="muted desc">{script.description}</p>{/if}
		</div>
		<span class="spacer"></span>
		<a class="btn" href="/runs?script={script.id}">History</a>
	</div>

	<form class="card form" onsubmit={submit} novalidate>
		{#if script.params.length === 0}
			<p class="muted">This script takes no parameters.</p>
		{/if}
		{#each groups as [group, params] (group)}
			<fieldset>
				{#if group}<legend>{group}</legend>{/if}
				{#each params as p (p.name)}
					{#if visible(p)}
						<div class="field" class:invalid={fieldError(p)}>
							{#if p.type === 'bool'}
								<label class="check">
									<input type="checkbox" id={inputId(p)} checked={values[p.name] === true} onchange={(e) => setValue(p.name, e.currentTarget.checked)} />
									<span>{p.label ?? p.name}</span>
								</label>
							{:else}
								<label for={inputId(p)}>
									{p.label ?? p.name}
									{#if p.required}<span class="req" title="required">*</span>{/if}
									{#if p.dynamic && resolving}<span class="muted small"> · loading options…</span>{/if}
								</label>
								{#if p.type === 'text' && p.multiline}
									<textarea id={inputId(p)} value={str(values[p.name])} oninput={(e) => setValue(p.name, e.currentTarget.value)}></textarea>
								{:else if p.type === 'text'}
									<input id={inputId(p)} type="text" value={str(values[p.name])} oninput={(e) => setValue(p.name, e.currentTarget.value)} />
								{:else if p.type === 'secret'}
									<input id={inputId(p)} type="password" autocomplete="off" value={str(values[p.name])} oninput={(e) => setValue(p.name, e.currentTarget.value)} />
								{:else if p.type === 'int' || p.type === 'float'}
									<input id={inputId(p)} type="number" step={p.type === 'int' ? 1 : 'any'} min={p.min ?? undefined} max={p.max ?? undefined} value={str(values[p.name])} oninput={(e) => setValue(p.name, e.currentTarget.value)} />
								{:else if p.type === 'date'}
									<input id={inputId(p)} type="date" value={str(values[p.name])} oninput={(e) => setValue(p.name, e.currentTarget.value)} />
								{:else if p.type === 'datetime'}
									<input id={inputId(p)} type="datetime-local" value={str(values[p.name])} oninput={(e) => setValue(p.name, e.currentTarget.value)} />
								{:else if p.type === 'choice' && p.allow_custom}
									<input id={inputId(p)} list="{inputId(p)}-list" value={str(values[p.name])} oninput={(e) => setValue(p.name, e.currentTarget.value)} />
									<datalist id="{inputId(p)}-list">
										{#each options(p) as o (o.value)}<option value={o.value}>{o.label ?? o.value}</option>{/each}
									</datalist>
								{:else if p.type === 'choice' || p.type === 'path'}
									<select id={inputId(p)} value={str(values[p.name])} onchange={(e) => setValue(p.name, e.currentTarget.value)}>
										<option value="">— select —</option>
										{#each options(p) as o (o.value)}<option value={o.value}>{o.label ?? o.value}</option>{/each}
									</select>
								{:else if p.type === 'file'}
									<input id={inputId(p)} type="file" accept={p.accept?.length ? p.accept.join(',') : undefined} disabled={!canRun} onchange={(e) => pickFile(p, e.currentTarget)} />
									{#if uploads[p.name] === 'uploading'}
										<span class="muted small">Uploading…</span>
									{:else if uploads[p.name]}
										{@const u = uploads[p.name] as { name: string; size: number }}
										<span class="muted small" data-testid="uploaded">Uploaded {u.name} ({fmtSize(u.size)})</span>
									{/if}
								{:else if p.type === 'multi_choice'}
									<div class="multi" id={inputId(p)}>
										{#each options(p) as o (o.value)}
											<label class="check">
												<input type="checkbox" checked={Array.isArray(values[p.name]) && (values[p.name] as string[]).includes(o.value)} onchange={(e) => toggleMulti(p.name, o.value, e.currentTarget.checked)} />
												<span>{o.label ?? o.value}</span>
											</label>
										{:else}
											<span class="muted small">No options available.</span>
										{/each}
									</div>
								{/if}
							{/if}
							{#if p.description}<p class="help muted">{p.description}</p>{/if}
							{#if fieldError(p)}<p class="error">{fieldError(p)}</p>{/if}
						</div>
					{/if}
				{/each}
			</fieldset>
		{/each}

		{#if res}
			<div class="preview">
				<span class="muted small">Command</span>
				<pre class="mono">{shellQuote(res.preview)}</pre>
			</div>
		{/if}

		{#if submitError}<p class="error">{submitError}</p>{/if}
		<div class="row">
			{#if !canRun}<span class="muted">You can view this script but not run it.</span>{/if}
			<button type="submit" class="primary" disabled={submitting || !canRun || Object.values(uploads).includes('uploading')}>{submitting ? 'Starting…' : 'Run'}</button>
			<button type="button" onclick={copyLink}>{copied ? 'Copied' : 'Copy link'}</button>
		</div>
	</form>
	<ScheduleForm {script} values={values} />
{/if}

<style>
	.small { font-size: 0.85rem; }
	.desc { margin: 0.2rem 0 0; }
	.form { margin-top: 1.25rem; display: flex; flex-direction: column; gap: 1rem; max-width: 760px; }
	fieldset { border: 0; padding: 0; margin: 0; display: flex; flex-direction: column; gap: 1rem; }
	legend { font-weight: 600; margin-bottom: 0.5rem; padding: 0; }
	.field { display: flex; flex-direction: column; gap: 0.3rem; }
	.field > label { font-weight: 500; font-size: 0.92rem; }
	.field.invalid input, .field.invalid select, .field.invalid textarea { border-color: var(--bad); }
	.req { color: var(--bad); margin-left: 0.15rem; }
	.check { display: flex; gap: 0.5rem; align-items: center; font-weight: 500; }
	.multi { display: flex; flex-direction: column; gap: 0.3rem; padding: 0.4rem 0; }
	.multi .check { font-weight: 400; }
	.help, .error { margin: 0; font-size: 0.82rem; }
	.preview pre { margin: 0.25rem 0 0; padding: 0.6rem 0.8rem; background: var(--surface-2); border-radius: 6px; overflow-x: auto; white-space: pre-wrap; word-break: break-all; }
</style>
