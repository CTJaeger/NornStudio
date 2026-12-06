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
	connectSubscription,
	keyDelete,
	keyPresent,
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
import { rules } from './rules.svelte';
import { ui } from './ui.svelte';

/** Persisted provider record (identical shape to the Rust ProviderConfig). */
export type Provider = ProviderConfig;

/** Claude family the strip offers on Anthropic providers (user request
 *  2026-12-06: "provide them all, so the user can switch"). */
export const CLAUDE_FAMILY_MODELS = [
	'claude-opus-5-5',
	'claude-sonnet-5-5',
	'claude-fable-5-1',
	'claude-haiku-5-5'
];

/** Models a provider offers for the per-conversation model picker.
 *  The API-provided list wins (cached from the backend's /models on test or
 *  subscription connect; Anthropic falls back to the Claude family list) —
 *  the model typed in the provider settings is NOT appended, so it never
 *  appears twice (user report 2026-12-06). Only providers that offer no
 *  list at all fall back to the settings model alone. */
export function providerModelsList(p: Provider): string[] {
	if (p.api_models?.length) return p.api_models;
	if (p.extra_models?.length) return p.extra_models;
	return [p.model];
}

/** One message in a conversation. */
export interface ChatMsg {
	role: 'user' | 'assistant' | 'system';
	content: string;
	/** Set when the turn failed or was cancelled mid-stream. */
	failed?: string;
	/** Model that produced an assistant turn — the bubble identifies itself
	 *  (user request 2026-12-06: "just the robot symbol" is not enough). */
	model?: string;
	/** Provider id that produced an assistant turn — the avatar icon follows
	 *  the provider of THIS answer, not the conversation's current one
	 *  (switching providers mid-chat used to repaint older bubbles). */
	provider?: string;
}

/** A persisted conversation. */
export interface Conversation {
	id: string;
	title: string;
	providerId: string;
	/** Model override for this conversation; null/absent = provider default. */
	model?: string;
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
		typeof p.kind === 'string' &&
		(p.extra_models === undefined || Array.isArray(p.extra_models)) &&
		(p.api_models === undefined || Array.isArray(p.api_models)) &&
		// Phase 1e: a non-string `instructions` would break every turn at the
		// Rust Option<String> boundary and crash the edit form (review finding).
		(p.instructions === undefined || typeof p.instructions === 'string')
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
		providerId: string;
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
		// Anthropic records saved before the model switcher existed get the
		// Claude family offered, so the strip shows a model picker on them
		// (user request 2026-12-06). Only fills a missing field, never edits.
		let migrated = false;
		for (const p of this.providers) {
			if (p.kind === 'anthropic' && p.extra_models === undefined) {
				p.extra_models = [...CLAUDE_FAMILY_MODELS];
				migrated = true;
			}
		}
		if (migrated) this.persistProviders();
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

	/** Provider picked in the status strip before any conversation exists. */
	selectedProviderId = $state<string | null>(null);

	get activeProvider(): Provider | undefined {
		const conv = this.conversations.find((c) => c.id === this.activeId);
		const id = conv?.providerId ?? this.selectedProviderId ?? this.providers[0]?.id;
		return this.providers.find((p) => p.id === id);
	}

	/** Model picked in the status strip before any conversation exists. */
	selectedModelId = $state<string | null>(null);

	/** Model the next turn uses: conversation override, then the strip pick
	 *  (only when it belongs to the active provider), then the provider's
	 *  primary model. */
	get activeModel(): string | undefined {
		const provider = this.activeProvider;
		if (!provider) return undefined;
		const conv = this.active;
		const offered = providerModelsList(provider);
		const pick = conv?.model ?? this.selectedModelId;
		if (pick && offered.includes(pick)) return pick;
		if (offered.includes(provider.model)) return provider.model;
		// The settings model may not be in the offered list anymore (the
		// picker shows only API-provided models); default to the first
		// offered model so the select's value is always one of its options.
		return offered[0];
	}

	/** Repoints the active conversation (or the pre-conversation pick) at a
	 *  provider; the status-strip select calls this. A model override from
	 *  the previous provider must not survive the switch. */
	setActiveProvider(id: string): void {
		const conv = this.active;
		if (conv) {
			conv.providerId = id;
			conv.model = undefined;
			this.persistConversations();
		} else {
			this.selectedProviderId = id;
			this.selectedModelId = null;
		}
		void this.refreshStatus();
	}

	/** Per-conversation model switch (status-strip model select). */
	setActiveModel(model: string): void {
		const conv = this.active;
		if (conv) {
			conv.model = model;
			this.persistConversations();
		} else {
			this.selectedModelId = model;
		}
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

	/** Caches a backend's reported model list on the provider record, so the
	 *  strip's picker shows exactly what the API offers (user request
	 *  2026-12-06: the settings model must not appear next to it twice). */
	setApiModels(id: string, models: string[]): void {
		const p = this.providers.find((x) => x.id === id);
		if (!p) return;
		p.api_models = models;
		this.persistProviders();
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

		const model = this.activeModel ?? provider.model;
		conv.messages = [...conv.messages, { role: 'user', content: trimmed }];
		const assistantIndex = conv.messages.length;
		conv.messages = [...conv.messages, { role: 'assistant', content: '', model, provider: provider.id }];
		if (!conv.title) conv.title = trimmed.slice(0, 48) + (trimmed.length > 48 ? '…' : '');
		conv.updatedAt = Date.now();
		this.error = null;
		this.persistConversations();

		const channel = newId();
		this.streaming = { channel, conversationId: conv.id, assistantIndex, text: '', providerId: provider.id };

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
			// Phase 1e: Rust assembles the enabled rule scopes (global file,
			// the opened workspace's AGENTS.md/NORN.md, this provider's
			// instructions) into the system section for this turn. With every
			// scope off the request is omitted entirely, so "disable all
			// rules" costs no file I/O per turn.
			const allOff =
				!rules.enabled.global && !rules.enabled.project && !rules.enabled.provider;
			await chatStream(channel, { ...provider, model }, history, allOff ? null : {
				project_root: ui.workspacePath,
				enabled: rules.enabled
			});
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
		// Spread keeps the model stamp (and role) the slot was created with.
		conv.messages = conv.messages.map((m, i) =>
			i === assistantIndex ? { ...m, content: text, failed: failure } : m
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

	/** Secret presence for a provider badge — the value never leaves Rust. */
	async keyPresent(providerId: string): Promise<boolean> {
		try {
			return await keyPresent(providerId);
		} catch {
			return false;
		}
	}

	/** Connects a Claude subscription via the claude CLI `setup-token` flow
	 *  (browser authorization; the token is stored inside Rust). */
	async connectSubscription(providerId: string): Promise<void> {
		await connectSubscription(providerId);
		await this.refreshKeys();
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