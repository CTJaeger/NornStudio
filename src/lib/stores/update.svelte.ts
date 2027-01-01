/** Whether a newer release exists: asked on a click in Settings → About, or
 *  once a day at start while the setting is on. Nothing installs itself —
 *  the answer is a version and the link to its release page. */
import { updateCheck, type UpdateInfo } from '../ipc';
import { t } from '../i18n';
import { due } from '../update';
import { settings } from './settings.svelte';
import { ui } from './ui.svelte';

const LAST_KEY = 'norn.update.lastCheck';

class UpdateStore {
	info = $state<UpdateInfo | null>(null);
	checking = $state(false);
	failed = $state(false);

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
