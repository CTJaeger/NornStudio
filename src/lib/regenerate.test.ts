import { test } from 'node:test';
import assert from 'node:assert/strict';
import { regenerateFrom } from './regenerate.ts';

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
