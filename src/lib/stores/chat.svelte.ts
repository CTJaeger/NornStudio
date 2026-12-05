/**
 * Chat store: provider registry, conversations, streaming turns and the
 * key/vault layer.
 *
 * Secrets never live here — provider configs are plain (non-secret) records
 * persisted in localStorage; API keys go through the Rust key store (OS
 * keyring or the age vault), and the UI only ever handles them transiently
 * while the user types one into the key form.
 *
 * Streaming follows the Rust contract: `chat_stream(channel, config,
 * messages)` spawns the task and emits `chat://<channel>` events
 * (`delta` / `done` / `failed`); this store owns one listener per channel.
 */
import { browser } from '$app/env';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import {
	chatCancel,
	chatStatus,
	chatStream,
	keyDelete,
	keySave,
	keyStatus,
	providerModels,
	vaultLock,
	vaultUnlock,
	type ChatEvent,
	type ChatMessage,
	type ChatStatus,
	type KeyStatus,
	type ProviderConfig,
	type ProviderKind,
	type Usage
} from '../ipc';

/** Persisted provider record (identical shape to the Rust ProviderConfig). */
export type Provider = ProviderConfig;

/** One message in a conversation. */
export interface ChatMsg {
	role: 'user' | 'assistant' | 'system';
	content: string;
	/** Set when the turn failed or was cancelled mid-stream. */
	failed?: string;
}

/** A persisted conversation. */
export interface Conversation {
	id: string;
	title: string;
	providerId: string;
	messages: ChatMsg[];
	createdAt: number;
	updatedAt: number;
	/** Last usage reported by the backend, for the status strip. */
	usage: Usage | null;
}

const PROVIDERS_KEY = 'ai-studio.providers';
const CONVERSATIONS_KEY = 'ai-studio.conversations';
/** Keep the history bounded; oldest conversations are dropped first. */
const MAX_CONVERSATIONS = 50;
/** Rough chars-per-token estimate for the compaction hint. */
const CHARS_PER_TOKEN = 4;
/** Estimated context size where the UI suggests compacting (Phase 1 heuristic). */
const COMPACT_SUGGEST_TOKENS = 64_000;

function isProvider(v: unknown): v is Provider {
	const p = v as Provider;
	return (
		!!p &&
		typeof p.id === 'string' &&
		typeof p.name === 'string' &&
		typeof p.model === 'string' &&
		typeof p.kind === 'string'
	);
}

function isConversation(v: unknown): v is Conversation {
	const c = v as Conversation;
	return !!c && typeof c.id === 'string' && Array.isArray(c.messages);
}

/** Loads a persisted list, dropping entries whose shape no longer matches
 *  (stale or foreign data must not crash the view — review finding 14). */
function loadList<T>(key: string, valid: (v: unknown) => v is T): T[] {
	if (!browser) return [];
	try {
		const raw = localStorage.getItem(key);
		if (!raw) return [];
		const parsed: unknown = JSON.parse(raw);
		if (!Array.isArray(parsed)) return [];
		return parsed.filter(valid);
	} catch {
		return [];
	}
}

function newId(): string {
	return crypto.randomUUID();
}

class ChatStore {
	providers = $state<Provider[]>([]);
	conversations = $state<Conversation[]>([]);
	activeId = $state<string | null>(null);

	/** Non-null while a stream is running. */
	streaming = $state<{
		channel: string;
		conversationId: string;
		assistantIndex: number;
		text: string;
	} | null>(null);

	error = $state<string | null>(null);
	keys = $state<KeyStatus | null>(null);
	status = $state<ChatStatus | null>(null);

	/** Set when a key save hit a locked/absent vault; retried after unlock. */
	pendingKey = $state<{ providerId: string; secret: string } | null>(null);

	private unlisten: UnlistenFn | null = null;
	private loaded = false;

	/** Reads persisted state once (called from the view's mount). */
	init(): void {
		if (this.loaded || !browser) return;
		this.loaded = true;
		this.providers = loadList(PROVIDERS_KEY, isProvider);
		this.conversations = loadList(CONVERSATIONS_KEY, isConversation);
		this.activeId = this.conversations[0]?.id ?? null;
		void this.refreshKeys();
		void this.refreshStatus();
	}

