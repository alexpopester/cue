// Who is logged in, shared across pages. Loaded once by the root layout.
import { api, setCsrf, type AuthInfo, type Me } from './api';

export const session = $state<{ info: AuthInfo | null; me: Me | null; loaded: boolean }>({
	info: null,
	me: null,
	loaded: false
});

export function setMe(me: Me | null) {
	session.me = me;
	setCsrf(me?.csrf ?? '-');
}

export async function loadSession(): Promise<AuthInfo> {
	const info = await api.authInfo();
	session.info = info;
	setMe(info.user);
	session.loaded = true;
	return info;
}
