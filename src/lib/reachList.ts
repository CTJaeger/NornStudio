/** What the model picker knows of each provider's server. */
export type Reach = 'unknown' | 'ok' | 'down';

/** Whether a fresh model list replaces the kept one. An empty answer never
 *  does: a server that is up but lists nothing keeps what was known. */
export function listChanged(kept: readonly string[] | undefined, fresh: readonly string[]): boolean {
	if (fresh.length === 0) return false;
	if (!kept || kept.length !== fresh.length) return true;
	return fresh.some((m, i) => m !== kept[i]);
}

/** A model of a server that does not answer cannot be picked — except the one
 *  that is picked already, which stays shown. */
export function pickable(reach: Reach | undefined, isCurrent: boolean): boolean {
	return isCurrent || reach !== 'down';
}

/** Drops the entries of providers that are gone. */
export function keepKnown<T>(all: Record<string, T>, ids: readonly string[]): Record<string, T> {
	const out: Record<string, T> = {};
	for (const id of ids) if (id in all) out[id] = all[id];
	return out;
}
