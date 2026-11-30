<script lang="ts">
	import '@xterm/xterm/css/xterm.css';
	import { Terminal } from '@xterm/xterm';
	import { FitAddon } from '@xterm/addon-fit';

	let { runId, live }: { runId: string; live: boolean } = $props();
	let el: HTMLDivElement;
	let status = $state<'connecting' | 'connected' | 'closed' | 'error'>('connecting');

	$effect(() => {
		const term = new Terminal({
			convertEol: false,
			cursorBlink: true,
			fontFamily: getComputedStyle(document.documentElement).getPropertyValue('--mono') || 'monospace',
			fontSize: 13,
			theme: { background: '#0d1117' }
		});
		const fit = new FitAddon();
		term.loadAddon(fit);
		term.open(el);
		fit.fit();

		const proto = location.protocol === 'https:' ? 'wss' : 'ws';
		const ws = new WebSocket(`${proto}://${location.host}/api/v1/runs/${runId}/terminal`);
		ws.binaryType = 'arraybuffer';
		const send = (msg: object) => {
			if (ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify(msg));
		};
		const resize = () => {
			fit.fit();
			send({ type: 'resize', cols: term.cols, rows: term.rows });
		};
		ws.onopen = () => {
			status = 'connected';
			resize();
			term.focus();
		};
		ws.onmessage = (e) => term.write(new Uint8Array(e.data as ArrayBuffer));
		ws.onclose = () => {
			if (status !== 'error') status = 'closed';
			term.options.cursorBlink = false;
		};
		ws.onerror = () => (status = 'error');
		const typed = term.onData((data) => send({ type: 'input', data }));
		const observer = new ResizeObserver(() => resize());
		observer.observe(el);

		return () => {
			observer.disconnect();
			typed.dispose();
			ws.close();
			term.dispose();
		};
	});
</script>

<div class="wrap">
	<div class="bar">
		<span class="dot {status}"></span>
		{#if status === 'connecting'}Connecting…{:else if status === 'connected'}{live ? 'Live terminal: type to interact (Ctrl-C interrupts)' : 'Replay of the session'}{:else if status === 'closed'}{live ? 'Disconnected' : 'Session ended'}{:else}Couldn't open the terminal (you may lack the run_interactive permission){/if}
	</div>
	<div class="term-host" bind:this={el} data-testid="terminal"></div>
</div>

<style>
	.wrap { border-radius: var(--radius); overflow: hidden; border: 1px solid var(--border); }
	.bar { display: flex; align-items: center; gap: 0.5rem; padding: 0.35rem 0.75rem; font-size: 0.8rem; color: var(--muted); background: var(--surface-2); }
	.dot { width: 0.5rem; height: 0.5rem; border-radius: 50%; background: var(--muted); }
	.dot.connected { background: var(--ok); }
	.dot.error { background: var(--bad); }
	.term-host { height: 28rem; padding: 0.25rem; background: #0d1117; }
</style>
