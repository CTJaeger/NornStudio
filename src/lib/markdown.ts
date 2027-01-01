/**
 * Markdown rendering for chat messages: marked → sanitized HTML.
 *
 * Security: model output is untrusted. Everything is run through DOMPurify
 * before it reaches the DOM, with an explicit forbid list covering every
 * element that can reference an external resource (img, svg/image, video,
 * audio, style with url(), iframe, object, embed, form) — the CSP in
 * tauri.conf.json is the second line of defense, not the first. Local
 * images are surfaced as explicit thumbnail chips opened via the built-in
 * viewer instead, so no message can trigger an outbound fetch or script
 * execution. Links stay in the output as plain anchors: the view that shows
 * the HTML takes over every click on one (see links.ts), so none navigates
 * the window.
 */
import { marked } from 'marked';
import DOMPurify from 'dompurify';
import { classHighlighter, highlightCode } from '@lezer/highlight';
import { languageFor } from './languages';
import { t } from './i18n';
import { LruCache } from './lru';
import { fileRef } from './fileRefs';

/** Longer blocks stay plain: they render again with every streamed token. */
const MAX_COLORED = 20_000;

function escapeHtml(text: string): string {
	return text.replace(
		/[&<>"]/g,
		(c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c] ?? c
	);
}

function colored(code: string, name: string): string {
	const lang = code.length <= MAX_COLORED ? languageFor(name) : null;
	if (!lang) return escapeHtml(code);
	const parser = 'language' in lang ? lang.language.parser : lang.parser;
	let out = '';
	highlightCode(
		code,
		parser.parse(code),
		classHighlighter,
		(text, classes) => {
			const safe = escapeHtml(text);
			out += classes ? `<span class="${classes}">${safe}</span>` : safe;
		},
		() => (out += '\n')
	);
	return out;
}

/** The last rendered blocks: a streaming answer asks for the same ones over
 *  and over. */
const blocks = new Map<string, string>();

/** The languages of a block that holds commands to run. */
const SHELLS = new Set([
	'bash', 'sh', 'shell', 'zsh', 'console', 'cmd', 'bat', 'batch', 'powershell', 'pwsh', 'ps1', 'ps'
]);

/** Marks the run buttons this renderer made. A message is untrusted HTML and
 *  could carry a button of its own that looks like any other; without this
 *  mark, which no message can know, a click on it runs nothing. */
export const RUN_MARK = crypto.randomUUID();

function codeBlock(code: string, lang: string): string {
	const label = escapeHtml(t('chat.copyCode'));
	const shell = SHELLS.has(lang.toLowerCase()) ? lang.toLowerCase() : null;
	const run = shell
		? `<button type="button" class="code-run" data-run="${RUN_MARK}" data-shell="${shell}">` +
			`${escapeHtml(t('chat.runCode'))}</button>`
		: '';
	const key = `${label}\n${run}\n${lang}\n${code}`;
	let html = blocks.get(key);
	if (html === undefined) {
		html =
			`<div class="code-block">${run}<button type="button" class="code-copy">${label}</button>` +
			`<pre><code>${colored(code, lang)}</code></pre></div>`;
		if (blocks.size > 200) blocks.clear();
		blocks.set(key, html);
	}
	return html;
}

marked.setOptions({ gfm: true, breaks: true });
/** Headings whose text starts with a symbol/emoji (the model's own icon)
 *  keep it; plain headings get the Strato pilcrow mark in front, so sections
 *  scan at a glance in a long answer (user ask 2026-12-13). */
const HEADING_OWN_ICON = /^[\p{Extended_Pictographic}\p{So}]/u;
marked.use({
	renderer: {
		code({ text, lang }) {
			return codeBlock(text, (lang ?? '').trim().split(/\s/)[0]);
		},
		// A file name opens on a click (ChatView takes the click over).
		codespan({ text }) {
			// marked hands the text over escaped already.
			const plain = text.replace(/&amp;/g, '&');
			return fileRef(plain) === null
				? `<code>${text}</code>`
				: `<code class="file-ref" data-file="${text}">${text}</code>`;
		},
		heading({ tokens, depth }) {
			const inline = this.parser.parseInline(tokens);
			const mark = HEADING_OWN_ICON.test(inline.replace(/<[^>]*>/g, ''))
				? ''
				: '<span class="hd-mark" aria-hidden="true"></span>';
			return `<h${depth}>${mark}${inline}</h${depth}>`;
		}
	}
});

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

/** The last rendered texts. A streaming answer re-renders every prose block
 *  of its turn on each tick, though only the last one grows, and opening a
 *  long chat renders every message again; the sanitized result of a text
 *  never changes, so it is kept. */
const rendered = new LruCache(400, 4_000_000);

/** Renders untrusted markdown to sanitized HTML (no remote resources). */
export function renderMarkdown(text: string): string {
	// The button labels inside code blocks follow the interface language.
	const key = `${t('chat.copyCode')}\n${t('chat.runCode')}\n${text}`;
	const hit = rendered.get(key);
	if (hit !== undefined) return hit;
	const raw = marked.parse(text, { async: false }) as string;
	const html = DOMPurify.sanitize(raw, {
		FORBID_TAGS: ['img', 'svg', 'video', 'audio', 'style', 'iframe', 'object', 'embed', 'form'],
		FORBID_ATTR: ['srcset']
	});
	rendered.set(key, html);
	return html;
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