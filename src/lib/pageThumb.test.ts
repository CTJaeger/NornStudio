import { test } from 'node:test';
import assert from 'node:assert/strict';
import { besidePage, framedPage, pageFiles } from './pageThumb.ts';

const html = [
	'<html><head><base href="/x/"><link rel="stylesheet" href="css/a.css?v=2">',
	'<link href=\'https://fonts.example/f.css\' rel="stylesheet"><script src="a.js"></script>',
	'<script>alert(1)</script></head><body>',
	'<img alt="x" src="img/a%20b.png"><img src="https://example.org/r.png"><img src=\'data:image/png;base64,AA\'>',
	'</body></html>'
].join('\n');

test('the files beside a page are found, addresses are not', () => {
	assert.deepEqual(pageFiles(html), { sheets: ['css/a.css'], images: ['img/a b.png'] });
});

test('the framed page runs nothing and loads nothing from elsewhere', () => {
	const framed = framedPage(html, { 'css/a.css': 'b{color:red}</style><i>' }, { 'img/a b.png': 'blob:1' });
	assert.doesNotMatch(framed, /<script|<base|alert|fonts\.example|example\.org/);
	assert.match(framed, /<style>b\{color:red\}<\\\/style><i><\/style>/);
	assert.match(framed, /<img alt="x" src="blob:1"><img src=""><img src='data:image\/png;base64,AA'>/);
});

test('a file a page names resolves inside the project only', () => {
	const root = 'D:\\p\\x';
	const page = 'D:\\p\\x\\.norn\\mockups\\a.html';
	assert.equal(besidePage(page, 'img/a.png', root), 'D:\\p\\x\\.norn\\mockups\\img\\a.png');
	assert.equal(besidePage(page, '../../site/a.css', root), 'D:\\p\\x\\site\\a.css');
	assert.equal(besidePage(page, '/site/a.css', root), 'D:\\p\\x\\site\\a.css');
	assert.equal(besidePage(page, '../../../other/a.css', root), null);
	assert.equal(besidePage(page, 'C:/Windows/a.png', root), null);
	assert.equal(besidePage('/home/u/p/a.html', '../q/a.png', '/home/u/p'), null);
	assert.equal(besidePage('/home/u/p/a.html', 'q/a.png', '/home/u/p'), '/home/u/p/q/a.png');
});
