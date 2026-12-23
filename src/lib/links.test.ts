// Run: npm test (node --test, native TS stripping).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { externalHref } from './links.ts';

test('only absolute http and https addresses leave the app', () => {
	assert.equal(externalHref('https://example.org/a?b=1#c'), 'https://example.org/a?b=1#c');
	assert.equal(externalHref('  HTTP://example.org  '), 'http://example.org/');
});

test('everything else leads nowhere', () => {
	for (const href of [
		null,
		undefined,
		'',
		'#section',
		'/settings',
		'page.html',
		'//example.org/x',
		'javascript:alert(1)',
		'JaVaScRiPt:alert(1)',
		'data:text/html,<p>x</p>',
		'file:///etc/hosts',
		'tauri://localhost/index.html',
		'mailto:someone@example.org',
		'https://',
		'http:example.org'
	]) {
		assert.equal(externalHref(href), null, String(href));
	}
});
