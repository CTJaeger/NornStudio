/**
 * The pages of the preview, one tab each. The browser behind the preview
 * shows one page at a time; a tab is the address to go back to.
 *
 * A page opened on purpose — from the address bar, a file of an answer, or
 * by the model — gets a tab of its own, so three drafts opened one after
 * the other stay side by side. A link followed inside a page stays in its
 * tab.
 */
export interface PreviewPage {
	url: string;
	title: string;
}

export interface PreviewPages {
	pages: PreviewPage[];
	current: number;
}

/** More tabs than this and the oldest goes. */
export const MAX_PAGES = 12;

/** The tabs of this many chats are kept; the oldest go first. */
export const MAX_CHATS = 200;

/** Where the tabs of a chat are kept: each chat of a project has its own. */
export function tabsKey(root: string | null, chat: string | null): string {
	return `${root ?? ''}\n${chat ?? ''}`;
}

/** One page, whatever place in it is shown. */
export function pageKey(url: string): string {
	const hash = url.indexOf('#');
	return hash < 0 ? url : url.slice(0, hash);
}

/** The tabs after the preview reported `url`. `opened`: the page was opened
 *  on purpose, not reached by a link inside the shown one. */
export function placePage(
	{ pages, current }: PreviewPages,
	url: string,
	title: string,
	opened: boolean
): PreviewPages {
	const key = pageKey(url);
	const page = { url, title };
	const at = pages.findIndex((p) => pageKey(p.url) === key);
	const shown = pages[current];
	if (shown && pageKey(shown.url) === key) {
		return { pages: pages.map((p, i) => (i === current ? page : p)), current };
	}
	// A page that has a tab is shown there, however it was reached: two
	// tabs never hold the same page.
	if (at >= 0) return { pages: pages.map((p, i) => (i === at ? page : p)), current: at };
	if (opened || !shown) {
		const all = [...pages, page].slice(-MAX_PAGES);
		return { pages: all, current: all.length - 1 };
	}
	return { pages: pages.map((p, i) => (i === current ? page : p)), current };
}

/** The tabs with each page once; the shown one stays the shown one. */
export function uniquePages({ pages, current }: PreviewPages): PreviewPages {
	const shown = pages[current];
	const seen = new Set<string>();
	const kept = pages.filter((p) => {
		const key = pageKey(p.url);
		if (seen.has(key)) return false;
		seen.add(key);
		return true;
	});
	const at = shown ? kept.findIndex((p) => pageKey(p.url) === pageKey(shown.url)) : 0;
	return { pages: kept, current: Math.max(at, 0) };
}

/** The tabs of every project as they were stored; whatever is not in shape
 *  is left out. */
export function readPages(stored: string | null): Record<string, PreviewPages> {
	let value: unknown;
	try {
		value = JSON.parse(stored ?? '{}');
	} catch {
		return {};
	}
	if (!value || typeof value !== 'object' || Array.isArray(value)) return {};
	const all: Record<string, PreviewPages> = {};
	// An entry without a chat is from before the tabs went with the chat.
	const kept = Object.entries(value as Record<string, unknown>)
		.filter(([key]) => key.includes('\n'))
		.slice(-MAX_CHATS);
	for (const [root, entry] of kept) {
		const list = (entry as { pages?: unknown } | null)?.pages;
		if (!Array.isArray(list)) continue;
		const pages = list
			.filter(
				(p): p is PreviewPage =>
					!!p && typeof p.url === 'string' && p.url !== '' && typeof p.title === 'string'
			)
			.map((p) => ({ url: p.url, title: p.title }))
			.slice(-MAX_PAGES);
		if (pages.length === 0) continue;
		const current = Number((entry as { current?: unknown }).current);
		all[root] = uniquePages({
			pages,
			current: Number.isInteger(current) && current >= 0 && current < pages.length ? current : 0
		});
	}
	return all;
}

/** The tabs without the one at `index`, and the one to show then. */
export function closePage({ pages, current }: PreviewPages, index: number): PreviewPages {
	const rest = pages.filter((_, i) => i !== index);
	const next = index < current ? current - 1 : Math.min(current, rest.length - 1);
	return { pages: rest, current: Math.max(next, 0) };
}

/** What a tab reads: the page's title, else the last part of its address. */
export function pageLabel(page: PreviewPage): string {
	if (page.title.trim()) return page.title.trim();
	const path = pageKey(page.url).replace(/[?].*$/, '').replace(/\/+$/, '');
	const last = path.slice(path.lastIndexOf('/') + 1);
	try {
		return decodeURIComponent(last) || page.url;
	} catch {
		return last || page.url;
	}
}
