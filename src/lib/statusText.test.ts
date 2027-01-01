import { test } from 'node:test';
import assert from 'node:assert/strict';
import { statusText } from './statusText.ts';

test('a folder opened as a file is named in plain words', () => {
	const said = statusText('not a file: \\\\?\\D:\\Work\\site');
	assert.equal(said.key, 'status.notAFile');
	assert.equal(said.name, 'site');
	assert.equal(said.text, 'not a file: D:\\Work\\site');
});

test('a missing file is named', () => {
	const stat = statusText('cannot stat \\\\?\\D:\\x\\a.md: The system cannot find the file specified. (os error 2)');
	assert.deepEqual([stat.key, stat.name], ['status.notFound', 'a.md']);
	const gone = statusText('site/index.html was not found in the project');
	assert.deepEqual([gone.key, gone.name], ['status.notFound', 'index.html']);
});

test('any other message stays, without the log prefix', () => {
	assert.deepEqual(statusText('Error: backend returned 500'), { key: null, name: '', text: 'backend returned 500' });
	assert.equal(statusText('cannot stat D:\\x: Access is denied. (os error 5)').key, null);
});
