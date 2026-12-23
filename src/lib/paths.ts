/** Absolute paths as the backend spells them: `/` on POSIX, `\` on Windows
 *  (where `/` works too). */

/** Last path segment. */
export function baseName(path: string): string {
	return path.slice(lastSeparator(path) + 1) || path;
}

/** The folder a path lies in. */
export function dirName(path: string): string {
	return path.slice(0, lastSeparator(path));
}

/** `name` inside the folder `dir`, spelled like `dir`. */
export function joinPath(dir: string, name: string): string {
	const sep = dir.includes('\\') && !dir.startsWith('/') ? '\\' : '/';
	return dir.endsWith(sep) ? dir + name : dir + sep + name;
}

/** Whether `path` starts at a root: `/…`, a drive (`C:\…`, `C:/…`) or a
 *  share (`\\host\…`). */
export function isAbsolutePath(path: string): boolean {
	return path.startsWith('/') || path.startsWith('\\\\') || /^[A-Za-z]:[\\/]/.test(path);
}

/** `path` relative to `dir` with `/` in between, '' for `dir` itself, null
 *  when it lies elsewhere. */
export function pathWithin(dir: string, path: string): string | null {
	const base = slashes(dir).replace(/\/+$/, '');
	const full = slashes(path);
	if (full === base) return '';
	return full.startsWith(`${base}/`) ? full.slice(base.length + 1) : null;
}

/** One spelling per file, for comparing only (never shown, never sent to the
 *  backend): `/` as separator, no `\\?\` prefix, and — where the path starts
 *  with a drive or share, which Windows reads case-insensitively — lower
 *  case. POSIX paths stay as they are. */
export function pathKey(path: string): string {
	if (path.startsWith('/')) return path;
	const plain = path.startsWith('\\\\?\\UNC\\')
		? `\\\\${path.slice(8)}`
		: path.startsWith('\\\\?\\')
			? path.slice(4)
			: path;
	const key = slashes(plain);
	return /^[a-z]:|^\/\//i.test(key) ? key.toLowerCase() : key;
}

/** A backslash is a separator only where paths start with a drive or share. */
function slashes(path: string): string {
	return path.startsWith('/') ? path : path.replaceAll('\\', '/');
}

function lastSeparator(path: string): number {
	return path.startsWith('/')
		? path.lastIndexOf('/')
		: Math.max(path.lastIndexOf('/'), path.lastIndexOf('\\'));
}
