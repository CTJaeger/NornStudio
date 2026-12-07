/**
 * Markdown rendering for chat messages: marked → sanitized HTML.
 *
 * Security: model output is untrusted. Everything is run through DOMPurify
 * before it reaches the DOM, with an explicit forbid list covering every
 * element that can reference an external resource (img, svg/image, video,
 * audio, style with url(), iframe, object, embed, form) — the CSP in
 * tauri.conf.json is the second line of defense, not the first. Local
 * images are surfaced as explicit thumbnail chips opened via the built-in
 * viewer instead, so no message can trigger an outbound fetch, script
 * execution, or window navigation to remote content.
 */
import { marked } from 'marked';
import DOMPurify from 'dompurify';

marked.setOptions({ gfm: true, breaks: true });

/** Absolute local paths to image files mentioned in a message. */
export interface LocalImage {
	/** Original text that referenced the image (alt text or path). */
	label: string;
	path: string;
}

const EXT = String.raw`\.(?:png|jpe?g|gif|webp|bmp|svg)`;
const EXT_RE = new RegExp(EXT + '$', 'i');
/**
 * Markdown image `![alt](path)` OR a bare local path (POSIX absolute or
 * Windows drive letter). The bare alternative carries a negative lookbehind
 * so paths *inside* URLs (https://host/a/b.png) are not matched.
 */
const IMAGE_REF = new RegExp(
	String.raw`(?:!\[([^\]]*)\]\(([^)\s]+)\))` +
		'|' +
		String.raw`(?<![\w:/.\\~%-])(?:[A-Za-z]:[\\/]|/)(?:[\w.\-~]+[\\/])*[\w.\-~]+` +
		EXT,
	'gi'
);

/** True for paths the built-in viewer can open (local files only). */
function isLocalPath(candidate: string): boolean {
	return candidate.startsWith('/') || /^[A-Za-z]:[\\/]/.test(candidate);
}

/** Renders untrusted markdown to sanitized HTML (no remote resources). */
export function renderMarkdown(text: string): string {
	const raw = marked.parse(text, { async: false }) as string;
	return DOMPurify.sanitize(raw, {
		FORBID_TAGS: ['img', 'svg', 'video', 'audio', 'style', 'iframe', 'object', 'embed', 'form'],
		FORBID_ATTR: ['srcset']
	});
}

/** http(s) URLs in message text, deduped and capped — the citation chips.
 *  Deliberately text-only: it never parses the rendered HTML, so a URL the
 *  model wrote in prose or code is surfaced exactly once, in order. */
const URL_RE = /\bhttps?:\/\/[^\s<>)\]"']+/g;
const MAX_CITATIONS = 8;

/** Collects the http(s) URLs of a message for the source chips under it. */
export function extractCitations(text: string): string[] {
	const seen = new Set<string>();
	const out: string[] = [];
	for (const match of text.matchAll(URL_RE)) {
		// Strip trailing punctuation markdown prose tends to leave on URLs.
		const url = match[0].replace(/[.,;:!?]+$/, '');
		if (seen.has(url)) continue;
		seen.add(url);
		out.push(url);
		if (out.length >= MAX_CITATIONS) break;
	}
	return out;
}

/**
 * Collects local image references from raw message text. The text itself is
 * returned unchanged (markdown rendering drops `<img>` anyway); the view
 * renders the collected paths as thumbnail chips opened in the viewer.
 */
export function extractLocalImages(text: string): LocalImage[] {
	const images: LocalImage[] = [];
	const seen = new Set<string>();
	for (const match of text.matchAll(IMAGE_REF)) {
		const alt = match[1];
		const candidate = match[2] ?? match[3] ?? match[0];
		// Only local paths; http(s)/data candidates are remote content and
		// the viewer only reads local files.
		if (!isLocalPath(candidate) || !EXT_RE.test(candidate) || seen.has(candidate)) continue;
		seen.add(candidate);
		images.push({ label: alt || candidate.split(/[/\\]/).pop() || candidate, path: candidate });
	}
	return images;
}