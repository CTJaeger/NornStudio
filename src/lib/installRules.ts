/**
 * The install side of the version check (issue #117): what the Install
 * button may do, how far a download has come, and what a failure says.
 * Pure functions, so the tables are tested without a running app.
 */
import type { UpdateMode, UpdateProgress } from './ipc';

/** Why the Install button is blocked, as an i18n key — or null when it
 *  may run. A restart that eats a running answer or unsaved edits is the
 *  surprise the gate prevents, so busy work blocks, never warns. */
export function installBlockedBy(opts: {
	mode: UpdateMode | null;
	runningCount: number;
	dirtyTabs: boolean;
}): string | null {
	if (opts.mode !== 'installable') return 'settings.updateNoticeOnly';
	if (opts.runningCount > 0) return 'settings.updateWaitAnswer';
	if (opts.dirtyTabs) return 'settings.updateWaitTabs';
	return null;
}

/** Whether the Install button may run right now. */
export function canInstall(opts: {
	mode: UpdateMode | null;
	runningCount: number;
	dirtyTabs: boolean;
}): boolean {
	return installBlockedBy(opts) === null;
}

/** How far the download is, in one line: "42.1 / 96.4 MB", or just what
 *  came in when the total is unknown. */
export function progressLabel(p: UpdateProgress): string {
	const mb = (n: number) => (n / (1024 * 1024)).toFixed(1);
	return p.total > 0 ? `${mb(p.received)} / ${mb(p.total)} MB` : `${mb(p.received)} MB`;
}

/** The backend's failure arrives as one short code. Every code the Rust
 *  side can emit has a message key; anything unknown falls back to the
 *  generic one, so a new code never shows as a blank line. */
const ERROR_KEYS: Record<string, string> = {
	network: 'settings.updateErrorNetwork',
	signature: 'settings.updateErrorSignature',
	no_info: 'settings.updateErrorNoInfo',
	disk_full: 'settings.updateErrorDiskFull',
	not_installable: 'settings.updateErrorNotInstallable',
	busy: 'settings.updateErrorBusy',
	current: 'settings.updateErrorCurrent',
	write: 'settings.updateErrorWrite',
	restart: 'settings.updateErrorRestart',
	failed: 'settings.updateErrorFailed',
};

/** The message key for a failure code; `cancelled` is no failure — the
 *  user stopped it — and gets no error line. */
export function errorKey(code: string): string | null {
	if (code === 'cancelled') return null;
	return ERROR_KEYS[code] ?? 'settings.updateErrorFailed';
}