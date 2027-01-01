/** The web preview beside the chat (see commands/preview.rs). */
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { saveLocal } from './storage';
import { ui } from './ui.svelte';
import { chat } from './chat.svelte';
import {
	closePage,
	pageKey,
	placePage,
	readPages,
	tabsKey,
	uniquePages,
	type PreviewPage,
	type PreviewPages
} from '../previewPages';

export interface PreviewState {
	open: boolean;
	url: string;
	title: string;
	loading: boolean;
	phone: boolean;
	/** Counts the pages opened on purpose. */
	opens?: number;
}

export interface PickedElement {
	selector: string;
	html: string;
	text: string;
	x: number;
	y: number;
	width: number;
	height: number;
}

const WIDTH_KEY = 'norn.preview.width';
const LAST_KEY = 'norn.preview.last';
const PAGES_KEY = 'norn.preview.pages';

function readLast(): Record<string, string> {
	try {
		const value: unknown = JSON.parse(localStorage.getItem(LAST_KEY) ?? '{}');
		return value && typeof value === 'object' ? (value as Record<string, string>) : {};
	} catch {
		return {};
	}
}

class PreviewStore {
	/** The panel is shown. */
	shown = $state(false);
	state = $state<PreviewState>({ open: false, url: '', title: '', loading: false, phone: false });
	frame = $state<{ src: string; width: number; height: number } | null>(null);
	/** Where the model clicks, in page pixels; `seq` counts the clicks. */
	pointer = $state<{ x: number; y: number; seq: number } | null>(null);
	/** Faults of the shown page: console errors, failed requests. */
	problems = $state<string[]>([]);
	width = $state(Number(localStorage.getItem(WIDTH_KEY)) || 560);
	/** The page each project showed last. */
	private last = $state<Record<string, string>>(readLast());
	private started = false;
	/** The chat whose page the browser was last set to (showChat). */
	private shownChat: string | null = null;
	/** The page just asked for. Until it shows (or a few seconds pass), what
	 *  the browser reports is still the page left behind, and no tab. */
	private expecting: { key: string; until: number } | null = null;
	/** The tabs of each chat: they stay when the preview closes and over a
	 *  restart, as the editor's do. */
	private tabs = $state<Record<string, PreviewPages>>(readPages(localStorage.getItem(PAGES_KEY)));
	private opens = 0;
	/** A page was opened on purpose and has not shown up yet. */
	private opening = false;

	/** Each chat has its own tabs, as it has its own work. */
	private get tabsKey(): string {
		return tabsKey(ui.workspacePath, chat.activeId);
	}

	/** The pages of the open chat, one tab each. */
	get pages(): PreviewPage[] {
		return this.tabs[this.tabsKey]?.pages ?? [];
	}

	/** The tab that is shown. */
	get current(): number {
		return this.tabs[this.tabsKey]?.current ?? 0;
	}

	/** Opens a page whose address is known, and waits for it. */
	private go(url: string): void {
		this.expecting = { key: pageKey(url), until: Date.now() + 4000 };
		void this.openUrl(url);
	}

	/** Another chat is shown: its tabs, and its page in the browser — or an
	 *  empty one where it has none. The browser only changes when it runs. */
	showChat(id: string | null): void {
		if (id === this.shownChat) return;
		this.shownChat = id;
		if (!this.state.open) return;
		const wanted = this.pages[this.current]?.url ?? 'about:blank';
		if (pageKey(wanted) !== pageKey(this.state.url)) this.go(wanted);
	}

	private setPages(given: PreviewPages): void {
		// The panel lists the tabs by their page: one twice would break it.
		const next = uniquePages(given);
		const key = this.tabsKey;
		const was = this.tabs[key];
		if (JSON.stringify(was ?? { pages: [], current: 0 }) === JSON.stringify(next)) return;
		// Written last, so the chats used least are the first in the list.
		const { [key]: _, ...rest } = this.tabs;
		this.tabs = next.pages.length > 0 ? { ...rest, [key]: next } : rest;
		saveLocal(PAGES_KEY, JSON.stringify(this.tabs));
	}

