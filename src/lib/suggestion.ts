/**
 * The reply the model proposes for the user. It arrives as a tag at the end
 * of the answer (the backend asks for it) and never shows in the transcript.
 */
const TAG = 'norn-reply';
const CLOSED = new RegExp(`<${TAG}>([\\s\\S]*?)</${TAG}>`, 'g');
const OPEN_END = new RegExp(`<${TAG}>[\\s\\S]*$`);
const MAX_CHARS = 120;
/** How far back from the end of the answer its question may stand: a short
 *  list of choices may follow it. */
const QUESTION_TAIL = 300;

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

/** German and English function words — enough to tell a short draft's
 *  language without a linguistics stack. Token sets (not regex \b): German
 *  umlauts are not \w, so word boundaries would misread "für". */
const DE_WORDS = new Set([
	'und', 'nicht', 'für', 'ich', 'ist', 'mit', 'der', 'die', 'das', 'ein', 'eine', 'einen',
	'zu', 'im', 'am', 'es', 'sie', 'wir', 'auf', 'aber', 'wenn', 'dann', 'noch', 'schon',
	'mal', 'kann', 'soll', 'muss', 'hat', 'haben', 'hatte', 'wird', 'wurde', 'ja', 'nein',
	'leg', 'mach', 'mache', 'machst', 'bauen', 'passt', 'gut', 'weiter', 'danke', 'bitte',
	'los', 'über', 'nach', 'bei', 'vom', 'zum', 'zur', 'als', 'wie', 'was', 'wer', 'wo'
]);
const EN_WORDS = new Set([
	'the', 'and', 'for', 'with', 'not', 'is', 'are', 'was', 'were', 'you', 'your', 'we',
	'let', 'lets', 'yes', 'no', 'should', 'shall', 'can', 'will', 'would', 'looks', 'looked',
	'right', 'ok', 'okay', 'go', 'start', 'begin', 'continue', 'skip', 'build', 'done',
	'good', 'sure', 'ahead', 'proceed', 'next'
]);

/** The language a short line most likely speaks; null when the line carries
 *  no signal or both languages equally (the guard then stays silent). */
export function lineLanguage(text: string): 'de' | 'en' | null {
	let de = 0;
	let en = 0;
	for (const w of text.toLowerCase().split(/[^a-zäöüß]+/)) {
		if (DE_WORDS.has(w)) de++;
		else if (EN_WORDS.has(w)) en++;
	}
	if (de === en) return null;
	return de > en ? 'de' : 'en';
}

/** The most replies offered side by side. */
const MAX_REPLIES = 3;

/** The proposed reply, or null when the answer does not end with one. */
export function findSuggestion(text: string): string | null {
	return findSuggestions(text)[0] ?? null;
}

/** The replies the answer ends with, in its order: one, or up to three when
 *  the question has that many answers. Empty when it ends with none. */
export function findSuggestions(text: string): string[] {
	const one = `<${TAG}>[^<]*(?:</${TAG}>)?\\s*`;
	const end = new RegExp(`(?:${one})+$`).exec(text);
	if (!end) return [];
	const replies: string[] = [];
	for (const part of end[0].matchAll(new RegExp(`<${TAG}>([^<]*)`, 'g'))) {
		const short = checkedReply(text, part[1]);
		const reply = short === null ? null : named(text, short);
		if (reply !== null && !replies.includes(reply)) replies.push(reply);
	}
	return replies.slice(0, MAX_REPLIES);
}

/** A reply that is only the mark of a choice ("A", "2") with the name the
 *  answer gave that choice: "A — Klassisch & seriös". A button that reads
 *  "A" says nothing. The reply stays as it is when no such line is there. */
function named(text: string, reply: string): string {
	if (!/^(?:[A-Za-z]|\d{1,2})$/.test(reply)) return reply;
	const mark = reply.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
	const line = new RegExp(
		`^[ \\t]*(?:[-*+]|#{1,6})?[ \\t]*(?:\\*\\*|__)?(?:\\w+[ \\t]+)?${mark}[ \\t]*[—–:.)-][ \\t]*([^\\n]+)$`,
		'im'
	).exec(stripSuggestion(text));
	if (!line) return reply;
	// The name ends where the line goes on to something else: the closing
	// bold mark, a bracket, a file name in code.
	const name = line[1].split(/\*\*|__|[(`]/)[0].replace(/[\s:—–-]+$/, '').trim();
	const full = `${reply} — ${name}`;
	return name === '' || full.length > MAX_CHARS ? reply : full;
}

function checkedReply(text: string, raw: string): string | null {
	const reply = raw.replace(/\s+/g, ' ').trim();
	// A question is the model talking, not the user's answer to it.
	if (reply === '' || reply.length > MAX_CHARS || /[?？]/.test(reply)) return null;
	// Only an answer that asks has a reply to propose: after a report the
	// line tends to hold the model's own next words, not the user's.
	const asked = stripSuggestion(text).slice(-QUESTION_TAIL);
	if (!/[?？]/.test(asked)) return null;
	// The draft answers the question above it: when the two plainly speak
	// different languages the draft is the model leaking another one (user
	// report 2026-12-17: German <norn-reply> hints under an English question
	// despite the interface-language instruction). A wrong-language suggestion
	// is worse than none — drop it.
	const replyLang = lineLanguage(reply);
	const askedLang = lineLanguage(asked);
	if (replyLang !== null && askedLang !== null && replyLang !== askedLang) return null;
	return reply;
}
