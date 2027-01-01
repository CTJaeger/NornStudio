/**
 * What the status bar says for a failure. The backend's messages are made
 * for a log: `not a file: \\?\D:\x\site`. The bar names what happened in
 * the user's words; the message itself stays one hover away.
 */
export interface StatusText {
	/** The sentence to show, as an i18n key with `{name}`; null when the
	 *  message is shown as it is. */
	key: 'status.notAFile' | 'status.notFound' | null;
	name: string;
	/** The message without what only a log needs. */
	text: string;
}

/** `\\?\D:\x\site` as `site`. */
function lastPart(path: string): string {
	const plain = path.trim().replace(/^\\\\\?\\/, '').replace(/[\\/]+$/, '');
	return plain.slice(Math.max(plain.lastIndexOf('\\'), plain.lastIndexOf('/')) + 1) || plain;
}

export function statusText(message: string): StatusText {
	const text = message.replace(/\\\\\?\\/g, '').replace(/^Error:\s*/i, '').trim();
	const folder = /^not a file: (.+)$/i.exec(message);
	if (folder) return { key: 'status.notAFile', name: lastPart(folder[1]), text };
	const missing =
		/^cannot stat (.+?): .*(?:os error [23]\b|not found|cannot find)/i.exec(message) ??
		/^(.+?) was not found\b/i.exec(message);
	if (missing) return { key: 'status.notFound', name: lastPart(missing[1]), text };
	return { key: null, name: '', text };
}
