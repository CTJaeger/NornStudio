/**
 * File names an answer mentions as inline code: `site/index.html`. Shown
 * as a link, a click opens the file — in the preview (a page), the image
 * viewer or the editor. Only files inside the open project open: the text
 * is the model's, and a click must not read a file from anywhere else.
 */
import { isAbsolutePath, joinPath, pathWithin } from './paths.ts';

/** Endings a bare name needs to count as a file: `chat.send` is code. */
const KNOWN =
	/\.(?:html?|css|s[ac]ss|less|[cm]?[jt]sx?|json[c5]?|svelte|vue|md|txt|csv|tsv|xml|ya?ml|toml|ini|env|rs|py|go|java|kt|cs|vb|c|h|cpp|hpp|php|rb|sh|ps1|bat|sql|log|pdf|png|jpe?g|gif|webp|bmp|svg)$/i;
const SHAPE = /^(?:[A-Za-z]:[\\/]|\.{1,2}[\\/]|[\\/])?(?:[\w.\-~@+ ]+[\\/])*[\w.\-~@+]+\.[A-Za-z0-9]{1,8}$/;

/** The text as a file name, or null when it is something else: a call, a
 *  pattern, an address, a word with a dot. */
export function fileRef(code: string): string | null {
	const text = code.trim();
	if (text.length > 260 || !SHAPE.test(text)) return null;
	if (!/[\\/]/.test(text) && !KNOWN.test(text)) return null;
	return text;
}

/** The full path of a mentioned file inside the project, or null when it
 *  lies outside or no project is open. */
export function resolveFileRef(ref: string, root: string | null): string | null {
	if (!root) return null;
	const parts = ref.split(/[\\/]/);
	if (parts.includes('..')) return null;
	if (isAbsolutePath(ref)) return pathWithin(root, ref) === null ? null : ref;
	return joinPath(root, ref.replace(/^\.[\\/]/, ''));
}

/** The pictures of the project an answer names by a path inside it — as
 *  inline code or as a Markdown image — with their full paths. An answer
 *  that says "saved as `castle.png`" shows the picture, as one that names
 *  the whole path does. */
export function projectImages(text: string, root: string | null): string[] {
	return projectFiles(text, root, 'image');
}

/** The same for pages: `mockup-a.html`. */
export function projectPages(text: string, root: string | null): string[] {
	return projectFiles(text, root, 'page');
}

function projectFiles(text: string, root: string | null, kind: 'image' | 'page'): string[] {
	const found: string[] = [];
	for (const match of text.matchAll(/`([^`\n]+)`|!\[[^\]]*\]\(([^)\s]+)\)/g)) {
		const ref = fileRef(match[1] ?? match[2]);
		if (ref === null || isAbsolutePath(ref) || fileRefKind(ref) !== kind) continue;
		const path = resolveFileRef(ref, root);
		if (path !== null && !found.includes(path)) found.push(path);
	}
	return found;
}

/** How a mentioned file opens. */
export function fileRefKind(path: string): 'page' | 'image' | 'text' {
	if (/\.html?$/i.test(path)) return 'page';
	if (/\.(?:png|jpe?g|gif|webp|bmp|svg)$/i.test(path)) return 'image';
	return 'text';
}
