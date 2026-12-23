/** Which files a rewind to a checkpoint takes back. Pure, separate from the
 *  Svelte store so node:test can cover it. */

interface Change {
	path: string;
	full_path: string;
	/** The version kept from before the write; null when it created the file. */
	backup: number | null;
	undone?: boolean;
}

interface Msg {
	tools?: { change?: Change }[];
}

export interface FileRewind {
	/** As the model named it, for messages. */
	path: string;
	fullPath: string;
	/** The version to put back; null removes a file the later turns created. */
	backup: number | null;
}

function changesOf(messages: readonly Msg[]): Change[] {
	return messages.flatMap((m) => (m.tools ?? []).flatMap((t) => (t.change ? [t.change] : [])));
}

const key = (c: Change): string => `${c.full_path}\n${c.backup ?? 'new'}`;

/** The writes the current history holds beyond the checkpoint's, reduced to
 *  one step per file: the state from before its FIRST later write. A write
 *  the user already took back by hand is left alone. */
export function filesToRewind(current: readonly Msg[], checkpoint: readonly Msg[]): FileRewind[] {
	const known = new Map<string, number>();
	for (const c of changesOf(checkpoint)) known.set(key(c), (known.get(key(c)) ?? 0) + 1);
	const out = new Map<string, FileRewind>();
	const taken = new Set<string>();
	for (const c of changesOf(current)) {
		const left = known.get(key(c)) ?? 0;
		if (left > 0) {
			known.set(key(c), left - 1);
			continue;
		}
		if (taken.has(c.full_path)) continue;
		taken.add(c.full_path);
		if (!c.undone) out.set(c.full_path, { path: c.path, fullPath: c.full_path, backup: c.backup });
	}
	return [...out.values()];
}
