/**
 * Fixtures for the Markdown export of a conversation.
 * Run with `npm test` (node --test, native TS stripping).
 */
import test from 'node:test';
import assert from 'node:assert/strict';
import { conversationMarkdown, exportFileName } from './chatExport.ts';

const labels = { user: 'You', assistant: 'Assistant', summary: 'Summary', attachments: 'Attached' };

test('messages come in order under their speaker', () => {
	const md = conversationMarkdown(
		'My  chat',
		[
			{ role: 'system', content: 'hidden' },
			{ role: 'user', content: 'Hello', attachments: [{ name: 'a.png' }] },
			{ role: 'assistant', content: 'Hi there', model: 'model-x' },
			{ role: 'assistant', content: 'Cut', failed: 'cancelled' }
		],
		labels
	);
	assert.equal(
		md,
		'# My chat\n\n## You\n\nHello\n\nAttached: a.png\n\n## model-x\n\nHi there\n\n## Assistant\n\nCut\n\n_cancelled_\n'
	);
});

test('a turn with tools reads in call order, one line per call', () => {
	const md = conversationMarkdown(
		'T',
		[
			{
				role: 'assistant',
				content: 'Done.',
				tools: [
					{ name: 'read_file', arguments: '{"path":\n "a.txt"}', ok: true },
					{ name: 'run_command', arguments: '{"command":"echo `x`"}', ok: false },
					{ name: 'write_file', arguments: '{}', unrun: true }
				],
				segs: [
					{ kind: 'p', text: 'Looking.' },
					{ kind: 't', index: 0 },
					{ kind: 't', index: 1 },
					{ kind: 'u', text: 'wait' },
					{ kind: 't', index: 2 },
					{ kind: 't', index: 9 },
					{ kind: 'p', text: 'Done.' }
				]
			},
			{ role: 'user', content: 'wait', midTurn: true }
		],
		labels
	);
	assert.equal(
		md,
		'# T\n\n## Assistant\n\nLooking.\n\n' +
			'- ✓ `read_file` {"path": "a.txt"}\n- ✗ `run_command` {"command":"echo \'x\'"}\n\n' +
			'> wait\n\n- – `write_file` {}\n\nDone.\n'
	);
});

test('long arguments are cut, a summary gets its own heading', () => {
	const md = conversationMarkdown(
		'',
		[
			{ role: 'assistant', content: 'Earlier…', compacted: true },
			{ role: 'assistant', content: '', tools: [{ name: 't', arguments: 'x'.repeat(500) }] }
		],
		labels
	);
	assert.ok(md.startsWith('# Assistant\n\n## Summary\n\nEarlier…\n\n'));
	assert.ok(md.includes(`\`t\` ${'x'.repeat(160)}…\n`));
});

test('a title becomes a file name every system takes', () => {
	assert.equal(exportFileName('Plan: a/b\\c? "x"'), 'Plan a b c x.md');
	assert.equal(exportFileName('  ...  '), 'chat.md');
	assert.equal(exportFileName('ends with dot.'), 'ends with dot.md');
	assert.equal(exportFileName('x'.repeat(200)).length, 83);
});