	/** Keeps the tabs in step with what the browser shows. */
	private track(now: PreviewState): void {
		if (!now.open) {
			// The next browser counts from the start again.
			this.opens = 0;
			this.opening = false;
			this.expecting = null;
			return;
		}
		if ((now.opens ?? 0) !== this.opens) {
			this.opens = now.opens ?? 0;
			this.opening = true;
		}
		if (this.expecting) {
			const arrived = pageKey(now.url) === this.expecting.key;
			if (!arrived && Date.now() < this.expecting.until) return;
			this.expecting = null;
		}
		if (!now.url || now.url === 'about:blank') return;
		const shown = this.pages[this.current];
		const same = shown !== undefined && pageKey(shown.url) === pageKey(now.url);
		const next = placePage(
			{ pages: this.pages, current: this.current },
			now.url,
			now.title,
			this.opening
		);
		this.setPages(next);
		// The opened page has arrived: once another address shows, or the
		// same one has loaded again.
		if (!same || !now.loading) this.opening = false;
	}

	/** Shows the page of a tab. With the browser closed — after a restart —
	 *  that starts it, on the shown tab too. */
	showPage(index: number): void {
		const page = this.pages[index];
		if (!page || (index === this.current && this.state.open)) return;
		this.setPages({ pages: this.pages, current: index });
		this.go(page.url);
	}

	/** Closes a tab. Without the last one the browser has nothing to show
	 *  and ends; the panel stays. */
	closeTab(index: number): void {
		if (!this.pages[index]) return;
		const wasShown = index === this.current;
		const next = closePage({ pages: this.pages, current: this.current }, index);
		this.setPages(next);
		if (!this.state.open) return;
		if (next.pages.length === 0) {
			this.expecting = null;
			void invoke('preview_close');
		} else if (wasShown) {
			this.go(next.pages[next.current].url);
		}
	}

	/** The page the open project showed last. */
	get lastUrl(): string {
		return this.last[ui.workspacePath ?? ''] ?? '';
	}

	private remember(url: string): void {
		const key = ui.workspacePath ?? '';
		if (!url || url === 'about:blank' || this.last[key] === url) return;
		this.last[key] = url;
		saveLocal(LAST_KEY, JSON.stringify(this.last));
	}

	async init(): Promise<void> {
		if (this.started) return;
		this.started = true;
		await listen<PreviewState>('preview://state', (e) => {
			// The model opened a page: the user sees it right away.
			if (e.payload.open && !this.state.open) this.shown = true;
			// Another page: its faults start anew.
			if (!e.payload.open || (e.payload.loading && !this.state.loading)) this.problems = [];
			this.state = e.payload;
			this.track(e.payload);
			if (e.payload.open) this.remember(e.payload.url);
			else this.frame = null;
		});
		await listen<{ data: string; width: number; height: number }>('preview://frame', (e) => {
			this.frame = {
				src: `data:image/jpeg;base64,${e.payload.data}`,
				width: e.payload.width,
				height: e.payload.height
			};
		});
		await listen<string>('preview://problem', (e) => {
			this.problems = [...this.problems.slice(-49), e.payload];
		});
		await listen<{ x: number; y: number }>('preview://pointer', (e) => {
			this.pointer = { x: e.payload.x, y: e.payload.y, seq: (this.pointer?.seq ?? 0) + 1 };
		});
		const now = await invoke<PreviewState | null>('preview_status');
		if (now) {
			this.state = now;
			this.track(now);
		}
	}

	saveWidth(): void {
		saveLocal(WIDTH_KEY, String(Math.round(this.width)));
	}

	async openUrl(url: string): Promise<void> {
		try {
			await invoke('preview_open', { url, root: ui.workspacePath });
		} catch (err) {
			ui.setStatus(String(err));
		}
	}

	nav(action: 'back' | 'forward' | 'reload'): void {
		invoke('preview_nav', { action }).catch((err: unknown) => ui.setStatus(String(err)));
	}

	device(phone: boolean): void {
		invoke('preview_device', { phone }).catch((err: unknown) => ui.setStatus(String(err)));
	}

	resize(width: number, height: number): void {
		void invoke('preview_resize', { width, height, scale: window.devicePixelRatio || 1 }).catch(
			() => {}
		);
	}

	input(event: Record<string, unknown>): void {
		void invoke('preview_input', { event }).catch(() => {});
	}

	/** The element at a point of the page. */
	pick(x: number, y: number): Promise<PickedElement | null> {
		return invoke<PickedElement | null>('preview_pick', { x, y });
	}

	/** Ends the browser and hides the panel. */
	close(): void {
		this.shown = false;
		void invoke('preview_close');
	}
}

export const preview = new PreviewStore();
