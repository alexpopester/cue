// Small pure helpers shared by pages (unit-tested with node --test).

export type RunState =
	| 'pending' | 'queued' | 'starting' | 'running' | 'succeeded' | 'failed'
	| 'stopped' | 'killed' | 'timed_out' | 'lost' | 'cancelled' | 'skipped';

export function duration(ms: number | null | undefined): string {
	if (ms === null || ms === undefined || ms < 0) return '—';
	if (ms < 1000) return `${Math.round(ms)}ms`;
	const s = ms / 1000;
	if (s < 60) return `${Number(s.toFixed(1))}s`;
	const m = Math.floor(s / 60);
	if (m < 60) return `${m}m ${Math.floor(s % 60)}s`;
	return `${Math.floor(m / 60)}h ${m % 60}m`;
}

export function stateTone(s: string): 'ok' | 'bad' | 'live' | 'muted' {
	if (s === 'succeeded') return 'ok';
	if (s === 'failed' || s === 'timed_out' || s === 'lost') return 'bad';
	if (s === 'running' || s === 'starting' || s === 'queued' || s === 'pending') return 'live';
	return 'muted';
}

export function isActive(s: string): boolean {
	return ['pending', 'queued', 'starting', 'running'].includes(s);
}

export function stateLabel(s: string): string {
	return s.replace('_', ' ');
}

export function relativeTime(ms: number, now = Date.now()): string {
	const d = Math.round((now - ms) / 1000);
	if (d < 45) return 'just now';
	if (d < 3600) return `${Math.round(d / 60)}m ago`;
	if (d < 86400) return `${Math.round(d / 3600)}h ago`;
	return new Date(ms).toLocaleDateString();
}

type ParamLike = { name: string; type: string };

/** URL query → initial form values (secrets are never prefilled). */
export function prefillFromQuery(
	params: ParamLike[],
	q: Pick<URLSearchParams, "has" | "get" | "getAll">
): Record<string, unknown> {
	const out: Record<string, unknown> = {};
	for (const p of params) {
		if (p.type === 'secret' || !q.has(p.name)) continue;
		if (p.type === 'multi_choice') out[p.name] = q.getAll(p.name);
		else if (p.type === 'bool') out[p.name] = q.get(p.name) === 'true';
		else out[p.name] = q.get(p.name);
	}
	return out;
}

/** Form values → shareable query string (secrets omitted). */
export function toQuery(params: ParamLike[], values: Record<string, unknown>): string {
	const q = new URLSearchParams();
	for (const p of params) {
		const v = values[p.name];
		if (p.type === 'secret' || v === undefined || v === null || v === '') continue;
		if (Array.isArray(v)) v.forEach((x) => q.append(p.name, String(x)));
		else q.append(p.name, String(v));
	}
	return q.toString();
}

/** A post-login redirect target: same-origin paths only (no open redirects). */
export function safeNext(next: string | null | undefined): string {
	if (!next || !next.startsWith('/') || next.startsWith('//') || next.startsWith('/\\')) return '/';
	if (next === '/login' || next.startsWith('/login?')) return '/';
	return next;
}

/** The login URL that returns to `pathname + search` afterwards. */
export function loginPath(pathname: string, search: string): string {
	const next = pathname === '/login' ? safeNext(new URLSearchParams(search).get('next')) : safeNext(pathname + search);
	return next === '/' ? '/login' : `/login?next=${encodeURIComponent(next)}`;
}

/** Full-page link that starts an OIDC login and returns to `next`. */
export function oidcLoginHref(next: string): string {
	const safe = safeNext(next);
	return safe === '/' ? '/api/v1/auth/oidc/login' : `/api/v1/auth/oidc/login?next=${encodeURIComponent(safe)}`;
}
