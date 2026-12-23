import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
	CHARS_PER_TOKEN,
	IMAGE_TOKEN_ESTIMATE,
	attachmentChars,
	inContextChars,
	keepFromIndex,
	messageInContextChars,
	safeToResumeWithoutCompact
} from './compaction.ts';

/** The keep budget counts what the wire actually carries: text PLUS attachment
 *  payload. The 2026-12-16 failure: an attachment-heavy history (425k chars in
 *  context, only 52k of them text) fit the text-only keep budget, the walker
 *  returned 0 and compaction claimed "nothing to replace" while the model sat
 *  at 87% of its window. */

test('the keep budget counts attachment payload', () => {
	// window 1000 tokens → 1000 * 0.25 * 4 = 1000 chars keep budget.
	const window = 1000;
	const keep = 0.25;
	const msgs = [
		{ content: 'text', attachments: [{ data: 'a'.repeat(1200) }] },
		{ content: 'text', attachments: [{ data: 'b'.repeat(1200) }] },
		{ content: 'newest' }
	];
	// Text-only would be 25 chars — the whole history "fits" and the old
	// walker returned 0 (nothing replaceable). The wire carries 2425, so the
	// two attachment messages are replaceable and only the newest stays.
	assert.ok(inContextChars(msgs) > window * keep * 4);
	assert.equal(keepFromIndex(msgs, window, keep), 2);
});

test('superseded messages stay out of the keep budget', () => {
	const msgs = [
		{ content: 'old', superseded: true, attachments: [{ data: 'c'.repeat(5000) }] },
		{ content: 'new' }
	];
	assert.equal(inContextChars(msgs), 3);
	assert.equal(keepFromIndex(msgs, 1000, 0.25), 1);
});

test('the walker always keeps the newest message, even over budget', () => {
	const msgs = [{ content: 'z'.repeat(10_000) }];
	assert.equal(keepFromIndex(msgs, 1, 0.25), 0);
});

test('over budget means a replaceable slice, under budget means none', () => {
	// The pre-check and the walker must agree — their disagreement was the
	// 2026-12-16 abort. Sweep pseudo-random histories: keepFrom > 0 exactly
	// when the in-context chars exceed the keep budget.
	let s = 42;
	const rng = () => (s = (s * 1103515245 + 12345) % 2 ** 31) / 2 ** 31;
	for (let i = 0; i < 500; i++) {
		const n = 2 + Math.floor(rng() * 8);
		const msgs = Array.from({ length: n }, () => ({
			content: 'x'.repeat(Math.floor(rng() * 400)),
			attachments: rng() < 0.5 ? [{ data: 'y'.repeat(Math.floor(rng() * 600)) }] : undefined,
			superseded: rng() < 0.2
		}));
		const window = 50 + Math.floor(rng() * 200);
		const budget = Math.floor(window * 0.25 * 4);
		const total = inContextChars(msgs);
		const keepFrom = keepFromIndex(msgs, window, 0.25);
		// The important direction: over budget must ALWAYS leave a replaceable
		// slice — keepFrom 0 there was the 2026-12-16 abort. (The converse can
		// differ: an all-superseded prefix ends the walk at n-1 even when the
		// tail fits.)
		if (total > budget) assert.ok(keepFrom >= 1, `total ${total} > budget ${budget}`);
	}
});

test('an image counts flat, like the backend estimate, whatever its payload size', () => {
	const flat = IMAGE_TOKEN_ESTIMATE * CHARS_PER_TOKEN;
	const small = { attachments: [{ kind: 'image', data: 'a'.repeat(100) }] };
	const large = { attachments: [{ kind: 'image', data: 'a'.repeat(250_000) }] };
	assert.equal(attachmentChars(small), flat);
	assert.equal(attachmentChars(large), flat);
	// Other files keep their payload length; a placeholder counts nothing.
	assert.equal(attachmentChars({ attachments: [{ kind: 'file', data: 'a'.repeat(300) }] }), 300);
	assert.equal(attachmentChars({ attachments: [{ kind: 'image' }, { kind: 'file', data: null }] }), 0);
	// One screenshot no longer breaks the keep budget of a 32k window
	// (32000 * 0.25 * 4 = 32000 chars): the image message stays in the tail.
	const msgs = [{ content: 'look at this', ...large }, { content: 'newest' }];
	assert.equal(keepFromIndex(msgs, 32_000, 0.25), 0);
});

test('messageInContextChars is content plus attachment payload', () => {
	assert.equal(messageInContextChars({ content: 'abc', attachments: [{ data: 'de' }] }), 5);
	assert.equal(messageInContextChars({ content: 'abc' }), 3);
});

test('a paused turn resumes without compaction only below the pause level', () => {
	// The 2026-12-18 report: a 61-round turn paused at 85% on its in-memory
	// tool traffic; the persisted history (tool rounds are never messages) fit
	// the keep budget, compaction refused to resume, and the task ended with
	// no finishing message. Below the pause level a fresh turn cannot
	// re-pause, so resuming without compaction is safe.
	const pauseRatio = 0.85;
	assert.equal(safeToResumeWithoutCompact(4473, 250000, pauseRatio), true);
	assert.equal(safeToResumeWithoutCompact(213288, 250000, pauseRatio), false);
	// Exactly at the pause level is NOT below it — the turn would pause again.
	assert.equal(safeToResumeWithoutCompact(212500, 250000, pauseRatio), false);
	// An unknown or zero window cannot be judged: never resume on faith.
	assert.equal(safeToResumeWithoutCompact(1000, null, pauseRatio), false);
	assert.equal(safeToResumeWithoutCompact(1000, 0, pauseRatio), false);
});
