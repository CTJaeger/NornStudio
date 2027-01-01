import { test } from 'node:test';
import assert from 'node:assert/strict';
import { interruptedNote } from './interrupted.ts';

test('a stopped turn tells the next one its steps and what it ran', () => {
	const note = interruptedNote({
		plan: [
			{ text: 'Read the pages', state: 'done' },
			{ text: 'Build three mockups', state: 'pending' }
		],
		tools: [
			{ name: 'read_file', arguments: '{"path":\n "a.html"}', ok: true },
			{ name: 'run_command', arguments: '{"argv":["x"]}', ok: false },
			{ name: 'read_file', arguments: '{}' },
			{ name: 'write_file', arguments: '{}', ok: false, unrun: true }
		]
	});
	assert.match(note, /does not start a new one/);
	assert.match(note, /- \[x\] Read the pages\n- \[ \] Build three mockups/);
	assert.match(note, /- read_file \{"path": "a\.html"\} — ok\n- run_command .* — failed/);
	// A call that never ran or never came back is not work done.
	assert.doesNotMatch(note, /write_file/);
	assert.equal(note.split('read_file').length - 1, 1);
});

test('a turn that had done nothing gets no note', () => {
	assert.equal(interruptedNote({}), '');
	assert.equal(interruptedNote({ tools: [{ name: 'read_file', arguments: '{}' }] }), '');
});

test('only the latest calls are named', () => {
	const tools = Array.from({ length: 30 }, (_, i) => ({ name: `t${i}`, arguments: 'x'.repeat(300), ok: true }));
	const note = interruptedNote({ tools });
	assert.match(note, /The last 20 of 30 tool calls/);
	assert.doesNotMatch(note, /- t9 /);
	assert.match(note, /- t29 x{120}… — ok/);
});
