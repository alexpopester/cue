import { test } from 'node:test';
import assert from 'node:assert/strict';
import { AnsiParser } from './ansi.ts';

test('plain text is one unstyled segment', () => {
	const p = new AnsiParser();
	assert.deepEqual(p.push('hello'), [{ text: 'hello', cls: '' }]);
});

test('SGR colors and bold produce classes, reset clears them', () => {
	const p = new AnsiParser();
	const segs = p.push('\x1b[1;31merror\x1b[0m ok');
	assert.deepEqual(segs, [
		{ text: 'error', cls: 'b fg1' },
		{ text: ' ok', cls: '' }
	]);
});

test('bright and background colors', () => {
	const p = new AnsiParser();
	assert.deepEqual(p.push('\x1b[92;44mx'), [{ text: 'x', cls: 'fg10 bg4' }]);
});

test('escape sequences split across chunks are reassembled', () => {
	const p = new AnsiParser();
	assert.deepEqual(p.push('a\x1b[3'), [{ text: 'a', cls: '' }]);
	assert.deepEqual(p.push('2mb'), [{ text: 'b', cls: 'fg2' }]);
});

test('non-SGR control sequences are dropped, not printed', () => {
	const p = new AnsiParser();
	assert.deepEqual(p.push('x\x1b[2Ky\x1b[?25l'), [{ text: 'xy', cls: '' }]);
});

test('carriage-return progress lines keep only the last rewrite', () => {
	const p = new AnsiParser();
	assert.deepEqual(p.push('10%\r50%\r100%\n'), [{ text: '100%\n', cls: '' }]);
});

test('style persists across chunks until reset', () => {
	const p = new AnsiParser();
	p.push('\x1b[33m');
	assert.deepEqual(p.push('warn'), [{ text: 'warn', cls: 'fg3' }]);
});
