/** Display helpers for a tool call whose JSON arguments are still streaming:
 *  the text is an unfinished JSON object, so JSON.parse cannot read it yet. */

/** Only the tail is shown; a long file must not re-render in full per tick. */
const TAIL_CHARS = 20_000;

/** The `path` argument once it has fully arrived, else ''. */
export function draftPath(args: string): string {
	const match = /"path"\s*:\s*("(?:[^"\\]|\\.)*")/.exec(args);
	if (!match) return '';
	try {
		return JSON.parse(match[1]) as string;
	} catch {
		return '';
	}
}

/** The still-escaped `content` value received so far, or null before it starts. */
function rawContent(args: string): string | null {
	const match = /"content"\s*:\s*"/.exec(args);
	if (!match) return null;
	const start = match.index + match[0].length;
	let end = start;
	while (end < args.length && args[end] !== '"') end += args[end] === '\\' ? 2 : 1;
	return args.slice(start, end);
}

/** Approximate size in characters of what is being written. */
export function draftSize(args: string): number {
	return rawContent(args)?.length ?? 0;
}

/** Readable text of the draft: the file content for writes, else the raw
 *  arguments; capped to the tail. */
export function draftBody(args: string): string {
	const raw = rawContent(args);
	if (raw === null) return args.slice(-TAIL_CHARS);
	let tail = raw;
	if (raw.length > TAIL_CHARS) {
		tail = raw.slice(-TAIL_CHARS);
		// Resume at a line start: the cut may split an escape sequence.
		const newline = tail.indexOf('\\n');
		if (newline !== -1) tail = tail.slice(newline + 2);
	}
	const escapes: Record<string, string> = { n: '\n', t: '\t', r: '', b: '', f: '' };
	return tail.replace(/\\(?:u([0-9a-fA-F]{4})|([^u]))/g, (_, hex?: string, ch?: string) =>
		hex !== undefined ? String.fromCharCode(parseInt(hex, 16)) : (escapes[ch ?? ''] ?? ch ?? '')
	);
}
