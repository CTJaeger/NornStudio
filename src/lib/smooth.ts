/** The even flow of a running answer: a model delivers its text in uneven
 *  bursts, and shown as it arrives the text jumps. The view reveals it at a
 *  steady pace instead and catches up gently when the model is faster. */

/** Characters per second the reveal never falls below. */
const MIN_RATE = 40;
/** Share of the backlog revealed per second: the larger the backlog, the
 *  faster the flow — the view stays about a quarter second behind. */
const CATCH_UP = 4;

/** How much of `target` characters shows after `dtMs` more milliseconds,
 *  when `shown` showed before. Fractional: the caller keeps the fraction and
 *  cuts the text at the whole number. */
export function advance(shown: number, target: number, dtMs: number): number {
	if (shown >= target) return target;
	const rate = Math.max(MIN_RATE, (target - shown) * CATCH_UP);
	return Math.min(target, shown + (rate * dtMs) / 1000);
}
