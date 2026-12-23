/**
 * Chat attachment helpers (Phase 1g): mime sniffing, the vision-capability
 * mirror, base64 plumbing, and the canvas downscale that keeps persisted
 * images quota-safe.
 *
 * The wire contract: an attachment's `data` is RAW base64 (no `data:` prefix)
 * — every provider shape accepts base64 directly, and the Rust openai_compat
 * mapper builds the `data:<mime>;base64,…` URL itself. Text files and PDFs are
 * base64 too; Rust decodes the text ones into fenced blocks.
 */
import type { Attachment, ProviderKind } from './ipc';

/** Source-size caps, in bytes, enforced BEFORE a payload is base64'd and put
 *  on the wire. These mirror the Rust boundary caps in commands/chat.rs
 *  (MAX_ATTACHMENT_BYTES); the composer refuses earlier so the user sees why
 *  before a turn is even composed. Bound changes go in both. */
export const MAX_IMAGE_BYTES = 8 * 1024 * 1024;
export const MAX_FILE_BYTES = 8 * 1024 * 1024;
export const MAX_TEXT_BYTES = 256 * 1024;

/** The image mimes every supported wire shape accepts. SVG is deliberately
 *  absent: it is scriptable and no provider image block takes it. */
const IMAGE_MIMES = new Set(['image/png', 'image/jpeg', 'image/webp', 'image/gif']);

/** Extension → mime for the types the composer knows by name. Every other
 *  file is accepted too: `sniffMime` reads its first bytes. Code/text files
 *  all collapse to `text/plain`: the wire fences them as text regardless of
 *  language. */
const EXT_MIMES: Record<string, string> = {
	png: 'image/png',
	jpg: 'image/jpeg',
	jpeg: 'image/jpeg',
	webp: 'image/webp',
	gif: 'image/gif',
	pdf: 'application/pdf',
	txt: 'text/plain',
	md: 'text/plain',
	markdown: 'text/plain',
	csv: 'text/plain',
	log: 'text/plain',
	json: 'application/json',
	yaml: 'text/plain',
	yml: 'text/plain',
	toml: 'text/plain',
	xml: 'text/plain',
	html: 'text/plain',
	css: 'text/plain',
	js: 'text/plain',
	mjs: 'text/plain',
	cjs: 'text/plain',
	ts: 'text/plain',
	jsx: 'text/plain',
	tsx: 'text/plain',
	rs: 'text/plain',
	py: 'text/plain',
	go: 'text/plain',
	java: 'text/plain',
	c: 'text/plain',
	h: 'text/plain',
	cpp: 'text/plain',
	hpp: 'text/plain',
	sh: 'text/plain',
	sql: 'text/plain'
};

/** The mime of a file the extension does not name: text when its first
 *  bytes are UTF-8 without NUL, else a plain binary file (Rust renders
 *  spreadsheets and Office files by their extension). */
export function sniffMime(bytes: Uint8Array): string {
	const head = bytes.subarray(0, 8192);
	if (head.includes(0)) return 'application/octet-stream';
	try {
		new TextDecoder('utf-8', { fatal: true }).decode(head, { stream: bytes.length > 8192 });
		return 'text/plain';
	} catch {
		return 'application/octet-stream';
	}
}

/** Sniffs a mime from a file name's extension. Null when unknown. */
export function mimeFromName(name: string): string | null {
	const dot = name.lastIndexOf('.');
	if (dot === -1 || dot === name.length - 1) return null;
	return EXT_MIMES[name.slice(dot + 1).toLowerCase()] ?? null;
}

export function isImageMime(mime: string): boolean {
	return IMAGE_MIMES.has(mime);
}

/** The vision table, MIRRORED from Rust's `model_supports_vision_id`
 *  (providers/mod.rs). Two copies can drift — bound changes go in both, like
 *  MIN/MAX_CONTEXT_WINDOW. Unknown ids read as "no vision" (the composer then
 *  disables the image attach instead of promising a 400). */
