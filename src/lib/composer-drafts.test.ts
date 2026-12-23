// Run: npm test (node --test, native TS stripping).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { restoreDraft, switchDraft, type ComposerDraft } from './composer-drafts.ts';

const empty = { input: '', pending: [] };

test('typed text stays with its conversation and comes back on return', () => {
	const drafts = new Map<string, ComposerDraft<string>>();
	const inA = { input: 'half a thought', pending: ['shot.jpg'] };
	assert.deepEqual(switchDraft(drafts, 'a', 'b', inA), empty);
	const inB = { input: 'for b', pending: [] };
	assert.deepEqual(switchDraft(drafts, 'b', 'a', inB), inA);
	assert.deepEqual(switchDraft(drafts, 'a', 'b', empty), inB);
	// Both were taken out again: nothing lingers for a later visit.
	assert.equal(drafts.size, 0);
});

test('a chat not yet started hands its text to the conversation that opens', () => {
	const drafts = new Map<string, ComposerDraft<string>>();
	const typed = { input: 'first message', pending: [] };
	assert.deepEqual(switchDraft(drafts, null, 'new', typed), typed);
	// With nothing typed, the opened conversation shows its own draft.
	drafts.set('old', { input: 'kept', pending: [] });
	assert.deepEqual(switchDraft(drafts, null, 'old', empty), { input: 'kept', pending: [] });
});

test('leaving for a new chat starts empty', () => {
	const drafts = new Map<string, ComposerDraft<string>>();
	assert.deepEqual(switchDraft(drafts, 'a', null, { input: 'later', pending: [] }), empty);
	assert.deepEqual(drafts.get('a'), { input: 'later', pending: [] });
});

test('a send that was not taken puts its content back', () => {
	const lost = { input: 'my question', pending: ['a.txt'] };
	assert.deepEqual(restoreDraft(empty, lost), lost);
	assert.deepEqual(restoreDraft({ input: 'more', pending: ['b.txt'] }, lost), {
		input: 'my question\nmore',
		pending: ['a.txt', 'b.txt']
	});
	assert.deepEqual(restoreDraft({ input: 'more', pending: [] }, { input: '', pending: ['a.txt'] }), {
		input: 'more',
		pending: ['a.txt']
	});
});
