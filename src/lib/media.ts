/**
 * Media helpers shared by the explorer, editor router and image viewer.
 * Kept dependency-free so any module can classify files without cycles.
 */

/** Extensions the built-in viewer can render. */
const IMAGE_EXTS = new Set(['png', 'jpg', 'jpeg', 'webp', 'gif', 'bmp', 'svg', 'avif']);

/** Known extension-less build/config files, mapped to a pseudo-extension so
 *  classifiers can treat them like one (C13). */
const SPECIAL_NAMES = new Set([
	'makefile',
	'dockerfile',
	'.gitignore',
	'.gitattributes',
	'.env',
	'.bashrc',
	'.zshrc',
	'.editorconfig'
]);

/**
 * The extension used for content classification (C13).
 *
 * `name.split('.').pop()` is wrong twice: a dotfile (".gitignore") reports
 * its stem as an extension, and a bare "Makefile" reports its whole name.
 * This returns the real suffix for multi-suffix names ("app.test.ts" ->
 * "ts"), the lowercased name for known special files, and "" when there is
 * genuinely no extension (including dotfiles not in the special list).
 */
export function classExt(name: string): string {
	const base = (name.split(/[/\\]/).pop() ?? name).toLowerCase();
	if (SPECIAL_NAMES.has(base)) return base;
	const idx = base.lastIndexOf('.');
	// idx <= 0: no dot, or a leading dot with nothing after a second dot.
	return idx > 0 ? base.slice(idx + 1) : '';
}

const MIME_BY_EXT: Record<string, string> = {
	png: 'image/png',
	jpg: 'image/jpeg',
	jpeg: 'image/jpeg',
	webp: 'image/webp',
	gif: 'image/gif',
	bmp: 'image/bmp',
	svg: 'image/svg+xml',
	avif: 'image/avif'
};

/** True when a file name has an extension the viewer can render. */
export function isImageName(name: string): boolean {
	return IMAGE_EXTS.has(classExt(name));
}

/** MIME type for an image file name; empty string when unknown. */
export function mimeForName(name: string): string {
	return MIME_BY_EXT[classExt(name)] ?? '';
}

/** Human-readable byte size for the viewer header. */
export function formatBytes(bytes: number): string {
	if (bytes < 1024) return `${bytes} B`;
	if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
	return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
}