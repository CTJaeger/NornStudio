/** What is typed but not sent, kept per conversation: switching the chat tab
 *  used to carry the text and the attachments into the other chat. Pure, so
 *  node:test can cover it without the view. */

export interface ComposerDraft<A = unknown> {
	input: string;
	pending: A[];
}

function isEmpty(d: ComposerDraft): boolean {
	return d.input === '' && d.pending.length === 0;
}

/** The composer content after the active conversation changed from `from`
 *  to `to`; `drafts` is updated in place. What was typed stays behind with
 *  the conversation it was typed in and comes back on return. A composer
 *  without a conversation (a chat not yet started) belongs to whatever
 *  conversation opens next — its first send creates one — so its content is
 *  carried along instead of being put away. */
export function switchDraft<A>(
	drafts: Map<string, ComposerDraft<A>>,
	from: string | null,
	to: string | null,
	current: ComposerDraft<A>
): ComposerDraft<A> {
	if (from === null) {
		if (!isEmpty(current)) return current;
	} else if (isEmpty(current)) {
		drafts.delete(from);
	} else {
		drafts.set(from, current);
	}
	if (to === null) return { input: '', pending: [] };
	const next = drafts.get(to);
	drafts.delete(to);
	return next ?? { input: '', pending: [] };
}

/** The composer after a send was not taken: the text and attachments go
 *  back in front of whatever was typed in the meantime. */
export function restoreDraft<A>(current: ComposerDraft<A>, lost: ComposerDraft<A>): ComposerDraft<A> {
	const input =
		current.input.trim() === ''
			? lost.input
			: lost.input.trim() === ''
				? current.input
				: `${lost.input}\n${current.input}`;
	return { input, pending: [...lost.pending, ...current.pending] };
}
