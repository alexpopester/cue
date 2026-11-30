<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { api, ApiError } from '$lib/api';
	import { oidcLoginHref, safeNext } from '$lib/format';
	import { session, setMe } from '$lib/session.svelte';

	let username = $state('');
	let password = $state('');
	let error = $state('');
	let busy = $state(false);

	const next = $derived(safeNext(page.url.searchParams.get('next')));
	// Set by the server when an SSO login fails.
	const ssoError = $derived(page.url.searchParams.get('error'));

	// Already logged in (or no auth): nothing to do here.
	$effect(() => {
		if (session.me) goto(next, { replace: true });
	});

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		error = '';
		try {
			setMe(await api.login(username, password));
		} catch (err) {
			error = err instanceof ApiError ? err.detail || err.title : 'Login failed';
			password = '';
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head><title>Log in · cue</title></svelte:head>

<div class="wrap">
	<div class="card">
		<h1>Log in</h1>
		{#if ssoError}<p class="error sso-error" role="alert">{ssoError}</p>{/if}
		{#if session.info?.oidc_login}
			<a class="btn primary sso" href={oidcLoginHref(next)} data-sveltekit-reload>
				Log in with {session.info.oidc_display_name ?? 'single sign-on'}
			</a>
		{:else if session.info?.password_login}
			<form onsubmit={submit}>
				<label>
					Username
					<!-- svelte-ignore a11y_autofocus -->
					<input bind:value={username} autocomplete="username" autofocus required />
				</label>
				<label>
					Password
					<input type="password" bind:value={password} autocomplete="current-password" required />
				</label>
				{#if error}<p class="error" role="alert">{error}</p>{/if}
				<button type="submit" class="primary" disabled={busy}>{busy ? 'Logging in…' : 'Log in'}</button>
			</form>
		{:else if session.info?.mode === 'proxy'}
			<p>Cue gets your identity from the reverse proxy in front of it, but this request arrived without one.</p>
			<p class="muted">Open Cue through your login portal (for example Authelia or oauth2-proxy), or ask an administrator to check <code>auth.proxy.trusted_proxies</code>.</p>
		{:else}
			<p class="muted">Loading…</p>
		{/if}
	</div>
</div>

<style>
	.wrap { display: grid; place-items: center; padding-top: 12vh; }
	.card { width: min(100%, 22rem); }
	h1 { margin: 0 0 1rem; font-size: 1.3rem; }
	form { display: grid; gap: 0.9rem; }
	label { display: grid; gap: 0.3rem; font-size: 0.85rem; font-weight: 500; }
	button { justify-self: start; }
	.error { margin: 0; }
	.sso-error { margin-bottom: 0.9rem; }
	.sso { display: block; text-align: center; }
</style>