	// -- persistence ---------------------------------------------------------

	private persistProviders(): void {
		if (browser) localStorage.setItem(PROVIDERS_KEY, JSON.stringify(this.providers));
	}

	private persistConversations(): void {
		if (!browser) return;
		if (this.conversations.length > MAX_CONVERSATIONS) {
			this.conversations = this.conversations
				.slice()
				.sort((a, b) => b.updatedAt - a.updatedAt)
				.slice(0, MAX_CONVERSATIONS);
		}
		try {
			localStorage.setItem(CONVERSATIONS_KEY, JSON.stringify(this.conversations));
		} catch (err) {
			// Quota overflow must not throw inside send/finalize (finding 14).
			this.error = `conversation history could not be saved: ${String(err)}`;
		}
	}

	// -- provider registry ---------------------------------------------------

	get activeProvider(): Provider | undefined {
		const conv = this.conversations.find((c) => c.id === this.activeId);
		return this.providers.find((p) => p.id === conv?.providerId);
	}

	addProvider(p: Provider): void {
		this.providers = [...this.providers.filter((x) => x.id !== p.id), p];
		this.persistProviders();
		void this.refreshStatus();
	}

	removeProvider(id: string): void {
		this.providers = this.providers.filter((p) => p.id !== id);
		this.persistProviders();
		// Drop the secret too; conversations keep their history but show a
		// "provider missing" hint until the user repoints or deletes them.
		void keyDelete(id).catch(() => undefined);
		void this.refreshStatus();
	}

	/** Connection test: lists models the backend offers (key from store). */
	async testProvider(p: Provider): Promise<string[]> {
		return providerModels(p);
	}

	// -- conversations -------------------------------------------------------

	get active(): Conversation | undefined {
		return this.conversations.find((c) => c.id === this.activeId);
	}

	selectConversation(id: string): void {
		this.activeId = id;
		void this.refreshStatus();
	}

	newConversation(provider: Provider): string {
		const conv: Conversation = {
			id: newId(),
			title: '',
			providerId: provider.id,
			messages: [],
			createdAt: Date.now(),
			updatedAt: Date.now(),
			usage: null
		};
		this.conversations = [conv, ...this.conversations];
		this.activeId = conv.id;
		this.persistConversations();
		return conv.id;
	}

	deleteConversation(id: string): void {
		this.conversations = this.conversations.filter((c) => c.id !== id);
		if (this.activeId === id) this.activeId = this.conversations[0]?.id ?? null;
		this.persistConversations();
	}

	// -- streaming -----------------------------------------------------------

	/** Sends a user turn; resolves when the stream finished or failed. */
	async send(text: string): Promise<void> {
		const trimmed = text.trim();
		if (!trimmed || this.streaming) return;
		const provider = this.activeProvider;
		if (!provider) {
			this.error = 'No provider configured for this conversation';
			return;
		}
		let conv = this.active;
		if (!conv) {
			this.newConversation(provider);
			conv = this.active;
			if (!conv) return;
		}

		conv.messages = [...conv.messages, { role: 'user', content: trimmed }];
		const assistantIndex = conv.messages.length;
		conv.messages = [...conv.messages, { role: 'assistant', content: '' }];
		if (!conv.title) conv.title = trimmed.slice(0, 48) + (trimmed.length > 48 ? '…' : '');
		conv.updatedAt = Date.now();
		this.error = null;
		this.persistConversations();

		const channel = newId();
		this.streaming = { channel, conversationId: conv.id, assistantIndex, text: '' };

		// History = everything up to (not including) the empty assistant slot.
		const history: ChatMessage[] = conv.messages
			.slice(0, assistantIndex)
			.map((m) => ({ role: m.role, content: m.content }));

		this.unlisten = await listen<ChatEvent>(`chat://${channel}`, (event) => {
			const state = this.streaming;
			if (!state || state.channel !== channel) return;
			switch (event.payload.type) {
				case 'delta':
					state.text += event.payload.text;
					break;
				case 'done': {
					const text = state.text;
					this.closeStream();
					this.writeFinal(conv!, assistantIndex, text, event.payload.usage ?? null);
					break;
				}
				case 'failed': {
					const text = state.text;
					this.closeStream();
					this.writeFinal(conv!, assistantIndex, text, null, event.payload.message);
					break;
				}
			}
		});

		try {
			await chatStream(channel, provider, history);
		} catch (err) {
			// Invoke-level failure (e.g. governor rejection) before streaming.
			// Only finalize if nobody else already did (stop/done race, finding 2).
			if (this.streaming?.channel !== channel) return;
			const text = this.streaming.text;
			this.closeStream();
			this.writeFinal(conv, assistantIndex, text, null, String(err));
		}
	}

