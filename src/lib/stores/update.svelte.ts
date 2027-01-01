/** Whether a newer release exists: asked on a click in Settings → About, or
 *  once a day at start while the setting is on. Nothing installs itself —
 *  the answer is a version and the link to its release page.
 *
 *  The install side (issue #117) lives here too: on builds that can be
 *  updated in place, an "Install" button downloads the signed release,
 *  verifies it and restarts into it — but only after a confirm, and never
 *  while an answer runs or a tab holds unsaved edits. */
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import {
	updateCancel,
	updateCheck,
	updateInstall,
	updateMode,
	type UpdateInfo,
	type UpdateMode,
	type UpdateProgress,
} from '../ipc';
import { t } from '../i18n';
import { due } from '../update';
import { errorKey, installBlockedBy } from '../installRules';
import { settings } from './settings.svelte';
import { ui } from './ui.svelte';
import { chat } from './chat.svelte';

const LAST_KEY = 'norn.update.lastCheck';
/** The named event the download progress arrives on. */
const PROGRESS_EVENT = 'update://progress';

/** What the install side is doing: nothing, downloading, or restarting
 *  into the version that was just installed. */
export type UpdatePhase = 'idle' | 'downloading' | 'installing';

class UpdateStore {
	info = $state<UpdateInfo | null>(null);
	checking = $state(false);
	failed = $state(false);
	/** How this copy can be updated; null until asked once at start. */
	mode = $state<UpdateMode | null>(null);
	phase = $state<UpdatePhase>('idle');
	progress = $state<UpdateProgress | null>(null);
	/** The message key of a failed install, or null. */
	error = $state<string | null>(null);
	private unlisten: UnlistenFn | null = null;

	/** The message key of why the Install button is blocked, or null when
	 *  it may run. Busy work blocks; it never warns (the decision of D5). */
	get blockedBy(): string | null {
		return installBlockedBy({
			mode: this.mode,
			runningCount: chat.runningCount,
			dirtyTabs: ui.tabs.some((tab) => tab.dirty),
		});
	}

	/** Asks once how this copy can be updated. */
	async init(): Promise<void> {
		try {
			this.mode = await updateMode();
		} catch {
			// Without an answer the button stays hidden; the notice path
			// keeps working.
		}
	}

	/** The user's click: confirm, then download, verify and restart. */
	async install(): Promise<void> {
		if (this.phase !== 'idle') return;
		if (this.blockedBy !== null) return;
		if (!window.confirm(t('settings.updateInstallConfirm'))) return;
		this.error = null;
		this.phase = 'downloading';
		this.progress = null;
		try {
			this.unlisten = await listen<UpdateProgress>(PROGRESS_EVENT, (event) => {
				this.progress = event.payload;
			});
			await updateInstall();
			// The app only gets here when the install ended without taking
			// it down — nothing to show.
		} catch (err) {
			const code = String(err);
			// "restart" means the new version is coming up: the old window
			// closes on its own, no error line belongs to it.
			if (code === 'restart') {
				this.phase = 'installing';
				this.progress = null;
				return;
			}
			const key = errorKey(code);
			if (key !== null) this.error = key;
		} finally {
			this.unlisten?.();
			this.unlisten = null;
			if (this.phase === 'downloading') {
				this.phase = 'idle';
				this.progress = null;
			}
		}
	}

	/** Stops the running download; the button comes back. */
	cancel(): void {
		void updateCancel().catch(() => undefined);
	}

	/** The user's click: always asks. */
	async check(): Promise<void> {
		if (this.checking) return;
		this.checking = true;
		this.failed = false;
		try {
			this.info = await updateCheck();
			localStorage.setItem(LAST_KEY, String(Date.now()));
		} catch {
			this.failed = true;
		} finally {
			this.checking = false;
		}
	}

	/** At start: at most once a day, silent unless there is a newer one. */
	async checkAtStart(): Promise<void> {
		if (!settings.updateCheck) return;
		if (!due(Number(localStorage.getItem(LAST_KEY)), Date.now())) return;
		await this.check();
		this.failed = false;
		if (this.info?.newer) {
			ui.setStatus(t('settings.updateAvailable').replace('{v}', () => this.info?.latest ?? ''));
		}
	}
}

export const update = new UpdateStore();