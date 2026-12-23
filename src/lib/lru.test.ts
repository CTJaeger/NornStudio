// Run: npm test (node --test, native TS stripping).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { LruCache } from './lru.ts';

test('the entry unused for longest goes first', () => {
	const cache = new LruCache(2, 1000);
	cache.set('a', '1');
	cache.set('b', '2');
	// Reading a makes b the oldest.
	assert.equal(cache.get('a'), '1');
	cache.set('c', '3');
	assert.equal(cache.get('b'), undefined);
	assert.equal(cache.get('a'), '1');
	assert.equal(cache.get('c'), '3');
	assert.equal(cache.size, 2);
});

test('the total size is bounded, not only the count', () => {
	const cache = new LruCache(100, 20);
	cache.set('k1', 'x'.repeat(8)); // 10
	cache.set('k2', 'y'.repeat(8)); // 20
	cache.set('k3', 'z'.repeat(8)); // 30 -> k1 leaves
	assert.equal(cache.get('k1'), undefined);
	assert.equal(cache.get('k2'), 'y'.repeat(8));
	// An entry over the whole budget is not kept and evicts nothing.
	cache.set('big', 'b'.repeat(50));
	assert.equal(cache.get('big'), undefined);
	assert.equal(cache.size, 2);
});

test('writing a key again replaces its value and its size', () => {
	const cache = new LruCache(10, 12);
	cache.set('k', 'aaaa'); // 5
	cache.set('k', 'bb'); // 3
	cache.set('m', 'cccccccc'); // 9 -> 12 in total, both fit
	assert.equal(cache.get('k'), 'bb');
	assert.equal(cache.get('m'), 'cccccccc');
});
