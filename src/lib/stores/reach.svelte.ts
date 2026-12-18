/** Whether the chosen model's server answers, for the dot beside the model
 *  picker: a model-list request, the same as the provider page's connection
 *  test. Checked when the pick changes, when the window comes back to the
 *  front, and once a minute while the window is visible. */
import { chat } from './chat.svelte';

export type Reach = 'unknown' | 'ok' | 'down';

const EVERY_MS = 60_000;
/** Cap on one check: the provider's list request has a connect timeout but no
 *  read timeout, so a server that accepts the connection then stalls would
 *  otherwise hang the check and leave the dot grey forever. */
const CHECK_CAP_MS = 15_000;
const CAP_MSG = 'no answer within 15 s';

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
			await this.withCap(chat.testProvider(p));
			if (seq !== this.seq) return;
			this.state = 'ok';
			this.detail = '';
		} catch (err) {
			if (seq !== this.seq) return;
			this.state = 'down';
			this.detail = String(err);
		}
	}

	/** Runs the request but settles within CHECK_CAP_MS even if the backend
	 *  stalls, so the dot never hangs on "checking". Rejects with the same plain
	 *  string the backend errors arrive as, so the tooltip reads alike. The
	 *  underlying request is left to finish on its own; the seq guard drops a
	 *  stale result. */
	private withCap<T>(promise: Promise<T>): Promise<T> {
		let timer: ReturnType<typeof setTimeout> | undefined;
		const cap = new Promise<never>((_, reject) => {
			timer = setTimeout(() => reject(CAP_MSG), CHECK_CAP_MS);
		});
		return Promise.race([promise, cap]).finally(() => {
			if (timer !== undefined) clearTimeout(timer);
		});
	}
}

export const reach = new ReachStore();
