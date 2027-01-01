/**
 * Fixtures for the command palette's search.
 * Run with `npm test` (node --test, native TS stripping).
 */
import test from 'node:test';
import assert from 'node:assert/strict';
import { rank, step } from './palette.ts';

const entries = [
	{ id: '1', label: 'Settings', hint: 'View' },
	{ id: '2', label: 'New chat' },
	{ id: '3', label: 'Chat about settings', hint: 'Chat' },
	{ id: '4', label: 'Explorer', hint: 'View' }
];
const ids = (q: string) => rank(entries, q).map((e) => e.id);

test('no query shows the list as it is', () => {
	assert.deepEqual(ids('  '), ['1', '2', '3', '4']);
});

test('every word has to be in it, a label that starts with the query comes first', () => {
	assert.deepEqual(ids('chat'), ['3', '2']);
	assert.deepEqual(ids('SETT'), ['1', '3']);
	assert.deepEqual(ids('chat view'), []);
	assert.deepEqual(ids('view ex'), ['4']);
});

test('a long list is cut', () => {
	const many = Array.from({ length: 80 }, (_, i) => ({ id: String(i), label: `Chat ${i}` }));
	assert.equal(rank(many, '').length, 50);
	assert.equal(rank(many, 'chat').length, 50);
});

test('the selection wraps around', () => {
	assert.equal(step(0, 3, -1), 2);
	assert.equal(step(2, 3, 1), 0);
	assert.equal(step(0, 0, 1), 0);
});
