<script lang="ts">
	import { api, ApiError, type Session, type Token } from '$lib/api';
	import { relativeTime } from '$lib/format';
	import { session } from '$lib/session.svelte';
	import Subscriptions from '$lib/Subscriptions.svelte';

	let tokens = $state<Token[]>([]);
	let sessions = $state<Session[]>([]);
	let error = $state('');
	let name = $state('');
	let days = $state(90);
	let created = $state<{ name: string; token: string } | null>(null);
	let copied = $state(false);

	const canTokens = $derived(session.me?.kind === 'session' || session.me?.kind === 'proxy');

	function fail(e: unknown) {
		error = e instanceof ApiError ? e.detail || e.title : String(e);
	}

	async function refresh() {
		if (!canTokens) return;
		try {
			tokens = (await api.tokens()).items;
			sessions = (await api.sessions()).items;
		} catch (e) {
			fail(e);
		}
	}

	$effect(() => {
		refresh();
	});

	async function create(e: SubmitEvent) {
		e.preventDefault();
		error = '';
		try {
			const t = await api.createToken(name.trim(), days);
			created = { name: t.name, token: t.token };
			copied = false;
			name = '';
			await refresh();
		} catch (err) {
			fail(err);
		}
	}

	async function revoke(t: Token) {
		if (!confirm(`Revoke token "${t.name}"? Anything using it will stop working.`)) return;
		await api.revokeToken(t.id).catch(fail);
		await refresh();
	}

	async function endSession(s: Session) {
		await api.revokeSession(s.id).catch(fail);
		await refresh();
	}

	async function copy() {
		if (!created) return;
		await navigator.clipboard.writeText(created.token);
		copied = true;
	}

	const fmtDate = (ms: number | null) => (ms ? new Date(ms).toLocaleDateString() : 'never');
	const status = (t: Token) => (t.revoked_at ? 'revoked' : t.expires_at && t.expires_at <= Date.now() ? 'expired' : 'active');
</script>

<svelte:head><title>Profile · cue</title></svelte:head>

{#if session.me}
	<h1>{session.me.display_name ?? session.me.user}</h1>
	<p class="muted">
		Signed in as <strong>{session.me.user}</strong> via {session.me.kind}{#if session.me.admin} · administrator{/if}
		{#if session.me.groups.length}· groups: {#each session.me.groups as g (g)}<span class="tag">{g}</span> {/each}{/if}
	</p>

	{#if error}<div class="banner error">{error}</div>{/if}

	{#if canTokens}
		<section class="card">
			<h2>API tokens</h2>
			<p class="muted">Tokens act as you, with your current permissions. Send them as <code>Authorization: Bearer &lt;token&gt;</code>.</p>

			{#if created}
				<div class="banner created">
					<p>Token <strong>{created.name}</strong> created. Copy it now: it won't be shown again.</p>
					<div class="row">
						<code class="mono secret">{created.token}</code>
						<button onclick={copy}>{copied ? 'Copied' : 'Copy'}</button>
						<button onclick={() => (created = null)}>Done</button>
					</div>
				</div>
			{/if}

			<form class="row" onsubmit={create}>
				<input placeholder="Token name, e.g. ci-deploy" bind:value={name} required maxlength="100" />
				<label class="row days">Expires in <input type="number" min="1" bind:value={days} /> days</label>
				<button type="submit" class="primary">Create token</button>
			</form>

			{#if tokens.length}
				<table>
					<thead><tr><th>Name</th><th>ID</th><th>Created</th><th>Expires</th><th>Last used</th><th>Status</th><th></th></tr></thead>
					<tbody>
						{#each tokens as t (t.id)}
							<tr class:dim={status(t) !== 'active'}>
								<td>{t.name}</td>
								<td class="mono">{t.id}</td>
								<td>{fmtDate(t.created_at)}</td>
								<td>{fmtDate(t.expires_at)}</td>
								<td>{t.last_used_at ? relativeTime(t.last_used_at) : 'never'}</td>
								<td>{status(t)}</td>
								<td>{#if status(t) === 'active'}<button onclick={() => revoke(t)}>Revoke</button>{/if}</td>
							</tr>
						{/each}
					</tbody>
				</table>
			{:else}
				<p class="muted">No tokens yet.</p>
			{/if}
		</section>
	{/if}

	{#if canTokens}<Subscriptions />{/if}

	{#if sessions.length}
		<section class="card">
			<h2>Sessions</h2>
			<table>
				<thead><tr><th>Started</th><th>Last active</th><th>IP</th><th>Browser</th><th></th></tr></thead>
				<tbody>
					{#each sessions as s (s.id)}
						<tr>
							<td>{relativeTime(s.created_at)}</td>
							<td>{relativeTime(s.last_seen_at)}</td>
							<td class="mono">{s.ip ?? '—'}</td>
							<td class="ua" title={s.user_agent ?? ''}>{s.user_agent ?? '—'}</td>
							<td>{#if s.current}<span class="tag">this browser</span>{:else}<button onclick={() => endSession(s)}>End</button>{/if}</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</section>
	{/if}
{/if}

<style>
	h1 { margin-bottom: 0.25rem; }
	section { margin-top: 1.25rem; }
	h2 { margin: 0 0 0.25rem; font-size: 1.05rem; }
	form { margin: 1rem 0; gap: 0.75rem; flex-wrap: wrap; }
	form input:not([type='number']) { flex: 1; min-width: 12rem; }
	.days { gap: 0.4rem; font-size: 0.85rem; color: var(--muted); white-space: nowrap; }
	.days input { width: 5rem; }
	table { width: 100%; border-collapse: collapse; font-size: 0.85rem; }
	th { text-align: left; color: var(--muted); font-weight: 500; }
	th, td { padding: 0.45rem 0.5rem; border-bottom: 1px solid var(--border); }
	tr.dim td { color: var(--muted); }
	.ua { max-width: 18rem; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
	.created p { margin: 0 0 0.5rem; }
	.created .row { gap: 0.5rem; flex-wrap: wrap; }
	.secret { word-break: break-all; padding: 0.3rem 0.5rem; background: var(--bg); border-radius: 4px; }
	@media (max-width: 640px) {
		table { display: block; overflow-x: auto; }
	}
</style>
