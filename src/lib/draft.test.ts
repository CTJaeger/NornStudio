import { test } from 'node:test';
import assert from 'node:assert/strict';
import { draftBody, draftPath, draftSize } from './draft.ts';

test('path appears only once it is complete', () => {
	assert.equal(draftPath('{"path":"src/a'), '');
	assert.equal(draftPath('{"path":"src/a.ts","content":"x'), 'src/a.ts');
});

test('content is readable while it is still streaming', () => {
	const args = '{"path":"a.html","content":"<p class=\\"x\\">\\n\\u00e4';
	assert.equal(draftBody(args), '<p class="x">\n\u00e4');
	assert.ok(draftSize(args) > 0);
});

test('the closing quote ends the content', () => {
	assert.equal(draftBody('{"content":"abc","path":"a"}'), 'abc');
});

test('a split escape at the end does not throw', () => {
	assert.equal(typeof draftBody('{"content":"abc\\'), 'string');
	assert.equal(typeof draftBody('{"content":"abc\\u00'), 'string');
});

test('other tools show their raw arguments', () => {
	assert.equal(draftBody('{"argv":["ls"'), '{"argv":["ls"');
	assert.equal(draftSize('{"argv":["ls"'), 0);
});
