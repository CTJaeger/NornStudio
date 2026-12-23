/** Which conversations a save has to write. The history lives in one file
 *  per conversation, so a save carries only those whose stored form changed.
 *  Pure, separate from the Svelte store so node:test can cover it. */

export interface StoredForm {
	id: string;
	/** The conversation as it goes to disk. */
	json: string;
}

/** What is on disk, by conversation id. */
export type Saved = Map<string, string>;

export function pendingWrites(
	saved: ReadonlyMap<string, string>,
	list: readonly StoredForm[]
): { order: string[]; changed: StoredForm[] } {
	return {
		order: list.map((c) => c.id),
		changed: list.filter((c) => saved.get(c.id) !== c.json)
	};
}

/** After a save went through: `list` is what the disk holds now. */
export function markSaved(saved: Saved, list: readonly StoredForm[]): void {
	const kept = new Set(list.map((c) => c.id));
	for (const id of [...saved.keys()]) if (!kept.has(id)) saved.delete(id);
	for (const c of list) saved.set(c.id, c.json);
}
