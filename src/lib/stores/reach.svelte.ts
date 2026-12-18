/** Whether the chosen model's server answers, for the dot beside the model
 *  picker: a model-list request, the same as the provider page's connection
 *  test. Checked when the pick changes, when the window comes back to the
 *  front, and once a minute while the window is visible. */
import { chat } from './chat.svelte';

export type Reach = 'unknown' | 'ok' | 'down';

const EVERY_MS = 60_000;

class ReachStore {
	state = $state<Reach>('unknown');
	/** Why the last check failed, for the dot's tooltip. */
	detail = $state('');
	private key = '';
	private seq = 0;
	private started = false;

	init(): void {
		if (this.started) return;
		this.started = true;
		$effect.root(() => {
			$effect(() => {
				const p = chat.activeProvider;
				const key = p ? `${p.id}|${p.kind}|${p.base_url ?? ''}` : '';
				if (key === this.key) return;
				this.key = key;
				this.state = 'unknown';
				this.detail = '';
				void this.check();
			});
		});
		setInterval(() => {
			if (document.visibilityState === 'visible') void this.check();
		}, EVERY_MS);
		window.addEventListener('focus', () => void this.check());
	}

	async check(): Promise<void> {
		const p = chat.activeProvider;
		const seq = ++this.seq;
		if (!p) {
			this.state = 'unknown';
			return;
		}
		try {
			await chat.testProvider(p);
			if (seq !== this.seq) return;
			this.state = 'ok';
			this.detail = '';
		} catch (err) {
			if (seq !== this.seq) return;
			this.state = 'down';
			this.detail = String(err);
		}
	}
}

export const reach = new ReachStore();
