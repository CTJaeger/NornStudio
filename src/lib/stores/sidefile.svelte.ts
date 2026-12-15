/** The files shown as tabs of the side column: recorded changes of the
 *  model, each with its diff. */
import { fileChangeDiff, type FileDiff } from '../ipc';
import type { ChatMsg } from './chat.svelte';

export interface SideFile {
	path: string;
	fullPath: string;
	/** The message whose write the tab shows: the undo goes through it. */
	msg: ChatMsg;
	diff: FileDiff | null;
	error: string | null;
}

/** More tabs than this would not fit the strip: the oldest goes. */
const MAX_FILES = 4;

class SideFileStore {
	files = $state<SideFile[]>([]);
	/** The file opened last, and a count of the opens: the column brings
	 *  that tab to the front. */
	last = $state<{ fullPath: string; seq: number } | null>(null);

	async open(path: string, fullPath: string, backup: number | null, msg: ChatMsg): Promise<void> {
		this.last = { fullPath, seq: (this.last?.seq ?? 0) + 1 };
		const fresh: SideFile = { path, fullPath, msg, diff: null, error: null };
		const at = this.files.findIndex((f) => f.fullPath === fullPath);
		if (at >= 0) this.files[at] = { ...fresh, diff: this.files[at].diff };
		else this.files = [...this.files.slice(-(MAX_FILES - 1)), fresh];
		let diff: FileDiff | null = null;
		let error: string | null = null;
		try {
			diff = await fileChangeDiff(fullPath, backup);
		} catch (err) {
			error = String(err);
		}
		const now = this.files.findIndex((f) => f.fullPath === fullPath);
		if (now >= 0) this.files[now] = { ...fresh, diff, error };
	}

	close(fullPath: string): void {
		this.files = this.files.filter((f) => f.fullPath !== fullPath);
	}

	closeAll(): void {
		this.files = [];
	}
}

export const sideFile = new SideFileStore();
