/**
 * Media helpers shared by the explorer, editor router and image viewer.
 * Kept dependency-free so any module can classify files without cycles.
 */

/** Extensions the built-in viewer can render. */
const IMAGE_EXTS = new Set(['png', 'jpg', 'jpeg', 'webp', 'gif', 'bmp', 'svg', 'avif']);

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
	const ext = name.split('.').pop()?.toLowerCase() ?? '';
	return IMAGE_EXTS.has(ext);
}

/** MIME type for an image file name; empty string when unknown. */
export function mimeForName(name: string): string {
	const ext = name.split('.').pop()?.toLowerCase() ?? '';
	return MIME_BY_EXT[ext] ?? '';
}

/** Human-readable byte size for the viewer header. */
export function formatBytes(bytes: number): string {
	if (bytes < 1024) return `${bytes} B`;
	if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
	return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
}