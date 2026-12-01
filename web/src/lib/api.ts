// Typed client for /api/v1 (hand-written types; DESIGN §12, docs/openapi.json).

export type Opt = { value: string; label?: string };

export type Param = {
	name: string;
	type: 'text' | 'secret' | 'int' | 'float' | 'bool' | 'choice' | 'multi_choice' | 'date' | 'datetime' | 'path' | 'file';
	label?: string | null;
	description?: string | null;
	required: boolean;
	default?: unknown;
	group?: string | null;
	visible_if?: Record<string, unknown> | null;
	depends_on: string[];
	dynamic: boolean;
	options?: Opt[];
	multiline?: boolean;
	min?: number | null;
	max?: number | null;
	min_len?: number | null;
	max_len?: number | null;
	pattern?: string | null;
	validate?: string | null;
	allow_custom?: boolean;
	accept?: string[];
	max_bytes?: number;
};

export type Upload = { id: string; name: string; size: number };

export type ScriptSummary = { id: string; name: string; description?: string | null; tags: string[]; group?: string | null };
export type ScriptDetail = ScriptSummary & {
	hash: string;
	timeout_ms: number | null;
	max_concurrent: number | null;
	params: Param[];
	/** What the caller may do with this script (e.g. "run", "view_runs:all"). */
	permissions: string[];
};

export type Field = { visible: boolean; required: boolean; value?: unknown; options?: Opt[]; error?: string };
export type Resolution = { fields: Record<string, Field>; errors: Record<string, string>; preview: string[] };

export type Run = {
	id: string;
	script_id: string;
	script_name: string;
	config_hash: string;
	state: string;
	trigger: string;
	user: string;
	concurrency_key: string | null;
	params: Record<string, unknown>;
	display_argv: string[];
	created_at: number;
	started_at: number | null;
	ended_at: number | null;
	exit_code: number | null;
	signal: number | null;
	truncated: boolean;
	error: string | null;
	/** Whether the caller may stop/kill this run. */
	can_stop?: boolean;
	/** Runs on a PTY with a live terminal. */
	interactive?: boolean;
	/** The result card the script wrote (detail view only). */
	result?: RunResult | null;
	result_error?: string | null;
};

export type RunResult = {
	summary?: string;
	status?: 'ok' | 'warning' | 'error' | 'info';
	fields?: Record<string, string | number | boolean | null>;
	links?: { label: string; url: string }[];
};
export type Artifact = { path: string; size: number; mime: string };
export type Artifacts = { items: Artifact[]; declared: { pattern: string; found: boolean }[] };
export type Schedule = {
	key: string;
	kind: 'file' | 'user';
	id: number | null;
	script: string;
	name: string;
	when: string;
	timezone: string;
	on_missed: 'skip' | 'run_once';
	enabled: boolean;
	params: Record<string, unknown>;
	owner: string;
	can_edit: boolean;
	next_at: number | null;
	last_fired_at: number | null;
	last_run_id: string | null;
	last_error: string | null;
};
export type NewSchedule = { script: string; name?: string; when: string; timezone?: string; params?: Record<string, unknown>; on_missed?: 'skip' | 'run_once' };
export type Storage = {
	runs: number;
	runs_bytes: number;
	database_bytes: number;
	free_bytes: number;
	min_free_bytes: number;
	low_disk: boolean;
	retention: Record<string, number>;
};
export type Delivery = { id: string; at: number; channel: string; event: string; run_id: string; ok: boolean; attempts: number; error: string | null };
export type Subscription = { id: number; user: string; script_id: string; events: string[]; kind: 'ntfy' | 'webhook'; url: string; created_at: number };
export type AuditEvent = { id: number; at: number; actor: string; action: string; target: string | null; detail: unknown };

export type Page<T> = { items: T[]; next_cursor: string | null };
export type ConfigStatus = { scripts: number; errors: { file: string; message: string }[]; loaded_at: number };

export type Me = {
	user: string;
	display_name: string | null;
	kind: 'anonymous' | 'session' | 'token' | 'proxy';
	admin: boolean;
	groups: string[];
	csrf: string;
	auth_mode: AuthMode;
};
export type AuthMode = 'none' | 'local' | 'proxy' | 'oidc';
export type AuthInfo = {
	mode: AuthMode;
	password_login: boolean;
	oidc_login: boolean;
	oidc_display_name: string | null;
	user: Me | null;
};
export type Token = {
	id: string;
	kind: 'personal' | 'service';
	owner: string | null;
	name: string;
	created_at: number;
	expires_at: number | null;
	last_used_at: number | null;
	revoked_at: number | null;
};
export type Session = { id: string; created_at: number; last_seen_at: number; expires_at: number; ip: string | null; user_agent: string | null; current: boolean };

export class ApiError extends Error {
	constructor(
		public status: number,
		public title: string,
		public detail: string,
		public errors: Record<string, string> = {}
	) {
		super(detail || title);
	}
}

let csrf = '-';
let onUnauthorized: (() => void) | null = null;

/** Set after login / session load; sent on every state-changing request. */
export function setCsrf(token: string) {
	csrf = token;
}

/** Called when the API says we're not logged in (except for /auth/*). */
export function setUnauthorizedHandler(fn: () => void) {
	onUnauthorized = fn;
}

