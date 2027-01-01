/**
 * Fixtures for the once-a-day rule of the version check.
 * Run with `npm test` (node --test, native TS stripping).
 */
import test from 'node:test';
import assert from 'node:assert/strict';
import { due } from './update.ts';

test('a start asks at most once a day', () => {
	const now = 1_800_000_000_000;
	const hour = 60 * 60 * 1000;
	assert.equal(due(now - hour, now), false);
	assert.equal(due(now - 23 * hour, now), false);
	assert.equal(due(now - 24 * hour, now), true);
});

test('a stored time that is none counts as never asked', () => {
	const now = 1_800_000_000_000;
	for (const last of [0, NaN, -5, now + 1000]) assert.equal(due(last, now), true);
});
