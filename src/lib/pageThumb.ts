/**
 * A small picture of a page of the project, for the chat: the page's own
 * HTML, shown scaled down in a frame that runs nothing.
 *
 * The frame gets the text, not the address: nothing is loaded from
 * anywhere. Scripts are taken out, and the frame's sandbox would not run
 * them either. What the page needs from beside it — its style sheets and
 * pictures — is read from the project and put in; anything else (another
 * site, a font from the web) stays out, the page shows without it.
 */
import { dirName, isAbsolutePath, joinPath, pathWithin } from './paths.ts';

/** More than this and the page shows without the rest. */
export const MAX_PAGE_FILES = 24;

const SHEET = /<link\b[^>]*\brel\s*=\s*["']?stylesheet["']?[^>]*>/gi;
const HREF = /\bhref\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/i;
const IMG_SRC = /(<img\b[^>]*?\bsrc\s*=\s*)(?:"([^"]*)"|'([^']*)')/gi;

/** A reference as the page wrote it, when it names a file beside the page:
 *  no address, no data, no place in the page. */
function localRef(ref: string | undefined): string | null {
	const plain = (ref ?? '').trim().split(/[?#]/)[0];
	if (plain === '' || /^[a-z][a-z0-9+.-]*:/i.test(plain) || plain.startsWith('//')) return null;
	try {
		return decodeURIComponent(plain);
	} catch {
		return plain;
	}
}

/** The full path of a file a page names, or null when it lies outside the
 *  project. `..` steps are worked out first. */
export function besidePage(page: string, ref: string, root: string): string | null {
	if (isAbsolutePath(ref) && !ref.startsWith('/')) return null;
	const base = ref.startsWith('/') ? root : dirName(page);
	const sep = base.includes('\\') && !base.startsWith('/') ? '\\' : '/';
	const parts = base.split(/[\\/]/);
	for (const step of ref.split(/[\\/]/)) {
		if (step === '' || step === '.') continue;
		if (step === '..') parts.pop();
		else parts.push(step);
	}
	const full = parts.join(sep);
	return pathWithin(root, full) === null || full === joinPath(root, '') ? null : full;
}

/** The style sheets and pictures a page names beside it, as written. */
export function pageFiles(html: string): { sheets: string[]; images: string[] } {
	const sheets: string[] = [];
	const images: string[] = [];
	for (const link of html.match(SHEET) ?? []) {
		const found = HREF.exec(link);
		const ref = localRef(found?.[1] ?? found?.[2] ?? found?.[3]);
		if (ref !== null && !sheets.includes(ref)) sheets.push(ref);
	}
	for (const img of html.matchAll(IMG_SRC)) {
		const ref = localRef(img[2] ?? img[3]);
		if (ref !== null && !images.includes(ref)) images.push(ref);
	}
	return { sheets, images };
}

/** The page as the frame shows it: no scripts, its style sheets written
 *  in, its pictures from the addresses given for them. */
export function framedPage(
	html: string,
	sheets: Record<string, string>,
	images: Record<string, string>
): string {
	return html
		.replace(/<script\b[\s\S]*?<\/script\s*>/gi, '')
		.replace(/<script\b[^>]*>/gi, '')
		.replace(/<base\b[^>]*>/gi, '')
		.replace(/<meta\b[^>]*http-equiv\s*=\s*["']?refresh[^>]*>/gi, '')
		.replace(SHEET, (link) => {
			const found = HREF.exec(link);
			const ref = localRef(found?.[1] ?? found?.[2] ?? found?.[3]);
			const css = ref === null ? undefined : sheets[ref];
			// A closing tag inside the sheet would end the element early.
			return css === undefined ? '' : `<style>${css.replace(/<\/style/gi, '<\\/style')}</style>`;
		})
		.replace(IMG_SRC, (whole, head: string, a?: string, b?: string) => {
			// A picture the page carries in itself stays.
			if (/^data:image\//i.test((a ?? b ?? '').trim())) return whole;
			const ref = localRef(a ?? b);
			const url = ref === null ? undefined : images[ref];
			return url === undefined ? `${head}""` : `${head}"${url}"`;
		});
}
