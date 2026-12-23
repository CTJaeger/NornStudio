/** Turn-fidelity helpers (plan: .agent-plan-turn-fidelity.md, 2026-12-13).
 *  Pure functions, separate from the Svelte store so node:test can cover
 *  them without running any rune machinery. */

/** The live context-strip value during a streaming turn: the conversation's
 *  calibrated estimate at turn start, plus whatever the backend's estimate
 *  grew beyond its FIRST ANCHORED event of this turn.
 *
 *  The backend's raw number is a chars/4 wire guess — inflated ~1.8x on
 *  dense content — while the post-turn value is calibrated against the
 *  server's real input_tokens. Showing the raw number mid-turn and the
 *  calibrated one after made the strip jump DOWN at every turn end, which
 *  read as "the content reset" (user report 2026-12-13). The blend never
 *  dips below the calibrated base and never shows the uncalibrated spike:
 *
 *  - No calibrated base (fresh conversation): the raw streamed value —
 *    chars/4 is the only basis there is, unchanged behavior.
 *  - Before the first ANCHORED context_size event: the base (the strip
 *    shows the calibrated number from the turn's start). Round 1's
 *    pre-usage estimate is the raw chars/4 wire guess (~2.6x high on dense
 *    content) and must not become the growth reference — a reference built
 *    on it sawed the strip at every turn-end re-anchor.
 *  - With a base: base + max(0, streamed − est0), where est0 is the
 *    backend's first anchored estimate of this turn — the growth reference
 *    on a true-token basis.
 */
export function turnEstimate(
	estBase: number | null | undefined,
	est0: number | null | undefined,
	streamed: number | undefined,
	fallback: number
): number {
	if (estBase === null || estBase === undefined) return streamed ?? fallback;
	if (streamed === undefined) return estBase;
	if (est0 === null || est0 === undefined) return estBase;
	return estBase + Math.max(0, streamed - est0);
}

/** The token count a finished turn calibrates the NEXT turn's estimate on,
 *  or null without a usage report (no calibration, as before).
 *
 *  The usage of `done` is the LAST round's: its input holds the whole tool
 *  traffic of the turn, which is never stored as messages and does not ride
 *  the next turn. Anchoring on it left the estimate far too high after a
 *  tool-heavy turn (60k of history read as 150k): the next send compacted
 *  without need, "still near the limit" showed wrongly, and a paused task
 *  could stay stopped. The backend's first anchored estimate of the turn IS
 *  the first reporting round's input — system section plus the history that
 *  was sent — which is exactly what the stored history costs. The smaller of
 *  the two is taken, so a server that reports less at the end still wins. */
export function calibrationTokens(
	firstAnchored: number | null | undefined,
	lastInput: number | null | undefined
): number | null {
	if (lastInput === null || lastInput === undefined) return null;
	if (firstAnchored === null || firstAnchored === undefined) return lastInput;
	return Math.min(firstAnchored, lastInput);
}

/** Whether a finished turn gets the no-tool-use flag: its answer reported
 *  work (`held`, the backend's guard) while the model called nothing though
 *  tools WERE available. A plain reply is never flagged. `toolActivity` is
 *  the number of tool entries the frontend observed for the turn — an
 *  independent cross-check that the backend's round count and the event
 *  stream agree before the answer is marked. */
export function noToolsFlag(
	toolRounds: number | null | undefined,
	toolsEnabled: boolean | null | undefined,
	toolActivity: number,
	held: boolean | null | undefined
): boolean {
	return held === true && toolActivity === 0 && toolsEnabled === true && toolRounds === 0;
}