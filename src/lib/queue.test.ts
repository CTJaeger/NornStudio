// Run: npm test (node --test, native TS stripping).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { clearInjected, injectedIndex, type QueuedMsg, takeForSendNow } from './queue.ts';

const entry = (id: string, text: string, injected = false, conversationId = 'c1'): QueuedMsg => ({
	id,
	conversationId,
	text,
	attachments: [],
	injected
});

test('an injected event retires the entry it came from, not the oldest one', () => {
	// A was typed during a compaction (queued only), B was handed to the turn.
	const queue = [entry('a', 'first'), entry('b', 'second', true)];
	assert.equal(injectedIndex(queue, 'c1', 'second'), 1);
	// A stays for the flush at the end of the turn.
	assert.equal(injectedIndex(queue, 'c1', 'first'), -1);
});

test('equal texts retire in queue order and never cross conversations', () => {
	const queue = [
		entry('x', 'go', true, 'c2'),
		entry('a', 'go', true),
		entry('b', 'go', true)
	];
	assert.equal(injectedIndex(queue, 'c1', 'go'), 1);
	assert.equal(injectedIndex(queue, 'c3', 'go'), -1);
	assert.equal(injectedIndex([], 'c1', 'go'), -1);
});

test('a finished turn leaves no entry marked as handed over', () => {
	const queue = [entry('a', 'one', true), entry('b', 'two', true, 'c2')];
	const after = clearInjected(queue, 'c1');
	assert.equal(after[0].injected, false);
	assert.equal(after[1].injected, true);
	assert.equal(injectedIndex(after, 'c1', 'one'), -1);
});

test('send now takes one waiting message and keeps the others of its chat', () => {
	const queue = [
		entry('x', 'other chat', true, 'c2'),
		entry('a', 'one', true),
		entry('b', 'two'),
		entry('c', 'three', true)
	];
	const taken = takeForSendNow(queue, 'c1', 1);
	assert.equal(taken?.entry.id, 'b');
	assert.deepEqual(
		taken?.rest.map((q) => [q.id, q.injected]),
		[
			['a', false],
			['c', false]
		]
	);
	assert.equal(takeForSendNow(queue, 'c1', 3), null);
	assert.equal(takeForSendNow(queue, 'c9', 0), null);
});
