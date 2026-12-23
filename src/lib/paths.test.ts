import { test } from 'node:test';
import assert from 'node:assert/strict';
import { baseName, dirName, isAbsolutePath, joinPath, pathWithin } from './paths.ts';

test('absolute paths of both worlds', () => {
	assert.equal(isAbsolutePath('/work/a.ts'), true);
	assert.equal(isAbsolutePath('C:\\work\\a.ts'), true);
	assert.equal(isAbsolutePath('d:/work/a.ts'), true);
	assert.equal(isAbsolutePath('\\\\host\\share\\a.ts'), true);
	assert.equal(isAbsolutePath('src/a.ts'), false);
	assert.equal(isAbsolutePath('src\\a.ts'), false);
	// A drive letter alone is relative to that drive's current folder.
	assert.equal(isAbsolutePath('C:a.ts'), false);
});

test('Windows paths', () => {
	assert.equal(baseName('D:\\work\\a.txt'), 'a.txt');
	assert.equal(dirName('D:\\work\\a.txt'), 'D:\\work');
	assert.equal(joinPath('D:\\work', 'b.txt'), 'D:\\work\\b.txt');
	assert.equal(joinPath('D:\\', 'b.txt'), 'D:\\b.txt');
	assert.equal(pathWithin('D:/work/', 'D:\\work\\src\\a.ts'), 'src/a.ts');
	assert.equal(pathWithin('D:\\work', 'D:\\workshop\\a.ts'), null);
});

test('POSIX paths, where a backslash is part of a name', () => {
	assert.equal(baseName('/work/a\\b.txt'), 'a\\b.txt');
	assert.equal(dirName('/work/a.txt'), '/work');
	assert.equal(joinPath('/work/a\\b', 'c'), '/work/a\\b/c');
	assert.equal(pathWithin('/work', '/work'), '');
	assert.equal(pathWithin('/work', '/work/src/a.ts'), 'src/a.ts');
});
