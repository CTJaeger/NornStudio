/** Faults of the previewed page go straight to the model: a console error
 *  or a failed request the user runs into starts a turn that carries them as
 *  a file, so the chat shows a short note and not the fault text. One try
 *  per fault; the setting (also behind the preview's `!`) turns it off. */
import { attachmentFromBytes } from '../attachments';
import { t } from '../i18n';
import { chat } from './chat.svelte';
import { preview } from './preview.svelte';
import { settings } from './settings.svelte';
import { ui } from './ui.svelte';

/** Faults come in bursts while a page loads: this long after the last one. */
const SETTLE_MS = 1500;
/** A page that keeps failing (a request retried every second) never goes
 *  quiet: this long after the first new fault the hand-over runs anyway. */
const MAX_WAIT_MS = 5000;
/** A page whose faults read differently every time must not keep the model
 *  turning: this many hand-overs per opened preview, then the user decides. */
const MAX_TURNS = 3;

class FaultStore {
	get auto(): boolean {
		return settings.faultsToModel;
	}
	/** The faults the model has had, or met itself; until the preview ends. */
	private had = new Set<string>();
	private turns = 0;
	private started = false;
	/** When the pending hand-over was first scheduled (the max-wait anchor);
	 *  null while none is pending. */
	private waitingSince: number | null = null;

	setAuto(on: boolean): void {
		settings.setFaultsToModel(on);
		this.turns = 0;
	}

	init(): void {
		if (this.started) return;
		this.started = true;
		$effect.root(() => {
			$effect(() => {
				if (preview.state.open) return;
				this.had.clear();
				this.turns = 0;
				this.waitingSince = null;
			});
			$effect(() => {
				const lines = preview.problems;
				const busy = chat.busy;
				const loading = preview.state.loading;
				if (lines.length === 0) return;
				// The model is at work: it reads the page's messages with its
				// own steps, these faults are part of its turn.
				if (busy) {
					for (const line of lines) this.had.add(line);
					this.waitingSince = null;
					return;
				}
				if (!this.auto || loading) {
					this.waitingSince = null;
					return;
				}
				// Nothing new: no hand-over to wait for, and no anchor to age.
				if (lines.every((line) => this.had.has(line))) return;
				const now = Date.now();
				this.waitingSince ??= now;
				const wait = Math.max(0, Math.min(SETTLE_MS, this.waitingSince + MAX_WAIT_MS - now));
				const timer = setTimeout(() => void this.hand(), wait);
				return () => clearTimeout(timer);
			});
		});
	}

	private async hand(): Promise<void> {
		this.waitingSince = null;
		if (!this.auto || chat.busy || !chat.active || !ui.workspacePath) return;
		const fresh = [...new Set(preview.problems)].filter((line) => !this.had.has(line));
		if (fresh.length === 0 || this.turns >= MAX_TURNS) return;
		this.turns += 1;
		for (const line of fresh) this.had.add(line);
		const body = `${preview.state.url}\n\n${fresh.join('\n')}\n`;
		try {
			const file = await attachmentFromBytes(
				new TextEncoder().encode(body),
				'preview-faults.txt',
				'text/plain'
			);
			await chat.send(t('faults.note').replace('{n}', String(fresh.length)), [file]);
		} catch (err) {
			ui.setStatus(String(err));
		}
	}
}

export const faults = new FaultStore();