async function req<T>(path: string, init?: RequestInit): Promise<T> {
	const method = (init?.method ?? 'GET').toUpperCase();
	const headers: Record<string, string> = { Accept: 'application/json' };
	if (init?.body) headers['Content-Type'] = 'application/json';
	if (method !== 'GET' && method !== 'HEAD') headers['X-CSRF-Token'] = csrf;
	const res = await fetch(`/api/v1${path}`, { ...init, headers, credentials: 'same-origin' });
	const text = await res.text();
	const body = text ? JSON.parse(text) : null;
	if (!res.ok) {
		if (res.status === 401 && !path.startsWith('/auth/')) onUnauthorized?.();
		throw new ApiError(res.status, body?.title ?? res.statusText, body?.detail ?? '', body?.errors ?? {});
	}
	return body as T;
}

const post = <T>(path: string, body: unknown) => req<T>(path, { method: 'POST', body: JSON.stringify(body) });
const del = (path: string) => req<null>(path, { method: 'DELETE' });

export const api = {
	scripts: () => req<{ items: ScriptSummary[] }>('/scripts'),
	script: (id: string) => req<ScriptDetail>(`/scripts/${encodeURIComponent(id)}`),
	resolve: (id: string, values: Record<string, unknown>) => post<Resolution>(`/scripts/${encodeURIComponent(id)}/resolve`, { values }),
	startRun: (script: string, params: Record<string, unknown>) => post<Run>('/runs', { script, params }),
	/** Send a file for a `file` parameter; pass the returned id as its value. */
	upload: async (script: string, param: string, file: File): Promise<Upload> => {
		const q = new URLSearchParams({ param, filename: file.name });
		const res = await fetch(`/api/v1/scripts/${encodeURIComponent(script)}/uploads?${q}`, {
			method: 'POST',
			body: file,
			headers: { Accept: 'application/json', 'Content-Type': 'application/octet-stream', 'X-CSRF-Token': csrf },
			credentials: 'same-origin'
		});
		const text = await res.text();
		const body = text ? JSON.parse(text) : null;
		if (!res.ok) {
			if (res.status === 401) onUnauthorized?.();
			throw new ApiError(res.status, body?.title ?? res.statusText, body?.detail ?? '', body?.errors ?? {});
		}
		return body as Upload;
	},
	runs: (q: Record<string, string | undefined>) => {
		const s = new URLSearchParams();
		for (const [k, v] of Object.entries(q)) if (v) s.set(k, v);
		return req<Page<Run>>(`/runs?${s}`);
	},
	run: (id: string) => req<Run>(`/runs/${id}`),
	stop: (id: string) => post<Run>(`/runs/${id}/stop`, {}),
	kill: (id: string) => post<Run>(`/runs/${id}/kill`, {}),
	retry: (id: string) => post<Run>(`/runs/${id}/retry`, {}),
	configStatus: () => req<ConfigStatus>('/admin/config'),
	authInfo: () => req<AuthInfo>('/auth/info'),
	me: () => req<Me>('/me'),
	login: (username: string, password: string) => post<Me>('/auth/login', { username, password }),
	/** `logout_url` is set when the identity provider's session should end too. */
	logout: () => req<{ logout_url?: string } | null>('/auth/logout', { method: 'POST' }),
	tokens: () => req<{ items: Token[] }>('/me/tokens'),
	createToken: (name: string, expires_days: number) =>
		post<Token & { token: string }>('/me/tokens', { name, expires_days }),
	revokeToken: (id: string) => del(`/me/tokens/${encodeURIComponent(id)}`),
	sessions: () => req<{ items: Session[] }>('/me/sessions'),
	revokeSession: (id: string) => del(`/me/sessions/${encodeURIComponent(id)}`),
	artifacts: (run: string) => req<Artifacts>(`/runs/${run}/artifacts`),
	artifactUrl: (run: string, path: string) => `/api/v1/runs/${run}/artifacts/${path.split('/').map(encodeURIComponent).join('/')}`,
	link: (run: string, path: string) => post<{ url: string; expires_at: number }>(`/runs/${run}/links`, { path }),
	schedules: () => req<{ items: Schedule[] }>('/schedules'),
	createSchedule: (s: NewSchedule) => post<Schedule>('/schedules', s),
	setScheduleEnabled: (id: number, enabled: boolean) => req<Schedule>(`/schedules/${id}`, { method: 'PATCH', body: JSON.stringify({ enabled }) }),
	deleteSchedule: (id: number) => del(`/schedules/${id}`),
	storage: () => req<Storage>('/admin/storage'),
	runRetention: () => post<{ runs: number; artifact_dirs: number; audit: number }>('/admin/retention', {}),
	notifications: () => req<{ items: Delivery[] }>('/admin/notifications'),
	subscriptions: () => req<{ items: Subscription[]; url_prefixes: string[] }>('/me/subscriptions'),
	subscribe: (s: { script: string; events: string[]; kind: string; url: string }) => post<Subscription>('/me/subscriptions', s),
	unsubscribe: (id: number) => del(`/me/subscriptions/${id}`),
	audit: (cursor?: string) => req<Page<AuditEvent>>(`/admin/audit${cursor ? `?cursor=${cursor}` : ''}`)
};

/** Display argv as a copy-pasteable shell line. */
export function shellQuote(argv: string[]): string {
	return argv.map((a) => (/^[\w@%+=:,./-]+$/.test(a) ? a : `'${a.replace(/'/g, `'\\''`)}'`)).join(' ');
}
