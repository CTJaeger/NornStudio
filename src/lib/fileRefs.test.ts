import { test } from 'node:test';
import assert from 'node:assert/strict';
import { fileRef, fileRefKind, projectImages, resolveFileRef } from './fileRefs.ts';

test('a file name in code is told from other code', () => {
	for (const name of ['.norn/mockups/mockup-a-klassisch.html', 'site/index.html', 'README.md', 'src\\lib\\a.ts', 'D:/p/x/a.css', './a/b.json']) {
		assert.equal(fileRef(name), name, name);
	}
	for (const other of ['chat.send', 'npm run build', 'a.b.c()', '*.html', 'https://example.org/a.html', 'site/', 'v1.2', '<b>', 'foo.bar']) {
		assert.equal(fileRef(other), null, other);
	}
});

test('only a file inside the project resolves', () => {
	const root = 'D:\\p\\x';
	assert.equal(resolveFileRef('site/index.html', root), 'D:\\p\\x\\site/index.html');
	assert.equal(resolveFileRef('./a.md', root), 'D:\\p\\x\\a.md');
	assert.equal(resolveFileRef('D:/p/x/a.css', root), 'D:/p/x/a.css');
	assert.equal(resolveFileRef('D:/p/other/a.css', root), null);
	assert.equal(resolveFileRef('../other/a.css', root), null);
	assert.equal(resolveFileRef('a/../../b.md', root), null);
	assert.equal(resolveFileRef('a.md', null), null);
});

test('a page, a picture and a text open differently', () => {
	assert.equal(fileRefKind('a/b.HTML'), 'page');
	assert.equal(fileRefKind('a.png'), 'image');
	assert.equal(fileRefKind('a.rs'), 'text');
});

test('pictures named by a path inside the project are found', () => {
	const text = 'Saved as `castle.png` (see ![x](img/a.jpg)), notes in `a.md`, also `castle.png`, `../b.png`, `D:/p/x/c.png`.';
	assert.deepEqual(projectImages(text, 'D:/p/x'), ['D:/p/x/castle.png', 'D:/p/x/img/a.jpg']);
	assert.deepEqual(projectImages(text, null), []);
});
