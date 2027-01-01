import assert from 'node:assert/strict';
import { test } from 'node:test';
import { keepKnown, listChanged, pickable } from './reachList.ts';

test('a fresh model list replaces the kept one only when it differs and is not empty', () => {
	assert.equal(listChanged(undefined, ['a']), true);
	assert.equal(listChanged(['a'], ['a']), false);
	assert.equal(listChanged(['a'], ['b']), true);
	assert.equal(listChanged(['a', 'b'], ['a']), true);
	assert.equal(listChanged(['a'], []), false);
	assert.equal(listChanged(undefined, []), false);
});

test('a model of a silent server cannot be picked, the picked one stays', () => {
	assert.equal(pickable('down', false), false);
	assert.equal(pickable('down', true), true);
	assert.equal(pickable('ok', false), true);
	assert.equal(pickable('unknown', false), true);
	assert.equal(pickable(undefined, false), true);
});

test('entries of removed providers go', () => {
	assert.deepEqual(keepKnown({ a: 1, b: 2 }, ['b', 'c']), { b: 2 });
});
