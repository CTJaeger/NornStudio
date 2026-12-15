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
