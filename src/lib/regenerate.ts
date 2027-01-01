/** "Regenerate" for the last answer of a conversation. Pure, separate from
 *  the Svelte store so node:test can cover it. */

interface Msg {
	role: 'user' | 'assistant' | 'system';
	content: string;
	midTurn?: boolean;
	compacted?: boolean;
	superseded?: boolean;
	attachments?: { data?: string }[];
}

/** Index of the user message whose answer can be produced again, or null.
 *  It is the last real user message (not one typed into a running turn),
 *  followed by nothing but its own turn. An attachment whose content is no
 *  longer stored cannot be sent again, so such a turn is left alone. */
export function regenerateFrom(messages: readonly Msg[]): number | null {
	let from = -1;
	for (let i = messages.length - 1; i >= 0; i--) {
		const m = messages[i];
		if (m.role === 'user' && !m.midTurn) {
			from = i;
			break;
		}
		if (m.role === 'system' || m.compacted || m.superseded) return null;
	}
	if (from < 0 || from === messages.length - 1) return null;
	const user = messages[from];
	if (user.compacted || user.superseded) return null;
	if (user.attachments?.some((a) => a.data === undefined)) return null;
	return from;
}

/** Whether the user message at `index` can be edited and sent again: then
 *  everything after it is dropped. A real user message of its own turn, with
 *  no compaction at or after it (its summary stands for what came before and
 *  would lose its place) and no attachment whose content is gone. */
export function canEditAt(messages: readonly Msg[], index: number): boolean {
	const user = messages[index];
	if (!user || user.role !== 'user' || user.midTurn) return false;
	if (user.attachments?.some((a) => a.data === undefined)) return false;
	for (let i = index; i < messages.length; i++) {
		const m = messages[i];
		if (m.role === 'system' || m.compacted || m.superseded) return false;
	}
	return true;
}

/** How many later turns of the user an edit at `index` drops. */
export function turnsAfter(messages: readonly Msg[], index: number): number {
	let n = 0;
	for (let i = index + 1; i < messages.length; i++) {
		if (messages[i].role === 'user' && !messages[i].midTurn) n++;
	}
	return n;
}
