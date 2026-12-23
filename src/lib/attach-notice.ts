/** What a send says about attachments that do not go out with it — pure, so
 *  node:test can cover it without the Svelte store. */

/** Names of the attachments of a NEW message that the wire filter dropped
 *  although they carry a payload (an image for a model without image input):
 *  said at send time, never dropped silently. `sent` holds the very objects
 *  of `attached` that passed the filter. */
export function droppedNames(
	attached: readonly { name: string; data?: string | null }[] | undefined,
	sent: readonly { name: string }[] | undefined
): string[] {
	if (!attached) return [];
	const kept = new Set<unknown>(sent ?? []);
	return attached.filter((a) => !!a.data && !kept.has(a)).map((a) => a.name);
}

/** The names not yet reported for this conversation; marks them reported.
 *  A placeholder attachment stays in the context for many turns, and its
 *  notice is worth showing once, not on every send. */
export function freshNames(seen: Set<string>, conversationId: string, names: readonly string[]): string[] {
	const fresh: string[] = [];
	for (const name of names) {
		const key = `${conversationId}\n${name}`;
		if (seen.has(key)) continue;
		seen.add(key);
		fresh.push(name);
	}
	return fresh;
}
