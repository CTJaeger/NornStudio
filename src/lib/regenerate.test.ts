import { test } from 'node:test';
import assert from 'node:assert/strict';
import { canEditAt, regenerateFrom, turnsAfter } from './regenerate.ts';

const user = (content: string, extra = {}) => ({ role: 'user' as const, content, ...extra });
const answer = (content: string, extra = {}) => ({ role: 'assistant' as const, content, ...extra });

test('the last answer is produced again from its user message', () => {
	assert.equal(regenerateFrom([user('a'), answer('b'), user('c'), answer('d')]), 2);
	// A message typed into the running turn belongs to that turn.
	assert.equal(
		regenerateFrom([user('a'), answer('b'), user('c'), user('more', { midTurn: true }), answer('d')]),
		2
	);
});

test('nothing to produce again', () => {
	assert.equal(regenerateFrom([]), null);
	assert.equal(regenerateFrom([user('a')]), null);
	assert.equal(regenerateFrom([answer('only a summary', { compacted: true })]), null);
	// The summary of a compaction follows the last user message.
	assert.equal(regenerateFrom([user('a'), answer('b'), answer('sum', { compacted: true })]), null);
	// An attachment whose content is gone cannot be sent again.
	assert.equal(regenerateFrom([user('a', { attachments: [{}] }), answer('b')]), null);
	assert.equal(regenerateFrom([user('a', { attachments: [{ data: 'eA==' }] }), answer('b')]), 0);
});

test('a user message of its own turn can be edited', () => {
	const list = [user('a'), answer('b'), user('c'), user('more', { midTurn: true }), answer('d')];
	assert.equal(canEditAt(list, 0), true);
	assert.equal(canEditAt(list, 2), true);
	// Not an answer, not a line typed into a running turn, not beyond the end.
	assert.equal(canEditAt(list, 1), false);
	assert.equal(canEditAt(list, 3), false);
	assert.equal(canEditAt(list, 9), false);
	assert.equal(turnsAfter(list, 0), 1);
	assert.equal(turnsAfter(list, 2), 0);
});

test('no edit across a compaction or without the attachment', () => {
	const compacted = [
		user('a', { superseded: true }),
		answer('b', { superseded: true }),
		answer('sum', { compacted: true }),
		user('c'),
		answer('d')
	];
	assert.equal(canEditAt(compacted, 0), false);
	assert.equal(canEditAt(compacted, 3), true);
	assert.equal(canEditAt([user('a', { attachments: [{}] }), answer('b')], 0), false);
});
