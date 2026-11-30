import adapter from '@sveltejs/adapter-static';
import { sveltekit } from '@sveltejs/kit/vite';
import { defineConfig } from 'vite';

export default defineConfig({
	plugins: [
		sveltekit({
			// SPA mode: the Rust server serves index.html for every non-asset route.
			adapter: adapter({ fallback: 'index.html' }),
			alias: { $lib: 'src/lib' }
		})
	],
	server: {
		// `just dev-server` runs the API on 7070.
		proxy: { '/api': { target: 'http://127.0.0.1:7070', ws: true }, '/healthz': 'http://127.0.0.1:7070' }
	}
});
