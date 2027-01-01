import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
	closePage,
	MAX_PAGES,
	pageLabel,
	placePage,
	readPages,
	tabsKey,
	uniquePages,
	type PreviewPages
} from './previewPages.ts';

const a = 'file:///D:/p/mockup-a.html';
const b = 'file:///D:/p/mockup-b.html';
const c = 'file:///D:/p/mockup-c.html';

test('pages opened on purpose stay side by side', () => {
	let tabs: PreviewPages = { pages: [], current: 0 };
	for (const url of [a, b, c]) tabs = placePage(tabs, url, '', true);
	assert.deepEqual(tabs.pages.map((p) => p.url), [a, b, c]);
	assert.equal(tabs.current, 2);
	// Opening one that has a tab goes to it.
	tabs = placePage(tabs, a, 'A', true);
	assert.equal(tabs.current, 0);
	assert.equal(tabs.pages.length, 3);
	assert.equal(tabs.pages[0].title, 'A');
});

test('a link inside a page stays in its tab', () => {
	let tabs: PreviewPages = { pages: [], current: 0 };
	tabs = placePage(tabs, a, '', false);
	tabs = placePage(tabs, b, '', true);
	tabs = placePage(tabs, c, 'C', false);
	assert.deepEqual(tabs.pages.map((p) => p.url), [a, c]);
	assert.equal(tabs.current, 1);
	// Another place of the same page, and its title arriving, change no tab.
	tabs = placePage(tabs, `${c}#top`, 'C2', true);
	assert.equal(tabs.pages.length, 2);
	assert.equal(tabs.pages[1].title, 'C2');
});

test('the oldest tab goes when there are too many', () => {
	let tabs: PreviewPages = { pages: [], current: 0 };
	for (let i = 0; i < MAX_PAGES + 3; i++) tabs = placePage(tabs, `http://localhost:1/${i}`, '', true);
	assert.equal(tabs.pages.length, MAX_PAGES);
	assert.equal(tabs.pages[0].url, 'http://localhost:1/3');
	assert.equal(tabs.current, MAX_PAGES - 1);
});

test('closing a tab shows its neighbour', () => {
	const pages = [a, b, c].map((url) => ({ url, title: '' }));
	assert.deepEqual(closePage({ pages, current: 2 }, 0), { pages: pages.slice(1), current: 1 });
	assert.equal(closePage({ pages, current: 2 }, 2).current, 1);
	assert.equal(closePage({ pages, current: 0 }, 0).current, 0);
	assert.equal(closePage({ pages, current: 1 }, 2).current, 1);
	assert.deepEqual(closePage({ pages: pages.slice(0, 1), current: 0 }, 0), { pages: [], current: 0 });
});

test('a tab reads the title, else the file name', () => {
	assert.equal(pageLabel({ url: a, title: ' Entwurf A ' }), 'Entwurf A');
	assert.equal(pageLabel({ url: `${a}#x`, title: '' }), 'mockup-a.html');
	assert.equal(pageLabel({ url: 'http://localhost:5173/', title: '' }), 'localhost:5173');
	assert.equal(pageLabel({ url: 'file:///D:/p/Gr%C3%BCn.html', title: '' }), 'Grün.html');
});

test('stored tabs come back, whatever is broken stays out', () => {
	const good = { pages: [{ url: a, title: 'A' }, { url: b, title: '' }], current: 1 };
	const stored = JSON.stringify({
		[tabsKey('D:/p', 'c1')]: good,
		[tabsKey('D:/p', 'c2')]: { pages: [{ url: a, title: 'A' }], current: 7 },
		[tabsKey('D:/r', null)]: { pages: [{ url: 5 }, null, { url: '', title: '' }] },
		[tabsKey('D:/s', 'c')]: 'x',
		// From before the tabs went with the chat: left behind.
		'D:/old': good
	});
	assert.deepEqual(readPages(stored), {
		[tabsKey('D:/p', 'c1')]: good,
		[tabsKey('D:/p', 'c2')]: { pages: [{ url: a, title: 'A' }], current: 0 }
	});
	assert.notEqual(tabsKey('D:/p', 'c1'), tabsKey('D:/p', 'c2'));
	for (const broken of [null, '', 'x', '[]', '5', 'null']) assert.deepEqual(readPages(broken), {});
});

test('two tabs never hold the same page', () => {
	const pages = [a, b].map((url) => ({ url, title: '' }));
	// The second tab was picked while the first page was still reporting.
	const late = placePage({ pages, current: 1 }, a, 'A', false);
	assert.deepEqual(late.pages.map((p) => p.url), [a, b]);
	assert.equal(late.current, 0);
	const then = placePage(late, b, 'B', false);
	assert.deepEqual(then.pages.map((p) => p.url), [a, b]);
	assert.equal(then.current, 1);
	// Stored doubles are taken out on reading, the shown page stays shown.
	const doubled = { pages: [a, a, `${a}#x`, b].map((url) => ({ url, title: '' })), current: 3 };
	assert.deepEqual(uniquePages(doubled), { pages: [{ url: a, title: '' }, { url: b, title: '' }], current: 1 });
	assert.equal(readPages(JSON.stringify({ [tabsKey('r', 'c')]: doubled }))[tabsKey('r', 'c')].pages.length, 2);
});
