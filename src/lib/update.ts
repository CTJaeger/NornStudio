/** When a start may ask the release feed again. Apart from the store so
 *  node:test covers it. */
const DAY_MS = 24 * 60 * 60 * 1000;

/** True when a start may ask again (`last` = when it asked before; a value
 *  that is no past time counts as never). */
export function due(last: number, now: number): boolean {
	return !Number.isFinite(last) || last <= 0 || last > now || now - last >= DAY_MS;
}
