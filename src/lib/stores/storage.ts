/** Writes to the webview's localStorage that must never throw: at a full
 *  quota `setItem` raises, and a remembered width or list is not worth
 *  breaking the action that wanted to remember it. False = not stored. */
export function saveLocal(key: string, value: string): boolean {
	try {
		localStorage.setItem(key, value);
		return true;
	} catch {
		return false;
	}
}
