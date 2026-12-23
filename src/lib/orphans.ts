/** Chat turns the backend still runs for a page that is gone. A turn's
 *  events go to the page that started it; after a reload nobody listens,
 *  nobody can answer its approval card, and it keeps its model slot — the
 *  next turn then waits for a slot that never comes free. A freshly loaded
 *  page has started nothing yet, so every live chat turn it finds is one of
 *  these. Reviews and audits are driven by the backend and stay. */
export function orphanedTurns(tasks: readonly { id: string; kind: string; status: string }[]): string[] {
	return tasks
		.filter((t) => t.kind === 'chat' && (t.status === 'running' || t.status === 'waiting_approval'))
		.map((t) => t.id);
}

/** Conversations whose running stream belongs to a task the registry shows
 *  as stopped. A stop from the agents view aborts the turn in the backend
 *  without a closing event on its channel, so the chat would wait for an end
 *  that never comes: the tab keeps its running dot, every new message is only
 *  queued, and the text written so far never lands in the message. */
export function stoppedStreams(
	tasks: readonly { status: string; cancel_channel: string | null }[],
	streams: readonly { channel: string; conversationId: string }[]
): string[] {
	if (streams.length === 0) return [];
	const stopped = new Set<string>();
	for (const t of tasks) {
		if (t.status === 'stopped' && t.cancel_channel !== null) stopped.add(t.cancel_channel);
	}
	return streams.filter((s) => stopped.has(s.channel)).map((s) => s.conversationId);
}
