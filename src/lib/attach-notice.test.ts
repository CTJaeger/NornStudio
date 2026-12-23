// Run: npm test (node --test, native TS stripping).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { droppedNames, freshNames } from './attach-notice.ts';

test('dropped attachments are the ones with a payload that did not go out', () => {
	const image = { name: 'shot.jpg', data: 'AAAA' };
	const note = { name: 'note.txt', data: 'BBBB' };
	const chip = { name: 'old.pdf' };
	assert.deepEqual(droppedNames([image, note, chip], [note]), ['shot.jpg']);
	assert.deepEqual(droppedNames([image], undefined), ['shot.jpg']);
	assert.deepEqual(droppedNames([image, note], [image, note]), []);
	assert.deepEqual(droppedNames(undefined, undefined), []);
});

test('a missing payload is reported once per conversation and file', () => {
	const seen = new Set<string>();
	assert.deepEqual(freshNames(seen, 'c1', ['a.pdf', 'b.pdf']), ['a.pdf', 'b.pdf']);
	assert.deepEqual(freshNames(seen, 'c1', ['a.pdf', 'b.pdf']), []);
	// A file that turns up later is still said, and so is the same name in
	// another conversation.
	assert.deepEqual(freshNames(seen, 'c1', ['a.pdf', 'c.pdf']), ['c.pdf']);
	assert.deepEqual(freshNames(seen, 'c2', ['a.pdf']), ['a.pdf']);
});