export function modelSupportsVision(kind: ProviderKind, model: string): boolean {
	if (kind === 'anthropic' || kind === 'gemini') return true;
	const id = model.trim().toLowerCase();
	const PREFIXES = [
		'gpt-4o',
		'gpt-4.1',
		'gpt-4-vision',
		'gpt-4-turbo',
		'chatgpt-4o',
		'o3',
		'o4-mini',
		'llava',
		'gemma3',
		'moondream',
		'pixtral'
	];
	if (PREFIXES.some((p) => id.startsWith(p))) return true;
	const MARKERS = ['-vl', 'vl-', 'omni', 'vision'];
	if (MARKERS.some((m) => id.includes(m))) return true;
	return id.startsWith('qwen4') || id.startsWith('qwen3-vl') || id.startsWith('qwen2.5-vl');
}

/** Effective image support for one provider+model: the record's override when
 *  set, the mirrored table otherwise. Mirrors Rust's `config_supports_vision`. */
export function visionSupported(
	kind: ProviderKind,
	model: string,
	override?: boolean | null
): boolean {
	return override ?? modelSupportsVision(kind, model);
}

/** Encodes bytes as raw base64 (no `data:` prefix), the wire's payload form.
 *  Chunked to keep the argument count inside the engine's stack limit for
 *  large images. */
export function bytesToBase64(bytes: Uint8Array): string {
	let binary = '';
	const CHUNK = 0x8000;
	for (let i = 0; i < bytes.length; i += CHUNK) {
		binary += String.fromCharCode(...bytes.subarray(i, i + CHUNK));
	}
	return btoa(binary);
}

/** Decodes raw base64 back to bytes (round-trip helper for tests / reuse). */
export function base64ToBytes(b64: string): Uint8Array {
	const binary = atob(b64);
	const bytes = new Uint8Array(binary.length);
	for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
	return bytes;
}

/** Encodes a UTF-8 string as raw base64 (text attachments). */
export function textToBase64(text: string): string {
	return bytesToBase64(new TextEncoder().encode(text));
}

/** The display-thumbnail edge (px) generated alongside the wire payload, so a
 *  chip never carries the full-resolution `data` in the DOM (Phase 1g N1). */
const THUMB_EDGE = 96;

/**
 * Downscales an image to at most `maxEdge` on its longest side and re-encodes
 * it as JPEG, returning RAW base64 (`data`), plus a small `thumb` (<= `THUMB_EDGE`)
 * for chip display. The source is decoded ONCE and drawn to two canvases, so a
 * 4K capture pays one decode, not two.
 *
 * `data` is the single payload used for both sending and persistence: one
 * downscaled image keeps localStorage quota safe (a full-res 8 MiB paste would
 * blow it in a few turns) while staying well within every vision model's useful
 * resolution. `thumb` is frontend-only (the Rust boundary ignores it).
 *
 * Returns null when the browser cannot decode/encode the image (unsupported
 * format, canvas failure) — the caller then refuses the attachment rather
 * than sending an unreadable payload.
 */
export async function downscaleImageWithThumb(
	source: Blob,
	maxEdge = 1024,
	quality = 0.82
): Promise<{ data: string; thumb: string | null } | null> {
	let url: string | null = null;
	try {
		url = URL.createObjectURL(source);
		const img = await loadImage(url);
		const scale = Math.min(1, maxEdge / Math.max(img.width, img.height));
		const w = Math.max(1, Math.round(img.width * scale));
		const h = Math.max(1, Math.round(img.height * scale));
		const canvas = document.createElement('canvas');
		canvas.width = w;
		canvas.height = h;
		const ctx = canvas.getContext('2d');
		if (!ctx) return null;
		// JPEG has no alpha: composite onto white so a transparent PNG (logo,
		// window capture) does not render its transparent pixels as black —
		// both in the chip thumbnail and in what the model sees.
		ctx.fillStyle = '#fff';
		ctx.fillRect(0, 0, w, h);
		ctx.drawImage(img, 0, 0, w, h);
		const dataUrl = canvas.toDataURL('image/jpeg', quality);
		const comma = dataUrl.indexOf(',');
		if (comma === -1) return null;
		return { data: dataUrl.slice(comma + 1), thumb: makeThumb(canvas, quality) };
	} catch {
		return null;
	} finally {
		if (url) URL.revokeObjectURL(url);
	}
}