	/** Aborts the running stream; partial text stays as the final answer. */
	async stop(): Promise<void> {
		const state = this.streaming;
		if (!state) return;
		// Claim finalization synchronously *before* awaiting: a `done` event
		// or a second Stop click must not write over this result (finding 2).
		const { text, conversationId, assistantIndex } = state;
		this.closeStream();
		await chatCancel(state.channel).catch(() => undefined);
		const conv = this.conversations.find((c) => c.id === conversationId);
		if (conv) this.writeFinal(conv, assistantIndex, text, null, 'cancelled');
	}

	/** Detaches the event listener and marks the stream finished. */
	private closeStream(): void {
		const un = this.unlisten;
		this.unlisten = null;
		this.streaming = null;
		void un?.();
	}

	/** Writes the final assistant message; single writer per turn. */
	private writeFinal(
		conv: Conversation,
		assistantIndex: number,
		text: string,
		usage: Usage | null,
		failure?: string
	): void {
		conv.messages = conv.messages.map((m, i) =>
			i === assistantIndex
				? { role: 'assistant' as const, content: text, failed: failure }
				: m
		);
		conv.usage = usage ?? conv.usage;
		conv.updatedAt = Date.now();
		this.persistConversations();
		if (failure && failure !== 'cancelled') this.error = failure;
		void this.refreshStatus();
	}

	// -- key store / vault ---------------------------------------------------

	async refreshKeys(): Promise<void> {
		try {
			this.keys = await keyStatus();
		} catch (err) {
			this.error = String(err);
		}
	}

	/**
	 * Stores a provider secret. When the vault is needed but locked (or has
	 * no password yet), the request is parked in `pendingKey` and the UI
	 * prompts for the master password; {@link unlockVault} retries it.
	 */
	async setKey(providerId: string, secret: string): Promise<void> {
		try {
			await keySave(providerId, secret);
			this.pendingKey = null;
			await this.refreshKeys();
		} catch (err) {
			const msg = String(err);
			if (msg.includes('vault:locked') || msg.includes('vault:no-password')) {
				this.pendingKey = { providerId, secret };
			} else {
				this.error = msg;
			}
		}
	}

	/** Unlocks (or creates) the vault and retries a parked key save. */
	async unlockVault(password: string): Promise<void> {
		try {
			await vaultUnlock(password);
			await this.refreshKeys();
			const pending = this.pendingKey;
			this.pendingKey = null;
			if (pending) await this.setKey(pending.providerId, pending.secret);
		} catch (err) {
			this.error = String(err);
		}
	}

	async lockVault(): Promise<void> {
		await vaultLock();
		this.pendingKey = null;
		await this.refreshKeys();
	}

	// -- status strip --------------------------------------------------------

	async refreshStatus(): Promise<void> {
		const provider = this.activeProvider;
		if (!provider) {
			this.status = null;
			return;
		}
		try {
			this.status = await chatStatus(provider);
		} catch {
			this.status = null;
		}
	}

	/** Estimated context tokens of the active conversation (chars / 4). */
	get estimatedTokens(): number {
		const conv = this.active;
		if (!conv) return 0;
		const chars = conv.messages.reduce((sum, m) => sum + m.content.length, 0);
		return Math.round(chars / CHARS_PER_TOKEN);
	}

	/** True when the estimate crosses the compaction suggestion threshold. */
	get suggestCompact(): boolean {
		return this.estimatedTokens >= COMPACT_SUGGEST_TOKENS;
	}
}

export const chat = new ChatStore();
export type { ProviderKind };