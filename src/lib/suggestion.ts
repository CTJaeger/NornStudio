/**
 * The reply the model proposes for the user. It arrives as a tag at the end
 * of the answer (the backend asks for it) and never shows in the transcript.
 */
const TAG = 'norn-reply';
const CLOSED = new RegExp(`<${TAG}>([\\s\\S]*?)</${TAG}>`, 'g');
const OPEN_END = new RegExp(`<${TAG}>[\\s\\S]*$`);
const MAX_CHARS = 120;

/** Text without the tag, also while only its first characters have arrived. */
export function stripSuggestion(text: string): string {
	if (!text.includes('<')) return text;
	let out = text.replace(CLOSED, '').replace(OPEN_END, '');
	const at = out.lastIndexOf('<');
	if (at !== -1 && `<${TAG}>`.startsWith(out.slice(at)) && out.length - at > 1) {
		out = out.slice(0, at);
	}
	return out === text ? text : out.trimEnd();
}

/** The proposed reply, or null when the answer does not end with one. */
export function findSuggestion(text: string): string | null {
	const end = new RegExp(`<${TAG}>([^<]*)(?:</${TAG}>)?\\s*$`).exec(text);
	const reply = end?.[1].replace(/\s+/g, ' ').trim() ?? '';
	// A question is the model talking, not the user's answer to it.
	return reply !== '' && reply.length <= MAX_CHARS && !reply.includes('?') ? reply : null;
}
