/** Whether each provider's server answers, for the model picker: the dot
 *  beside it shows the chosen one, and a model of a server that does not
 *  answer cannot be picked. One model-list request per provider, the same as
 *  the provider page's connection test; its answer also keeps the picker's
 *  list current. Checked when the providers or the pick change, when the
 *  picker is opened, when the window comes back to the front, and once a
 *  minute while the window is visible. */
import { chat, type Provider } from './chat.svelte';
import { keepKnown, listChanged, type Reach } from '../reachList';

export type { Reach };

const EVERY_MS = 60_000;
/** No more than one round in this time, however often it is asked for. */
const AT_MOST_EVERY_MS = 5_000;
/** Cap on one check: the provider's list request has a connect timeout but no
 *  read timeout, so a server that accepts the connection then stalls would
 *  otherwise hang the check and leave the dot grey forever. */
const CHECK_CAP_MS = 15_000;
const CAP_MSG = 'no answer within 15 s';

class ReachStore {
	/** By provider id. */
	private all = $state<Record<string, { state: Reach; detail: string }>>({});
	private key = '';
	/** The check a provider's answer has to belong to, by provider id. */
	private seq: Record<string, number> = {};
	private last = 0;
	private started = false;

	/** The chosen model's server. */
	get state(): Reach {
		return this.of(chat.activeProvider?.id);
	}

	/** Why the chosen server's last check failed, for the dot's tooltip. */
	get detail(): string {
		const id = chat.activeProvider?.id;
		return (id && this.all[id]?.detail) || '';
	}

	of(id: string | undefined): Reach {
		return (id && this.all[id]?.state) || 'unknown';
	}

	init(): void {
		if (this.started) return;
		this.started = true;
		$effect.root(() => {
			$effect(() => {
				const key = chat.providers
					.map((p) => `${p.id}|${p.kind}|${p.base_url ?? ''}`)
					.join('\n');
				if (key === this.key) return;
				this.key = key;
				this.all = keepKnown(
					this.all,
					chat.providers.map((p) => p.id)
				);
				void this.check(true);
			});
		});
		setInterval(() => {
			if (document.visibilityState === 'visible') void this.check();
		}, EVERY_MS);
		window.addEventListener('focus', () => void this.check());
	}

	/** Asks every provider's server. */
	async check(now = false): Promise<void> {
		const at = Date.now();
		if (!now && at - this.last < AT_MOST_EVERY_MS) return;
		this.last = at;
		await Promise.all(chat.providers.map((p) => this.checkOne(p)));
	}

	private async checkOne(p: Provider): Promise<void> {
		const seq = (this.seq[p.id] ?? 0) + 1;
		this.seq[p.id] = seq;
		const set = (state: Reach, detail: string) => {
			if (this.seq[p.id] !== seq || !chat.providers.some((x) => x.id === p.id)) return false;
			const was = this.all[p.id];
			if (was?.state !== state || was.detail !== detail) {
				this.all = { ...this.all, [p.id]: { state, detail } };
			}
			return true;
		};
		try {
			const models = await this.withCap(chat.testProvider(p));
			if (!set('ok', '')) return;
			// What the server offers now: a model loaded since shows, one
			// taken away goes. Only a list that came from the server is
			// replaced — one the user keeps by hand stays theirs.
			if (p.api_models?.length && listChanged(p.api_models, models)) {
				chat.setApiModels(p.id, models);
			}
		} catch (err) {
			set('down', String(err));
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
