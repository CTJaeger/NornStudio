/** Where a click on a link inside a rendered message may lead. A message is
 *  untrusted text (a model answer can carry content fetched from the web),
 *  and a plain `<a href>` would load its target in the application window
 *  itself: the interface is gone and a foreign page sits in the app's frame.
 *  Every such click is taken over; only an absolute http(s) address is handed
 *  on — to the system browser, through the backend's own guard. */

/** The address to open outside the app, or null when the link leads nowhere
 *  (relative, fragment, `javascript:`, `file:`, `data:`, custom schemes). */
export function externalHref(href: string | null | undefined): string | null {
	if (!href) return null;
	const raw = href.trim();
	if (!/^https?:\/\//i.test(raw)) return null;
	let url: URL;
	try {
		url = new URL(raw);
	} catch {
		return null;
	}
	if (url.protocol !== 'http:' && url.protocol !== 'https:') return null;
	if (!url.hostname) return null;
	return url.href;
}
