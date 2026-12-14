/**
 * The terminal panel: commands the model ran, with their output. Kept in
 * memory only, never written anywhere (user ask 2026-12-11).
 */
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { t } from '../i18n';
import { pathWithin } from '../paths';
import { composer } from './composer.svelte';
import { ui } from './ui.svelte';

export interface TerminalInfo {
	id: number;
	title: string;
	cwd: string;
	status: 'running' | 'exited' | 'stopped';
	code: number | null;
	started_ms: number;
}

/** Output kept per command in the panel. */
const MAX_CHARS = 256 * 1024;

class TerminalStore {
	list = $state<TerminalInfo[]>([]);
	output = $state<Record<number, string>>({});
	activeId = $state<number | null>(null);
	/** Counts the commands the user started from the chat. */
	asked = $state(0);
	private started = false;
	/** Commands the user started and wants back in the chat: how many are
	 *  still to appear in the list, and the ones that run. */
	private awaited = 0;
	private handOver = new Set<number>();

	/** The commands of the open project; all of them without one. */
	get shown(): TerminalInfo[] {
		const root = ui.workspacePath;
		if (!root) return this.list;
		// Windows spells one folder in several cases (`d:\` and `D:\`).
		const fold = (path: string) => (/^[a-z]:|^\\\\/i.test(path) ? path.toLowerCase() : path);
		return this.list.filter((e) => pathWithin(fold(root), fold(e.cwd)) !== null);
	}

	get running(): number {
		return this.shown.filter((e) => e.status === 'running').length;
	}

	/** A shown command ended with an error. */
	get failed(): boolean {
		return this.shown.some((e) => e.status === 'exited' && e.code !== null && e.code !== 0);
	}

	async init(): Promise<void> {
		if (this.started) return;
		this.started = true;
		await listen<TerminalInfo[]>('terminal://changed', (e) => this.setList(e.payload));
		await listen<{ id: number; text: string; reset_line: boolean }>('terminal://output', (e) => {
			const { id, text, reset_line } = e.payload;
			let out = this.output[id] ?? '';
			if (reset_line) out = out.slice(0, out.lastIndexOf('\n') + 1);
			out += text;
			if (out.length > MAX_CHARS) {
				const cut = out.indexOf('\n', out.length - MAX_CHARS);
				out = out.slice(cut < 0 ? out.length - MAX_CHARS : cut + 1);
			}
			this.output[id] = out;
		});
		this.setList(await invoke<TerminalInfo[]>('terminal_list'));
	}

	private setList(list: TerminalInfo[]): void {
		const known = new Set(this.list.map((e) => e.id));
		this.list = list;
		for (const e of list) {
			if (this.awaited > 0 && !known.has(e.id)) {
				this.awaited -= 1;
				this.handOver.add(e.id);
			}
			if (e.status !== 'running' && this.handOver.delete(e.id)) this.toChat(e.id);
		}
		// The backend evicts finished commands past its cap; the panel drops
		// their output too instead of keeping every command it ever showed.
		const alive = new Set(list.map((e) => e.id));
		for (const key of Object.keys(this.output)) {
			const id = Number(key);
			if (!alive.has(id)) delete this.output[id];
		}
		for (const e of list) {
			if (!known.has(e.id) && this.output[e.id] === undefined) void this.load(e.id);
		}
		if (this.activeId === null || !list.some((e) => e.id === this.activeId)) {
			this.activeId = list.at(-1)?.id ?? null;
		} else {
			const newest = list.at(-1);
			if (newest && !known.has(newest.id) && known.size > 0) this.activeId = newest.id;
		}
	}

	private async load(id: number): Promise<void> {
		const text = await invoke<string>('terminal_output', { id });
		if (this.output[id] === undefined || this.output[id].length < text.length) {
			this.output[id] = text;
		}
	}

	stop(id: number): void {
		void invoke('terminal_stop', { id });
	}

	/** The marked part of a command's output, else its last lines, into the
	 *  chat's message box. */
	toChat(id: number, marked = ''): void {
		const entry = this.list.find((e) => e.id === id);
		const part = marked.trim() || tail(this.output[id] ?? '');
		if (!entry || !part) return;
		const head = t('terminal.chatText').replace('{cmd}', () => entry.title);
		composer.addText(`${head}\n\`\`\`\n${part}\n\`\`\``);
	}

	private start(command: string, args: Record<string, unknown>, back: boolean): void {
		if (back) this.awaited += 1;
		invoke(command, args).catch((err: unknown) => {
			if (back) this.awaited = Math.max(0, this.awaited - 1);
			ui.setStatus(String(err));
		});
	}

	/** Runs a command again, as the model ran it; its result goes to the
	 *  chat's message box. */
	rerun(id: number): void {
		this.start('terminal_rerun', { id }, true);
	}

	/** Runs a command line of the user in the open project. `back` hands the
	 *  result to the chat's message box. */
	run(line: string, shell: string | null, back: boolean): void {
		if (!ui.workspacePath) return;
		if (back) this.asked += 1;
		this.start('terminal_run', { line, shell, root: ui.workspacePath }, back);
	}

	close(id: number): void {
		delete this.output[id];
		void invoke('terminal_close', { id });
	}
}

/** The end of an output: what a reader wants of a finished command. */
function tail(text: string): string {
	return text.trimEnd().split('\n').slice(-60).join('\n');
}

export const terminal = new TerminalStore();
