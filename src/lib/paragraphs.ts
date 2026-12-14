/**
 * The part of a growing answer that will not change any more: everything up
 * to the last blank line outside a code block. A paragraph, a list or a code
 * block shows when it is whole, not word by word.
 */
const FENCE = /^ {0,3}(`{3,}|~{3,})/;

export function settledProse(text: string): string {
	let cut = 0;
	let at = 0;
	let fence: string | null = null;
	while (at < text.length) {
		const end = text.indexOf('\n', at);
		// The last line is still being written.
		if (end === -1) break;
		const line = text.slice(at, end);
		const mark = FENCE.exec(line)?.[1] ?? null;
		if (fence === null) {
			if (mark !== null) fence = mark;
			else if (line.trim() === '') cut = end + 1;
		} else if (mark !== null && mark[0] === fence[0] && mark.length >= fence.length) {
			fence = null;
		}
		at = end + 1;
	}
	return text.slice(0, cut).trimEnd();
}
