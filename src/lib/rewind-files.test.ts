import { test } from 'node:test';
import assert from 'node:assert/strict';
import { filesToRewind } from './rewind-files.ts';

const wrote = (file: string, backup: number | null, undone = false) => ({
	tools: [{ change: { path: file, full_path: `/p/${file}`, backup, ...(undone ? { undone } : {}) } }]
});

test('only writes after the checkpoint are taken back, one step per file', () => {
	const before = [wrote('a.ts', null), wrote('a.ts', 100)];
	const now = [...before, wrote('a.ts', 200), wrote('a.ts', 300), wrote('b.ts', null), { tools: [{}] }, {}];
	assert.deepEqual(filesToRewind(now, before), [
		{ path: 'a.ts', fullPath: '/p/a.ts', backup: 200 },
		{ path: 'b.ts', fullPath: '/p/b.ts', backup: null }
	]);
});

test('nothing changed since, or already taken back by hand', () => {
	const before = [wrote('a.ts', 100)];
	assert.deepEqual(filesToRewind(before, before), []);
	// The first later write was undone by the user: the file is left alone,
	// also when a second write followed.
	assert.deepEqual(filesToRewind([...before, wrote('a.ts', 200, true), wrote('a.ts', 300)], before), []);
});
