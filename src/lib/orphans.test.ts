// Run: npm test (node --test, type stripping on Node >= 22.18).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { orphanedTurns } from './orphans.ts';

test('only live chat turns are left over after a reload', () => {
	assert.deepEqual(
		orphanedTurns([
			{ id: 'a', kind: 'chat', status: 'running' },
			{ id: 'b', kind: 'chat', status: 'waiting_approval' },
			{ id: 'c', kind: 'chat', status: 'done' },
			{ id: 'd', kind: 'review', status: 'running' },
			{ id: 'e', kind: 'audit', status: 'waiting_approval' }
		]),
		['a', 'b']
	);
	assert.deepEqual(orphanedTurns([]), []);
});