/** Draws an already-downscaled canvas into a <= THUMB_EDGE canvas and returns
 *  its RAW base64 JPEG, or null on failure. Drawn from the (already small)
 *  canvas, so this never re-decodes the original source. */
function makeThumb(source: HTMLCanvasElement, quality: number): string | null {
	const scale = Math.min(1, THUMB_EDGE / Math.max(source.width, source.height));
	const tw = Math.max(1, Math.round(source.width * scale));
	const th = Math.max(1, Math.round(source.height * scale));
	const canvas = document.createElement('canvas');
	canvas.width = tw;
	canvas.height = th;
	const ctx = canvas.getContext('2d');
	if (!ctx) return null;
	ctx.fillStyle = '#fff';
	ctx.fillRect(0, 0, tw, th);
	ctx.drawImage(source, 0, 0, tw, th);
	const url = canvas.toDataURL('image/jpeg', quality);
	const comma = url.indexOf(',');
	return comma === -1 ? null : url.slice(comma + 1);
}

function loadImage(url: string): Promise<HTMLImageElement> {
	return new Promise((resolve, reject) => {
		const img = new Image();
		img.onload = () => resolve(img);
		img.onerror = () => reject(new Error('image decode failed'));
		img.src = url;
	});
}

/** Builds an image attachment from already-downscaled raw base64, with an
 *  optional small display thumbnail (frontend-only). */
export function imageAttachment(
	name: string,
	b64: string,
	size: number,
	thumb?: string
): Attachment {
	return {
		kind: 'image',
		name,
		mime: 'image/jpeg',
		size,
		data: b64,
		...(thumb ? { thumb } : {})
	};
}

/** A refused file; the view words the reason in the user's language. */
export class AttachmentError extends Error {
	reason: 'tooLarge' | 'unreadable';
	file: string;
	limit: string;
	constructor(reason: 'tooLarge' | 'unreadable', file: string, limit = '') {
		super(`${reason}: ${file}`);
		this.reason = reason;
		this.file = file;
		this.limit = limit;
	}
}

/**
 * Builds an attachment from raw bytes, enforcing the composer's caps and
 * branching on mime: images are downscaled to a quota-safe JPEG, small
 * text/json decode to UTF-8 and ride as base64, and every other file rides
 * as its bytes in base64 (Rust turns it into what the model can read).
 * Throws an AttachmentError on an oversized file, so the caller can surface
 * WHY a file was refused.
 *
 * The image branch needs the DOM (canvas); the rest is pure.
 */
export async function attachmentFromBytes(
	bytes: Uint8Array,
	name: string,
	mime: string
): Promise<Attachment> {
	if (isImageMime(mime)) {
		if (bytes.length > MAX_IMAGE_BYTES) {
			throw new AttachmentError('tooLarge', name, `${MAX_IMAGE_BYTES >> 20} MiB`);
		}
		const result = await downscaleImageWithThumb(new Blob([bytes as BlobPart], { type: mime }));
		if (!result) throw new AttachmentError('unreadable', name);
		// The decoded JPEG size, for the chip label.
		return imageAttachment(
			name,
			result.data,
			Math.floor((result.data.length * 3) / 4),
			result.thumb ?? undefined
		);
	}
	if ((mime.startsWith('text/') || mime === 'application/json') && bytes.length <= MAX_TEXT_BYTES) {
		const text = new TextDecoder().decode(bytes);
		return { kind: 'file', name, mime, size: bytes.length, data: textToBase64(text) };
	}
	if (bytes.length > MAX_FILE_BYTES) {
		throw new AttachmentError('tooLarge', name, `${MAX_FILE_BYTES >> 20} MiB`);
	}
	// A picture of a type the providers do not take rides as a plain file.
	const fileMime = mime.startsWith('image/') ? 'application/octet-stream' : mime;
	return { kind: 'file', name, mime: fileMime, size: bytes.length, data: bytesToBase64(bytes) };
}