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
