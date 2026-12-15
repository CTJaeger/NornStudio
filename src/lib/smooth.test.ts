// Run: npm test (node --test, type stripping on Node >= 22.18).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { advance } from './smooth.ts';

test('the reveal moves at a steady pace and never past the text', () => {
	// A small backlog flows at the floor rate: 40 characters a second.
	assert.equal(advance(0, 10, 100), 4);
	assert.equal(advance(8, 10, 1000), 10);
	assert.equal(advance(10, 10, 100), 10);
	// Text that shrank (a voided round) is shown as it is.
	assert.equal(advance(50, 20, 16), 20);
});

test('a large backlog is caught up faster', () => {
	const slow = advance(0, 20, 100);
	const fast = advance(0, 2000, 100);
	assert.ok(fast > slow * 10, `${fast} vs ${slow}`);
	// Repeated frames close a burst within about a second.
	let shown = 0;
	for (let i = 0; i < 60; i++) shown = advance(shown, 2000, 16);
	assert.ok(shown > 1900, String(shown));
});
