/** The queue of messages typed while a turn runs — the pure part, separate
 *  from the Svelte store so node:test can cover it. */

/** One waiting message. `injected` says it was also handed to the running
 *  turn; only such an entry can be retired by that turn's `injected` event. */
export interface QueuedMsg<A = unknown> {
	id: string;
	conversationId: string;
	text: string;
	attachments: A[];
	injected?: boolean;
}

/** The entry an `injected` event retires: the oldest one of that conversation
 *  that really was handed to the turn and carries the same text. An entry
 *  that was only queued (typed during a compaction, before the stream, or its
 *  hand-over failed) is never matched — retiring "the oldest" lost that
 *  message and sent the injected one a second time. -1 when none matches. */
export function injectedIndex(
	queue: readonly QueuedMsg[],
	conversationId: string,
	text: string
): number {
	return queue.findIndex(
		(q) => q.conversationId === conversationId && q.injected === true && q.text === text
	);
}

/** The queue after a turn of `conversationId` ended: what that turn did not
 *  take is no longer handed to anything. */
export function clearInjected<A>(queue: readonly QueuedMsg<A>[], conversationId: string): QueuedMsg<A>[] {
	return queue.map((q) =>
		q.conversationId === conversationId && q.injected ? { ...q, injected: false } : q
	);
}

/** "Send now" on the `index`-th waiting message of a conversation: that
 *  entry, and the conversation's other entries as they go back into the
 *  queue — handed to nothing, since the turn they were handed to is stopped.
 *  Null when there is no such entry. */
export function takeForSendNow<A>(
	queue: readonly QueuedMsg<A>[],
	conversationId: string,
	index: number
): { entry: QueuedMsg<A>; rest: QueuedMsg<A>[] } | null {
	const mine = queue.filter((q) => q.conversationId === conversationId);
	const entry = mine[index];
	if (!entry) return null;
	return {
		entry,
		rest: mine.filter((q) => q !== entry).map((q) => ({ ...q, injected: false }))
	};
}
