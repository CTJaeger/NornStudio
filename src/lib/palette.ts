/** The command palette's search. Pure, apart from the component so
 *  node:test covers it. */

export interface PaletteEntry {
	id: string;
	label: string;
	/** What kind of thing it is (view, chat, project), shown beside it. */
	hint?: string;
}

const MAX_SHOWN = 50;

/** The entries that hold every word of the query, in their given order —
 *  those whose label starts with the query first. No query shows the list
 *  as it is. */
export function rank<T extends PaletteEntry>(entries: readonly T[], query: string): T[] {
	const q = query.trim().toLowerCase();
	if (!q) return entries.slice(0, MAX_SHOWN);
	const words = q.split(/\s+/);
	const first: T[] = [];
	const rest: T[] = [];
	for (const entry of entries) {
		const text = `${entry.label} ${entry.hint ?? ''}`.toLowerCase();
		if (!words.every((w) => text.includes(w))) continue;
		(entry.label.toLowerCase().startsWith(q) ? first : rest).push(entry);
	}
	return [...first, ...rest].slice(0, MAX_SHOWN);
}

/** The selection after an arrow key: it wraps around. */
export function step(index: number, count: number, by: 1 | -1): number {
	return count === 0 ? 0 : (index + by + count) % count;
}
