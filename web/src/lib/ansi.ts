// Streaming ANSI → styled segments. Handles SGR colors (16-color + bold/dim/
// italic/underline), drops other control sequences, collapses \r rewrites,
// and carries partial escape sequences across chunks.

export type Segment = { text: string; cls: string };

type Style = { fg: number | null; bg: number | null; b: boolean; dim: boolean; i: boolean; u: boolean };

const blank = (): Style => ({ fg: null, bg: null, b: false, dim: false, i: false, u: false });

function classes(s: Style): string {
	const c: string[] = [];
	if (s.b) c.push('b');
	if (s.dim) c.push('dim');
	if (s.i) c.push('i');
	if (s.u) c.push('u');
	if (s.fg !== null) c.push(`fg${s.fg}`);
	if (s.bg !== null) c.push(`bg${s.bg}`);
	return c.join(' ');
}

export class AnsiParser {
	private style: Style = blank();
	private pending = '';

	push(chunk: string): Segment[] {
		let input = this.pending + chunk;
		this.pending = '';
		// Hold back an incomplete escape sequence at the end.
		const lastEsc = input.lastIndexOf('\x1b');
		if (lastEsc !== -1 && !/^\x1b(\[[0-9;?]*[ -/]*[@-~]|[^[])/.test(input.slice(lastEsc))) {
			this.pending = input.slice(lastEsc);
			input = input.slice(0, lastEsc);
		}
		// Collapse carriage-return rewrites within each line (progress bars).
		input = input
			.split('\n')
			.map((line) => {
				const parts = line.split('\r');
				return parts.length > 1 ? (parts.filter((p) => p !== '').pop() ?? '') : line;
			})
			.join('\n');

		const out: Segment[] = [];
		const emit = (text: string) => {
			if (!text) return;
			const cls = classes(this.style);
			const last = out[out.length - 1];
			if (last && last.cls === cls) last.text += text;
			else out.push({ text, cls });
		};
		const re = /\x1b\[([0-9;?]*)([ -/]*)([@-~])|\x1b[^[]/g;
		let pos = 0;
		for (let m = re.exec(input); m; m = re.exec(input)) {
			emit(input.slice(pos, m.index));
			pos = re.lastIndex;
			if (m[3] === 'm' && !m[1].includes('?')) this.sgr(m[1]);
		}
		emit(input.slice(pos));
		return out;
	}

	private sgr(params: string) {
		const codes = params === '' ? [0] : params.split(';').map((n) => parseInt(n, 10) || 0);
		for (let k = 0; k < codes.length; k++) {
			const c = codes[k];
			const s = this.style;
			if (c === 0) this.style = blank();
			else if (c === 1) s.b = true;
			else if (c === 2) s.dim = true;
			else if (c === 3) s.i = true;
			else if (c === 4) s.u = true;
			else if (c === 22) s.b = s.dim = false;
			else if (c === 23) s.i = false;
			else if (c === 24) s.u = false;
			else if (c >= 30 && c <= 37) s.fg = c - 30;
			else if (c === 39) s.fg = null;
			else if (c >= 40 && c <= 47) s.bg = c - 40;
			else if (c === 49) s.bg = null;
			else if (c >= 90 && c <= 97) s.fg = c - 90 + 8;
			else if (c >= 100 && c <= 107) s.bg = c - 100 + 8;
			else if ((c === 38 || c === 48) && codes[k + 1] === 5) k += 2; // 256-color: ignored
			else if ((c === 38 || c === 48) && codes[k + 1] === 2) k += 4; // truecolor: ignored
		}
	}
}
