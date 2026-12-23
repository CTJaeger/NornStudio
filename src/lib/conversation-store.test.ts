import { test } from 'node:test';
import assert from 'node:assert/strict';
import { markSaved, pendingWrites, type Saved } from './conversation-store.ts';

test('a save carries only what changed, and the order of everything', () => {
	const saved: Saved = new Map();
	const first = [
		{ id: 'a', json: '{"n":1}' },
		{ id: 'b', json: '{"n":1}' }
	];
	assert.deepEqual(pendingWrites(saved, first), { order: ['a', 'b'], changed: first });
	markSaved(saved, first);
	assert.deepEqual(pendingWrites(saved, first).changed, []);

	const next = [
		{ id: 'c', json: '{}' },
		{ id: 'b', json: '{"n":2}' }
	];
	assert.deepEqual(pendingWrites(saved, next), { order: ['c', 'b'], changed: next });
	// A failed save marks nothing: the same writes are due again.
	assert.deepEqual(pendingWrites(saved, next).changed, next);
	markSaved(saved, next);
	// The removed conversation is forgotten: coming back, it is written again.
	assert.deepEqual([...saved.keys()].sort(), ['b', 'c']);
	assert.equal(pendingWrites(saved, first).changed.length, 2);
});
