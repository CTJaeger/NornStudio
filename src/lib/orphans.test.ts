// Run: npm test (node --test, type stripping on Node >= 22.18).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { orphanedTurns, stoppedStreams } from './orphans.ts';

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

test('a stream whose task was stopped elsewhere is found by its channel', () => {
	const streams = [
		{ channel: 'ch-1', conversationId: 'c1' },
		{ channel: 'ch-2', conversationId: 'c2' }
	];
	assert.deepEqual(
		stoppedStreams(
			[
				{ status: 'stopped', cancel_channel: 'ch-2' },
				{ status: 'running', cancel_channel: 'ch-1' },
				// An older turn of the same conversation, long gone.
				{ status: 'stopped', cancel_channel: 'ch-0' },
				{ status: 'stopped', cancel_channel: null }
			],
			streams
		),
		['c2']
	);
	assert.deepEqual(stoppedStreams([{ status: 'done', cancel_channel: 'ch-1' }], streams), []);
	assert.deepEqual(stoppedStreams([{ status: 'stopped', cancel_channel: 'ch-1' }], []), []);
});
