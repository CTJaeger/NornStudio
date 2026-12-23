/** The web preview beside the chat (see commands/preview.rs). */
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { saveLocal } from './storage';
import { ui } from './ui.svelte';

export interface PreviewState {
	open: boolean;
	url: string;
	title: string;
	loading: boolean;
	phone: boolean;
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
		if (now) this.state = now;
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
