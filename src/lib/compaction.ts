/** Window-budget arithmetic for auto-compaction, pure so the behaviour tests
 *  can run it without the Svelte store. ONE char count for the in-context
 *  wire cost: text plus attachment payload. The keep-budget walker once
 *  counted text only and judged an attachment-heavy history "already fits the
 *  keep budget" while the model carried 425k chars (user report 2026-12-16);
 *  every estimate/keep-budget/re-anchor site goes through here so trigger,
 *  pre-check and boundary can never disagree again. The wire never carries
 *  tool-call arguments (the transcript's `tools` entries are UI metadata), so
 *  text + attachment payload is the complete wire cost of a message. */

/** Rough chars-per-token estimate shared with the backend estimator. */
export const CHARS_PER_TOKEN = 4;

/** Flat token cost of one image, the same number the backend estimator uses
 *  (IMAGE_TOKEN_ESTIMATE in runner.rs): a server counts image tokens from the
 *  pixel size, never from the payload length. */
export const IMAGE_TOKEN_ESTIMATE = 2048;

/** What the counts need to know about one attachment. */
export interface ContextAttachment {
	data?: string | null;
	kind?: string;
}

/** Structural message shape the char counts need. */
export interface ContextMsg {
	content: string;
	attachments?: ContextAttachment[];
	superseded?: boolean;
}

/** Chars a message's attachments add on top of `content`, by the backend's
 *  rule so both sides judge the same history alike: an image is a flat
 *  IMAGE_TOKEN_ESTIMATE, every other file its payload at the chars/4 rate of
 *  text, a placeholder without payload nothing. Counting an image by its
 *  base64 length made one screenshot weigh ~50k tokens here and 2k there —
 *  the strip read far over 100% without a calibration and an image message
 *  alone broke the keep budget of a small window. */
export function attachmentChars(m: { attachments?: ContextAttachment[] }): number {
	if (!m.attachments) return 0;
	let n = 0;
	for (const a of m.attachments) {
		if (!a.data) continue;
		n += a.kind === 'image' ? IMAGE_TOKEN_ESTIMATE * CHARS_PER_TOKEN : a.data.length;
	}
	return n;
}

/** Chars ONE message contributes to the model context. */
export function messageInContextChars(m: {
	content: string;
	attachments?: ContextAttachment[];
}): number {
	return m.content.length + attachmentChars(m);
}

/** Chars of the messages the model actually sees; superseded ones never enter
 *  the context. */
export function inContextChars(messages: ContextMsg[]): number {
	return messages.reduce((sum, m) => (m.superseded ? sum : sum + messageInContextChars(m)), 0);
}

/** Whether a mid-turn-paused turn may resume WITHOUT a compaction: the
 *  frontend estimate of the PERSISTED history sits below the backend pause
 *  level, so the pause pressure lived in the paused turn's in-memory tool
 *  traffic — rounds are never persisted as messages — and a fresh turn from
 *  the persisted history cannot re-pause. Stopping the turn here ends the
 *  task silently (user report 2026-12-18: a 61-round build turn paused at
 *  85% on its tool traffic; the persisted history fit the keep budget, so
 *  compaction refused to resume and the phase stopped mid-work). An unknown
 *  window answers false — without one the pause level cannot be judged. */
export function safeToResumeWithoutCompact(
	estimate: number,
	window: number | null,
	pauseRatio: number
): boolean {
	return window !== null && window > 0 && estimate < window * pauseRatio;
}

/** The index where the kept tail starts: walk newest-back, skip superseded
 *  messages (out of the model context — they count neither toward the keep
 *  budget nor into the tail), stop at the keep budget. Always keeps at least
 *  the newest message, even over budget. applyCompact marks everything before
 *  it superseded; the paused-retry summarizes exactly this portion — the two
 *  must agree on the boundary. */
export function keepFromIndex(messages: ContextMsg[], window: number, keepRatio: number): number {
	const keepBudgetChars = Math.floor(window * keepRatio * CHARS_PER_TOKEN);
	let kept = 0;
	let keepFrom = messages.length;
	for (let i = messages.length - 1; i >= 0; i--) {
		const m = messages[i];
		if (m.superseded) continue;
		const len = messageInContextChars(m);
		if (kept + len > keepBudgetChars && i < messages.length - 1) break;
		kept += len;
		keepFrom = i;
	}
	return keepFrom;
}