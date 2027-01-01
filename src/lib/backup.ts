/** Backup helpers: which settings go into a backup and what of a backup is
 *  taken over. Pure functions, apart from the stores so node:test covers
 *  them. Reading a backup only ever adds — nothing here replaces a value. */

/** The settings a backup holds. Left out on purpose: the per-chat modes for
 *  new chats (how much runs without asking is decided on each computer) and
 *  everything that only describes this window. */
export const BACKUP_KEYS = [
	'ai-studio.providers',
	'ai-studio.chat.defaultProvider',
	'ai-studio.rules',
	'ai-studio.settings',
	'ai-studio.tools.registered'
] as const;

/** The settings document of a backup, from what `get` holds. */
export function settingsForBackup(get: (key: string) => string | null): string {
	const out: Record<string, string> = {};
	for (const key of BACKUP_KEYS) {
		const value = get(key);
		if (value !== null) out[key] = value;
	}
	return JSON.stringify(out);
}

/** The settings of a backup this computer does not have yet. Anything that
 *  is no known key with a string value is ignored. */
export function missingSettings(
	raw: string | null,
	has: (key: string) => boolean
): [string, string][] {
	let parsed: unknown;
	try {
		parsed = JSON.parse(raw ?? 'null');
	} catch {
		return [];
	}
	if (parsed === null || typeof parsed !== 'object') return [];
	const doc = parsed as Record<string, unknown>;
	const out: [string, string][] = [];
	for (const key of BACKUP_KEYS) {
		const value = doc[key];
		if (typeof value === 'string' && !has(key)) out.push([key, value]);
	}
	return out;
}

/** The chats of a backup the history does not hold yet, each once. They come
 *  back asking before every write and command, whatever they were set to. */
export function freshChats<T extends { id: string }>(known: Iterable<string>, entries: T[]): T[] {
	const seen = new Set(known);
	const out: T[] = [];
	for (const entry of entries) {
		if (seen.has(entry.id)) continue;
		seen.add(entry.id);
		const { autoApprove: _a, commandAuto: _c, ...rest } = entry as T & {
			autoApprove?: unknown;
			commandAuto?: unknown;
		};
		out.push(rest as unknown as T);
	}
	return out;
}
