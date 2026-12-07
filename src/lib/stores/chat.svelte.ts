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
	resolveContextWindow,
	vaultLock,
	vaultUnlock,
	type ChatEvent,
	type ChatMessage,
	type ChatStatus,
	type KeyStatus,
	type ProbeInfo,
	type ProviderConfig,
	type ProviderKind,
	type Usage
} from '../ipc';
import { t } from '../i18n';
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
	/** Auto-compaction artifact: a model-written summary that replaced older
	 *  messages. Rendered as a distinct "compacted context" bubble. */
	compacted?: boolean;
	/** Replaced by a summary: stays in the conversation (user decision
	 *  2026-12-07: compacted history is kept, fully visible, dimmed) but is
	 *  NEVER sent to the model — every history/estimate/keep-budget site
	 *  filters these out. */
	superseded?: boolean;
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
	/** Per-conversation auto-compaction opt-out (absent = on, user request
	 *  2026-12-06: compaction runs automatically, visibly, before the
	 *  context is full). */
	autoCompact?: boolean;
	/** Calibration anchor for the token estimate: the backend-reported
	 *  `input_tokens` of the turn whose history was `chars` long. The delta
	 *  since then is estimated chars/4. Reset on compaction (new history). */
	contextBaseline?: { tokens: number; chars: number } | null;
	/** Estimated tokens right after the last successful compaction. The
	 *  re-fire guard needs it: a summary that did not free enough space must
	 *  not make every subsequent turn pay for another compaction turn
	 *  (review finding, 2026-12-06). */
	lastCompactTokens?: number | null;
}

const PROVIDERS_KEY = 'ai-studio.providers';
/** Provider records the loader rejected as incomplete. Kept instead of
 *  silently dropped: a load-time drop followed by any persist made the loss
 *  permanent (the lost Claude Subscription record, 2026-12-07) — quarantining
 *  preserves the data for recovery and a status message makes it visible. */
const PROVIDER_QUARANTINE_KEY = 'ai-studio.providers.quarantine';
/** Last provider picked in the status strip (persisted: the chat must
 *  remember it across opens — user question 2026-12-07). */
const SELECTED_PROVIDER_KEY = 'ai-studio.chat.selectedProvider';
/** Fallback provider for a new chat / first open when nothing was picked. */
const DEFAULT_PROVIDER_KEY = 'ai-studio.chat.defaultProvider';
/** Last open conversation — the chat reopens where it was left (the user's
 *  "remembers … when opening the next time", 2026-12-07). */
const ACTIVE_CONVERSATION_KEY = 'ai-studio.chat.activeConversation';
const CONVERSATIONS_KEY = 'ai-studio.conversations';
/** Keep the history bounded; oldest conversations are dropped first. */
const MAX_CONVERSATIONS = 50;
/** Rough chars-per-token estimate for the compaction hint. */
const CHARS_PER_TOKEN = 4;
/** Auto-compaction trigger: at this fraction of the context window the
 *  history is summarized automatically — early enough that the turn after
 *  it always fits (user request 2026-12-06: "before the content is full and
 *  it's not working anymore"). */
const COMPACT_TRIGGER_RATIO = 0.8;
/** After compaction, this fraction of the window (in chars/4) stays as raw
 *  recent turns; everything older lives on only through the summary. */
const COMPACT_KEEP_RATIO = 0.25;
/** Summary size cap: summary + kept tail must stay under the trigger ratio
 *  (0.5 + 0.25 < 0.8), so one compaction is guaranteed to actually free
 *  space; an overlong summary is cut at a paragraph boundary (review
 *  finding — an unbounded summary kept re-firing compaction every turn). */
const COMPACT_SUMMARY_MAX_RATIO = 0.5;
/** Re-fire margin: after a compaction, the estimate must exceed the
 *  post-compaction value by this fraction of the window before the next
 *  automatic compaction may fire. */
const COMPACT_RE_FIRE_MARGIN_RATIO = 0.1;
/** Context-window sanity bounds (tokens) — ONE source for the frontend:
 *  sanitizeContextWindow and ProviderManager's form/validation share these,
 *  so the form can never accept a window the loader drops (review finding:
 *  duplicated literals drifted). They mirror Rust's MIN/MAX_CONTEXT_WINDOW
 *  in commands/context.rs — the two stacks cannot share code, so a bound
 *  change must be made in both places (the comments there say the same). */
export const MIN_CONTEXT_WINDOW = 1024;
export const MAX_CONTEXT_WINDOW = 100_000_000;
/** Manual slot-count ceiling — mirrors Rust's MAX_SLOTS
 *  (commands/context.rs): a value above u32::MAX or a fractional one fails
 *  serde's Option<u32> on EVERY Tauri command carrying the provider record,
 *  bricking the provider until the record is hand-fixed (review finding —
 *  the same boundary class context_window guards). Out-of-range becomes
 *  "unset" at save and at load. */
export const MAX_SLOTS_TOTAL = 1024;
/** Chars of the messages the model actually sees. Superseded messages stay
 *  in the conversation for the user (dimmed, user decision 2026-12-07) but
 *  never enter the context — every estimate/keep-budget/re-anchor site goes
 *  through here so the numbers agree with what is sent. */
function inContextChars(messages: ChatMsg[]): number {
	return messages.reduce((sum, m) => (m.superseded ? sum : sum + m.content.length), 0);
}
/** The compaction turn's instruction. English on purpose: it is model-
 *  agnostic infrastructure, not user content, and every backend handles it. */
const COMPACTION_INSTRUCTION = [
	'This conversation has grown close to the model\'s context limit.',
	'Summarize everything so far so the conversation can continue:',
	'preserve decisions, facts, file paths, code state, user preferences and',
	'open tasks; drop greetings and filler. Output only the summary, no preface.'
].join(' ');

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
		(p.instructions === undefined || typeof p.instructions === 'string') &&
		// Context awareness: context_window is deliberately NOT shape-checked
		// here — sanitizeBounded() normalizes EVERY corrupt shape (string,
		// NaN, out-of-range) to null at load, so one malformed window never
		// drops the whole provider record (review finding).
		// The probe stamp is a plain string; a corrupt one would mismatch
		// every model and silently disable the cached window (review finding).
		(p.context_window_model === undefined ||
			p.context_window_model === null ||
			typeof p.context_window_model === 'string')
	);
}

/** Maps a persisted numeric field (context_window, slots_total) onto the
 *  range Rust accepts, mirroring its sanity bounds: fractional values floor,
 *  out-of-range / NaN / non-number values become null ("unset"). A stored
 *  5e9 fails Rust's Option<u32> deserialization on every command carrying the
 *  record (review finding) — and normalizing EVERY shape here is what keeps
 *  one malformed field from dropping the whole provider record (isProvider
 *  shape-checks only the fields whose corruption is unrecoverable). The
 *  bounds live in one helper so the two fields can never drift apart in
 *  lockstep edits (review finding). */
function sanitizeBounded(
	p: Provider,
	field: 'context_window' | 'slots_total',
	min: number,
	max: number
): Provider {
	const w = p[field];
	if (w === undefined || w === null) return p;
	const floored = Number.isFinite(w) ? Math.floor(w) : null;
	if (floored === null || floored < min || floored > max) {
		return { ...p, [field]: null };
	}
	return floored === w ? p : { ...p, [field]: floored };
}

/** context_window onto MIN..MAX_CONTEXT_WINDOW (mirrors Rust's
 *  resolve_context_window filter): the badge and the trigger must agree
 *  (review finding). */
function sanitizeContextWindow(p: Provider): Provider {
	return sanitizeBounded(p, 'context_window', MIN_CONTEXT_WINDOW, MAX_CONTEXT_WINDOW);
}

/** slots_total onto 1..MAX_SLOTS_TOTAL (≤0 is "unset" = unlimited; the form's
 *  min matches this floor). */
function sanitizeSlots(p: Provider): Provider {
	return sanitizeBounded(p, 'slots_total', 1, MAX_SLOTS_TOTAL);
}

/** Maps corrupted persisted compaction fields onto sane values: the token
 *  estimate, the re-fire anchor and the opt-out all come from storage, and a
 *  corrupted contextBaseline (e.g. a string token count) would poison
 *  estimateTokensOf to NaN — every comparison false, auto-compaction
 *  silently disabled and NaN in the strip (review finding — the same
 *  load-time hardening sanitizeContextWindow does for providers). */
function sanitizeConversation(c: Conversation): Conversation {
	// Baseline: both fields must be finite; anything else drops to null
	// (pure chars/4 until the next calibrated turn).
	const b = c.contextBaseline;
	const contextBaseline =
		b != null && Number.isFinite(b.tokens) && Number.isFinite(b.chars)
			? {
					tokens: Math.max(0, Math.floor(b.tokens)),
					chars: Math.max(0, Math.floor(b.chars))
				}
			: null;
	// Re-fire anchor: finite, else "never compacted".
	const last = c.lastCompactTokens;
	const lastCompactTokens = last != null && Number.isFinite(last) ? Math.max(0, Math.floor(last)) : null;
	// Opt-out: only an explicit false disables — a corrupted value (string,
	// number) must not silently flip the user's choice; absent reads as on.
	const autoCompact = c.autoCompact === false ? false : true;
	// Malformed message elements are SALVAGED, not fatal: dropping the record
	// over one corrupt element would destroy the whole history, and the
	// estimate/render paths deref m.content on every render (review finding).
	// filter keeps the surviving elements' identities, so an equal length
	// means nothing was removed.
	const messages = c.messages.filter(isWellFormedMessage);
	// Keep the SAME object when nothing needed repair: init() compares
	// identities to tell whether storage held corrupt values, so the
	// sanitization can be persisted once instead of leaving storage corrupted
	// until the next unrelated save (review finding).
	const baseUnchanged =
		contextBaseline === null
			? b === undefined || b === null
			: b != null && contextBaseline.tokens === b.tokens && contextBaseline.chars === b.chars;
	if (
		messages.length === c.messages.length &&
		baseUnchanged &&
		lastCompactTokens === (last ?? null) &&
		autoCompact === (c.autoCompact ?? true)
	) {
		return c;
	}
	return { ...c, messages, contextBaseline, lastCompactTokens, autoCompact };
}

function isConversation(v: unknown): v is Conversation {
	const c = v as Conversation;
	// Only the record's shape is checked here: a malformed MESSAGE element is
	// salvaged field-by-field by sanitizeConversation (dropping the record
	// would destroy the rest of the history — review finding), like the
	// provider side repairs corrupt fields instead of dropping records.
	return !!c && typeof c.id === 'string' && Array.isArray(c.messages);
}

/** A message element the estimate/compact/render paths can safely deref:
 *  object shape, known role, string content. Anything else is corrupt
 *  (hand-edit, partial write, older schema) and gets filtered out. */
function isWellFormedMessage(m: unknown): m is ChatMsg {
	return (
		m != null &&
		typeof m === 'object' &&
		((m as ChatMsg).role === 'user' ||
			(m as ChatMsg).role === 'assistant' ||
			(m as ChatMsg).role === 'system') &&
		typeof (m as ChatMsg).content === 'string'
	);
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

/** Parses a persisted JSON array WITHOUT validating entries — the caller
 *  splits valid from invalid itself (quarantine, see PROVIDER_QUARANTINE_KEY). */
function loadRawList(key: string): unknown[] {
	if (!browser) return [];
	try {
		const raw = localStorage.getItem(key);
		if (!raw) return [];
		const parsed: unknown = JSON.parse(raw);
		return Array.isArray(parsed) ? parsed : [];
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

	/** Non-null while a stream is running. `mode: 'compact'` marks the
	 *  auto-compaction turn (assistantIndex -1: it writes no chat bubble). */
	streaming = $state<{
		channel: string;
		conversationId: string;
		assistantIndex: number;
		text: string;
		providerId: string;
		mode: 'turn' | 'compact';
		/** Chars of the history sent this turn — the calibration anchor for
		 *  the token estimate once the backend reports input_tokens. */
		historyChars: number;
	} | null>(null);

	/** A send is in flight but has not claimed `streaming` yet: the status
	 *  await and a possible compaction run before the claim. send()'s guard
	 *  rejects a second send during that window — keydown auto-repeat or a
	 *  fast double-click would otherwise race two sends to the same slots:
	 *  the second overwrites `streaming`, the first turn's assistant slot
	 *  stays empty forever while its backend task runs on (review finding).
	 *  Released by send()'s finally on every exit path. */
	private sending = $state(false);

	/** Stop pressed while a send is in its PRE-stream phase (the status await,
	 *  before `streaming` is claimed and before any chat_cancel handle
	 *  exists): send() checks the flag after the await and aborts cleanly —
	 *  without it a hung status IPC would leave the composer with no cancel
	 *  affordance at all (review finding). Reset when a send claims. */
	private cancelRequested = $state(false);

	/** True while a send is in flight in ANY phase (the pre-stream window the
	 *  `sending` claim covers, plus a running stream). The composer's own
	 *  guard must see both: clearing the input before send()'s guard could
	 *  reject would silently lose the message (review finding). Both backing
	 *  fields are `$state`: a send that aborts before claiming a stream must
	 *  still re-render the composer (Send instead of a dead Stop button —
	 *  review finding). */
	get busy(): boolean {
		return this.streaming !== null || this.sending;
	}

	/** Resolved context window (tokens) of the active provider+model, or null
	 *  when unknown (no auto-compaction trigger). Refreshed with the status. */
	contextWindow = $state<number | null>(null);

	/** Model the resolved contextWindow belongs to. The window depends on the
	 *  model (per-model heuristic table): a model switch inside send()'s status
	 *  await could land a window for the NEW model while the turn was composed
	 *  for the old one — judging that history against it would use the wrong
	 *  budget (review finding). send()'s compaction guard requires a match. */
	private windowModel: string | null = null;

	/** Provider the resolved contextWindow belongs to. Two providers can serve
	 *  the SAME model name from different servers with different real windows
	 *  (a probed llama.cpp box vs a smaller one); comparing only the model name
	 *  would let a conversation compact against the other provider's window
	 *  (review finding). send()'s compaction guard requires both to match. */
	private windowProviderId: string | null = null;

	/** Resolves the deferred the running compaction waits on (stop() path).
	 *  The resolve value carries the outcome: `true` = cancelled by Stop.
	 *  stop() claims this field synchronously *before* any await — a new
	 *  compaction started during the cancel await would otherwise have its
	 *  resolver fired by the old stop() (review finding, round 6). */
	private compactResolve: ((cancelled: boolean) => void) | null = null;

	/** True while `error` describes an ongoing state problem (a failed history
	 *  persist, "context still near the limit after compaction") rather than a
	 *  one-turn failure: such errors must survive a successful turn and stay
	 *  until a later send supersedes them (review findings, round 7). Maintained
	 *  by the turn lifecycle (send / compact / writeFinal); interleaved UI
	 *  errors retire at the next send's clear. */
	private errorPersistent = false;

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
		// Providers: validate every entry, but quarantine the rejects instead
		// of dropping them silently — a drop plus any later persist made the
		// loss permanent (the lost Claude Subscription record, 2026-12-07),
		// and the status message makes a quarantine visible while it happens.
		const rawAll = loadRawList(PROVIDERS_KEY);
		const kept: Provider[] = [];
		const dropped: unknown[] = [];
		for (const entry of rawAll) (isProvider(entry) ? kept : dropped).push(entry);
		const rawProviders = kept;
		if (dropped.length) {
			try {
				localStorage.setItem(PROVIDER_QUARANTINE_KEY, JSON.stringify(dropped));
			} catch {
				// Storage full: quarantine is best effort, never fatal.
			}
			ui.setStatus(
				t('chat.providersQuarantined').replace('{n}', String(dropped.length))
			);
		}
		this.providers = rawProviders.map((p) => sanitizeSlots(sanitizeContextWindow(p)));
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
		// Persist the sanitized state ONCE: in-memory sanitization alone
		// leaves storage corrupted until the next unrelated save, and the
		// sanitizers return the SAME object when nothing changed — so this
		// only writes when a value was actually repaired (review finding).
		if (migrated || this.providers.some((p, i) => p !== rawProviders[i])) {
			this.persistProviders();
		}
		const rawConversations = loadList(CONVERSATIONS_KEY, isConversation);
		this.conversations = rawConversations.map(sanitizeConversation);
		if (this.conversations.some((c, i) => c !== rawConversations[i])) {
			this.persistConversations();
		}
		// Remembered state: last open conversation, last strip pick and the
		// default — each only when its id still resolves to a record (a
		// stale pick falls through to the chain's next link).
		const storedActive = this.readString(ACTIVE_CONVERSATION_KEY);
		this.activeId =
			storedActive && this.conversations.some((c) => c.id === storedActive)
				? storedActive
				: (this.conversations[0]?.id ?? null);
		const storedSelected = this.readString(SELECTED_PROVIDER_KEY);
		this.selectedProviderId =
			storedSelected && this.providers.some((p) => p.id === storedSelected)
				? storedSelected
				: null;
		const storedDefault = this.readString(DEFAULT_PROVIDER_KEY);
		this.defaultProviderId =
			storedDefault && this.providers.some((p) => p.id === storedDefault)
				? storedDefault
				: null;
		void this.refreshKeys();
		void this.refreshStatus();
	}

	// -- persistence ---------------------------------------------------------

	private persistProviders(): void {
		if (browser) localStorage.setItem(PROVIDERS_KEY, JSON.stringify(this.providers));
	}

	private persistSelectedProvider(): void {
		if (browser) localStorage.setItem(SELECTED_PROVIDER_KEY, JSON.stringify(this.selectedProviderId));
	}

	private persistDefaultProvider(): void {
		if (browser) localStorage.setItem(DEFAULT_PROVIDER_KEY, JSON.stringify(this.defaultProviderId));
	}

	private persistActiveConversation(): void {
		if (browser)
			localStorage.setItem(ACTIVE_CONVERSATION_KEY, JSON.stringify(this.activeId));
	}

	/** Reads a persisted string slot (stored via JSON.stringify). */
	private readString(key: string): string | null {
		if (!browser) return null;
		try {
			const v: unknown = JSON.parse(localStorage.getItem(key) ?? 'null');
			return typeof v === 'string' ? v : null;
		} catch {
			return null;
		}
	}

	/** Persists the conversation list; false when the write FAILED (quota) —
	 *  writeFinal must not let a turn error overwrite the "history could not
	 *  be saved" persistent error that just landed (review finding). */
	private persistConversations(): boolean {
		if (!browser) return true;
		if (this.conversations.length > MAX_CONVERSATIONS) {
			this.conversations = this.conversations
				.slice()
				.sort((a, b) => b.updatedAt - a.updatedAt)
				.slice(0, MAX_CONVERSATIONS);
		}
		try {
			localStorage.setItem(CONVERSATIONS_KEY, JSON.stringify(this.conversations));
			return true;
		} catch (err) {
			// Quota overflow must not throw inside send/finalize (finding 14).
			// Persistent: the history is NOT saved — the error must survive a
			// successful turn (writeFinal's success branch keeps it).
			this.error = `conversation history could not be saved: ${String(err)}`;
			this.errorPersistent = true;
			return false;
		}
	}

	// -- provider registry ---------------------------------------------------

	/** Provider picked in the status strip before any conversation exists.
	 *  Persisted: the chat remembers the last pick across opens. */
	selectedProviderId = $state<string | null>(null);
	/** Fallback pick for a new chat / first open ("Set as default" in the
	 *  provider manager); used only when nothing was picked. */
	defaultProviderId = $state<string | null>(null);

	get activeProvider(): Provider | undefined {
		const conv = this.conversations.find((c) => c.id === this.activeId);
		// Each link must still resolve to a record: a stale persisted pick
		// (deleted provider) falls through to the next link instead of
		// leaving the strip empty.
		const byId = (id: string | null | undefined) =>
			id ? this.providers.find((p) => p.id === id) : undefined;
		return (
			byId(conv?.providerId) ??
			byId(this.selectedProviderId) ??
			byId(this.defaultProviderId) ??
			this.providers[0]
		);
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
			this.persistSelectedProvider();
		}
		void this.refreshStatus();
	}

	/** Per-conversation model switch (status-strip model select). The
	 *  resolved context window is model-dependent (OpenAI family table,
	 *  Gemini legacy vs 1M), so the status must be refreshed too — without
	 *  it the strip keeps the previous model's window (review finding). */
	setActiveModel(model: string): void {
		const conv = this.active;
		if (conv) {
			conv.model = model;
			this.persistConversations();
		} else {
			this.selectedModelId = model;
		}
		void this.refreshStatus();
	}

	/** Per-conversation auto-compaction toggle (status strip). Auto-compaction
	 *  fires at ~80% of the context window; opting out only silences it for
	 *  THIS conversation — the provider record is untouched (user decision
	 *  2026-12-06: automatic + visible, with a visible escape hatch). */
	setAutoCompact(on: boolean): void {
		const conv = this.active;
		if (conv) {
			conv.autoCompact = on;
			this.persistConversations();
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
		// A persisted pick must not survive the record it points at (the
		// activeProvider chain falls through stale ids, but keeping them
		// would resurrect the pick on the next open).
		if (this.selectedProviderId === id) {
			this.selectedProviderId = null;
			this.persistSelectedProvider();
		}
		if (this.defaultProviderId === id) {
			this.defaultProviderId = null;
			this.persistDefaultProvider();
		}
		// Drop the secret too; conversations keep their history but show a
		// "provider missing" hint until the user repoints or deletes them.
		void keyDelete(id).catch(() => undefined);
		void this.refreshStatus();
	}

	/** Marks a provider as the fallback for new chats / first open and
	 *  persists it (user request 2026-12-07: a point to set one as default). */
	setDefaultProvider(id: string): void {
		if (!this.providers.some((p) => p.id === id)) return;
		this.defaultProviderId = id;
		this.persistDefaultProvider();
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
		// A shrinking list can drop the active provider's model from the offered
		// set, and activeModel then falls back to a DIFFERENT model — whose
		// window is model-dependent. Refresh so the strip (and send()'s
		// window guard) never keeps the old model's stamp (review finding).
		void this.refreshStatus();
	}

	/** Merges a patch into a provider record IN PLACE: addProvider() moves
	 *  the record to the end of the list, and a passive connection test must
	 *  not silently reorder the provider list (review finding). */
	patchProvider(id: string, patch: Partial<Provider>): void {
		const p = this.providers.find((x) => x.id === id);
		if (!p) return;
		Object.assign(p, patch);
		this.persistProviders();
		// The patch may carry the active provider's detected window/slots:
		// the status strip resolves them from the record.
		void this.refreshStatus();
	}

	/** Caches a local-server probe onto a provider record. The provenance
	 *  rules live HERE so every probe path follows one rule (2026-12-07:
	 *  the Tools panel's "Use" probes as well — a tool used from there must
	 *  arrive with its context window, or auto-compaction stays inactive):
	 *  a PROBE-cached value is replaced by the fresh probe (a server
	 *  restarted with a smaller `-c`, or a model switch that stalemates the
	 *  model stamp, would otherwise keep a window the backend refuses or
	 *  overshoots), while a MANUAL value stays — the user's override outranks
	 *  the probe. Declared-only windows (no runtime value) are never cached:
	 *  the runtime may be a fraction of them. */
	cacheProbe(p: Provider, probe: ProbeInfo): void {
		const patch: Partial<Provider> = {};
		if (
			probe.context_window != null &&
			probe.context_window_runtime &&
			(p.context_window == null || p.context_window_probed === true)
		) {
			patch.context_window = probe.context_window;
			patch.context_window_probed = true;
			// Stamp the model the window belongs to (Ollama probes are
			// model-scoped; llama.cpp leaves it null — server-wide). Without
			// it a per-conversation model switch would budget against the
			// wrong model's window (review finding).
			patch.context_window_model = probe.context_window_model ?? null;
		}
		if (probe.slots_total != null && (p.slots_total == null || p.slots_probed === true)) {
			patch.slots_total = probe.slots_total;
			patch.slots_probed = true;
		}
		// In-place patch: addProvider() would move the record to the end of
		// the list — a passive probe must not reorder it (review finding).
		if (Object.keys(patch).length) this.patchProvider(p.id, patch);
	}

	// -- conversations -------------------------------------------------------

	get active(): Conversation | undefined {
		return this.conversations.find((c) => c.id === this.activeId);
	}

	selectConversation(id: string): void {
		this.activeId = id;
		this.persistActiveConversation();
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
		this.persistActiveConversation();
		return conv.id;
	}

	deleteConversation(id: string): void {
		// A deleted conversation must not keep its stream or compaction
		// running: the events would mutate a detached conversation (a
		// "Context compacted" status line for a conversation that no longer
		// exists) and the backend task would burn tokens and a governor slot
		// for nothing (review finding). Cancel like stop() does — the compact
		// resolver is claimed synchronously so the waiting send() sees the
		// outcome and its liveness guard drops the turn.
		const st = this.streaming;
		if (st && st.conversationId === id) {
			const claimedCompactResolve = st.mode === 'compact' ? this.compactResolve : null;
			this.compactResolve = null;
			this.closeStream();
			if (st.mode === 'compact') claimedCompactResolve?.(true);
			void chatCancel(st.channel).catch(() => undefined);
		}
		this.conversations = this.conversations.filter((c) => c.id !== id);
		if (this.activeId === id) {
			this.activeId = this.conversations[0]?.id ?? null;
			this.persistActiveConversation();
			// The resolved window was stamped for the DELETED conversation's
			// provider/model; the new active one may differ. Re-resolve so the
			// strip and the next send never budget against the wrong window
			// (review finding).
			void this.refreshStatus();
		}
		this.persistConversations();
	}

	// -- streaming -----------------------------------------------------------

	/** Writes a cancelled turn into the conversation: the user message plus an
	 *  empty assistant slot marked `failed: 'cancelled'` — the same shape a
	 *  normal turn takes when stop() lands mid-stream. Shared by the two send()
	 *  cancel paths (stop during the pre-turn compaction, and stop landing
	 *  while compaction finishes) so the two cannot drift (review finding). */
	private writeCancelledTurn(
		conv: Conversation,
		trimmed: string,
		model: string,
		provider: Provider
	): void {
		conv.messages = [
			...conv.messages,
			{ role: 'user', content: trimmed },
			{ role: 'assistant', content: '', model, provider: provider.id, failed: 'cancelled' }
		];
		if (!conv.title) conv.title = trimmed.slice(0, 48) + (trimmed.length > 48 ? '…' : '');
		conv.updatedAt = Date.now();
		this.persistConversations();
	}

	/** Sends a user turn; resolves when the stream finished or failed. */
	async send(text: string): Promise<void> {
		const trimmed = text.trim();
		if (!trimmed || this.streaming || this.sending) return;
		const provider = this.activeProvider;
		if (!provider) {
			this.error = t('chat.noProvider');
			return;
		}
		let conv = this.active;
		if (!conv) {
			this.newConversation(provider);
			conv = this.active;
			if (!conv) return;
		}

		// Model is captured BEFORE the status await: the await can let the
		// user switch conversations, and the reactive activeModel would then
		// belong to the NEW one — the turn must answer with the model it was
		// composed against (review finding).
		const model = this.activeModel ?? provider.model;

		// Claim the send synchronously: the status await and a possible
		// compaction below run before `streaming` is claimed, and a second
		// Enter during that window would race two sends to the same slots
		// (review finding). The finally releases the claim on every exit.
		this.sending = true;
		this.cancelRequested = false;
		try {
			// A provider/model switch may still be refreshing the status (two
			// IPC calls); await it so the compaction trigger never reads the
			// previous provider's window (review finding). The inner refresh
			// catches everything, so this never rejects.
			await this.statusInflight;
			// Stop during this await (review finding): nothing has been written
			// yet — abort cleanly instead of launching a turn the user cancelled
			// before it started.
			if (this.cancelRequested) return;
			// Auto-compaction (user request 2026-12-06): before this turn lands,
			// a history crossing the trigger ratio is summarized first — the
			// compaction starts at the right time, before the context is full and
			// stops working. A failed compaction leaves the history untouched;
			// the turn proceeds and the error shows.
			let compactError = false;
			// The status await above may have let the user switch conversations
			// or providers: the resolved window now belongs to the NEW active
			// one. Compacting this conversation against it would mix state
			// (review finding) — skip auto-compaction for this send; the next
			// send from this conversation compacts. The message still lands in
			// the conversation and provider it was composed for.
			if (
				this.active?.id === conv.id &&
				this.activeProvider?.id === provider.id &&
				// The landed window must belong to the model this turn was
				// composed for: a model switch inside the status await above
				// could leave a window for the NEW model behind — compacting
				// this history against it would use the wrong budget (review
				// finding). Skip compaction for this send; the next one
				// re-checks.
				this.windowModel === model &&
				// ...and from THIS provider: the same model name can be served
				// from two servers with different real windows (review finding).
				this.windowProviderId === provider.id &&
				conv.messages.length > 0 &&
				conv.autoCompact !== false &&
				this.compactDue(conv)
			) {
				const outcome = await this.compact(conv, provider, model);
				// The conversation can be deleted while compaction runs (a long
				// window): the captured conv is then detached — persistConversations
				// only saves this.conversations, so the turn would vanish and the
				// streaming state would point at a dead id (review finding).
				// Drop the send instead.
				if (!this.conversations.some((c) => c.id === conv.id)) return;
				if (outcome === 'cancelled') {
					// Stop during the pre-turn compaction cancels the whole send
					// (review finding): the user message stays visible with a
					// cancelled assistant slot — the same shape as stopping a
					// normal turn — and no answer is streamed. stop() already set
					// the error.
					this.writeCancelledTurn(conv, trimmed, model, provider);
					return;
				}
				// Success leaves a compacted history; failure leaves the original
				// one — either way this turn proceeds. Errors set DURING compaction
				// must survive the error-clear further down: a failure explains why
				// this turn may overflow, and a success can still carry the "still
				// near the limit" warning (review findings). compact() nulls the
				// error at its start, so a non-null error after it always belongs
				// to this compaction.
				compactError = outcome === 'failed' || this.error !== null;
			}
			// Same liveness guard for the no-compaction path: the conversation can
			// be deleted during the status await above.
			if (!this.conversations.some((c) => c.id === conv.id)) return;
			// Stop may have landed while compaction was finishing — its stream had
			// already closed (`streaming` null, `sending` still true), so stop()
			// took the no-stream branch and only set cancelRequested. The check
			// above ran BEFORE compaction; re-check now, before the turn is
			// committed, or the cancelled turn would stream anyway (review
			// finding). Abort with a cancelled slot, like a cancelled compaction.
			if (this.cancelRequested) {
				this.writeCancelledTurn(conv, trimmed, model, provider);
				return;
			}
			conv.messages = [...conv.messages, { role: 'user', content: trimmed }];
			const assistantIndex = conv.messages.length;
			conv.messages = [...conv.messages, { role: 'assistant', content: '', model, provider: provider.id }];
			if (!conv.title) conv.title = trimmed.slice(0, 48) + (trimmed.length > 48 ? '…' : '');
			conv.updatedAt = Date.now();
			// An error set by this send's compaction stays visible; every other
			// start clears the previous turn's error — including a persistent one
			// that this turn supersedes.
			if (!compactError) {
				this.error = null;
				this.errorPersistent = false;
			}
			this.persistConversations();

			const channel = newId();
			// History = everything up to (not including) the empty assistant
			// slot, minus the superseded messages: they stay visible in the
			// conversation but never reach the model (user decision
			// 2026-12-07).
			const history: ChatMessage[] = conv.messages
				.slice(0, assistantIndex)
				.filter((m) => !m.superseded)
				.map((m) => ({ role: m.role, content: m.content }));
			const historyChars = history.reduce((sum, m) => sum + m.content.length, 0);
			this.streaming = {
				channel,
				conversationId: conv.id,
				assistantIndex,
				text: '',
				providerId: provider.id,
				mode: 'turn',
				historyChars
			};
			// Name the operation in the status bar for the whole stream;
			// closeStream() retires it on every exit (user request 2026-12-06).
			ui.setActivity('chat', t('chat.status.generating'));

			try {
				this.unlisten = await listen<ChatEvent>(`chat://${channel}`, (event) => {
					const state = this.streaming;
					if (!state || state.channel !== channel) return;
					switch (event.payload.type) {
						case 'delta':
							state.text += event.payload.text;
							break;
						case 'done': {
							const text = state.text;
							const chars = state.historyChars;
							this.closeStream();
							this.writeFinal(conv!, assistantIndex, text, event.payload.usage ?? null, undefined, chars);
							break;
						}
						case 'failed': {
							const text = state.text;
							const chars = state.historyChars;
							this.closeStream();
							this.writeFinal(conv!, assistantIndex, text, null, event.payload.message, chars);
							break;
						}
					}
				});
			} catch (err) {
				// Event registration failed (webview teardown / IPC error): this
				// turn can never report back. Finalize the slot as failed instead
				// of leaving the streaming state stuck — the rejection would be
				// unhandled (send() is void-called) and the composer blocked
				// until Stop (review finding). The send must then STOP: falling
				// through would spawn the backend task for a turn nobody reads —
				// it would run to completion holding a governor slot (a `-np 1`
				// llama.cpp box then rejects every next send until the orphan
				// ends; review finding).
				if (this.streaming?.channel !== channel) return;
				this.closeStream();
				this.writeFinal(conv, assistantIndex, '', null, String(err));
				return;
			}
			// Stop (or deleteConversation) may have landed DURING the listen
			// await above: stop() already finalized the slot as cancelled, and
			// its chatCancel ran against a channel whose task does not exist
			// yet — spawning now would burn a governor slot on an orphan that
			// streams to a dead channel (review finding; compact() carries the
			// same guard, and on a `-np 1` server the orphan would lock out
			// every later send until it finishes). The listener resolved during
			// that await was stored AFTER closeStream() had already nulled
			// this.unlisten — unregister it here instead of leaking one Tauri
			// listener per occurrence (review finding).
			if (this.streaming?.channel !== channel) {
				this.unlisten?.();
				this.unlisten = null;
				return;
			}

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
				// Stop may have landed while the invoke was in flight: the
				// backend task is spawned by the time the invoke resolves, so a
				// second cancel actually reaches it — the pre-invoke guard
				// cannot cover this window (review finding; compact() carries the
				// same guard). Without it the orphan streams to a dead channel,
				// burning a governor slot and tokens on a turn nobody reads.
				if (this.streaming?.channel !== channel) {
					void chatCancel(channel).catch(() => undefined);
				}
			} catch (err) {
				// Invoke-level failure (e.g. governor rejection) before streaming.
				// Only finalize if nobody else already did (stop/done race, finding 2).
				if (this.streaming?.channel !== channel) return;
				const text = this.streaming.text;
				this.closeStream();
				this.writeFinal(conv, assistantIndex, text, null, String(err));
			}
		} finally {
			this.sending = false;
		}
	}

	/** Aborts the running stream; partial text stays as the final answer. */
	async stop(): Promise<void> {
		const state = this.streaming;
		if (!state) {
			// No stream yet: a send in its pre-stream phase (status await) is
			// cancelled by request — send() checks the flag after the await and
			// aborts before anything is written (review finding).
			if (this.sending) this.cancelRequested = true;
			return;
		}
		// Claim finalization synchronously *before* awaiting: a `done` event
		// or a second Stop click must not write over this result (finding 2).
		const { text, conversationId, assistantIndex, mode } = state;
		// The assistant slot OBJECT, captured before the cancel await below: a
		// new send during that await can re-index conv.messages (auto-compaction
		// replaces the array), so the deferred writeFinal must resolve the slot
		// by identity, not the captured index — a stale index would stamp
		// partial text + 'cancelled' onto an arbitrary message (review finding).
		const convAtStop = this.conversations.find((c) => c.id === conversationId);
		const assistantSlot = convAtStop?.messages[assistantIndex];
		// Claim the compaction deferred synchronously too: closeStream() lets
		// a new send start during the cancel await below, and a new compaction
		// would overwrite the field — resolving the *then-current* resolver
		// after the await would cancel the wrong compaction and let its
		// orphaned stream rewrite the history (review finding, round 6).
		const claimedCompactResolve = mode === 'compact' ? this.compactResolve : null;
		this.compactResolve = null;
		this.closeStream();
		if (mode === 'compact') {
			// Compaction aborted: the history is untouched and the waiting
			// send() aborts the whole turn — a Stop during the pre-turn
			// compaction must not still stream the answer afterwards
			// (review finding). The effects land synchronously, BEFORE the
			// cancel await below: a new send started during that await must
			// be able to supersede them — writing the error after the await
			// would attribute a stale "compaction cancelled" message to the
			// new, healthy turn (review finding).
			this.error = t('chat.compactCancelled');
			claimedCompactResolve?.(true);
		}
		await chatCancel(state.channel).catch(() => undefined);
		if (mode === 'compact') return;
		const conv = this.conversations.find((c) => c.id === conversationId);
		if (!conv) return;
		// Identity, not the captured index: compaction during the await may
		// have re-indexed the history; indexOf -1 = the slot was replaced away
		// — nothing left to finalize (writing would corrupt the new history).
		const idx = assistantSlot ? conv.messages.indexOf(assistantSlot) : -1;
		if (idx !== -1) this.writeFinal(conv, idx, text, null, 'cancelled');
	}

	/** Detaches the event listener and marks the stream finished. */
	private closeStream(): void {
		const un = this.unlisten;
		this.unlisten = null;
		this.streaming = null;
		// Single teardown point for BOTH stream kinds (compaction + turn): the
		// status-bar "working" signal is cleared here, so every exit path —
		// done, failed, Stop, invoke error — retires it. No path can leave a
		// stuck indicator (user request 2026-12-06).
		ui.setActivity('chat', null);
		void un?.();
	}

	/** Writes the final assistant message; single writer per turn.
	 *  `historyChars` (the chars sent this turn) plus a reported
	 *  `input_tokens` re-anchor the token estimate for the next turn. */
	private writeFinal(
		conv: Conversation,
		assistantIndex: number,
		text: string,
		usage: Usage | null,
		failure?: string,
		historyChars?: number
	): void {
		// Spread keeps the model stamp (and role) the slot was created with.
		conv.messages = conv.messages.map((m, i) =>
			i === assistantIndex ? { ...m, content: text, failed: failure } : m
		);
		conv.usage = usage ?? conv.usage;
		if (usage?.input_tokens != null && historyChars !== undefined) {
			conv.contextBaseline = { tokens: usage.input_tokens, chars: historyChars };
		}
		conv.updatedAt = Date.now();
		// persistConversations may set a quota error — a persistent state
		// problem (the history is NOT saved) that must survive this turn.
		const saved = this.persistConversations();
		if (failure) {
			if (failure !== 'cancelled' && saved) {
				// The persist JUST failed: its "history could not be saved"
				// error is the more urgent fact and must not be overwritten by
				// the turn error (review finding). The failure stays visible in
				// the assistant bubble either way.
				this.error = failure;
				this.errorPersistent = false;
			}
		} else if (!this.errorPersistent) {
			// A successful turn clears one-turn errors: a compaction failure
			// the turn survived stays visible *through* the turn (it explains
			// the overflow risk), but it must not linger next to a completed
			// answer (review finding). Persistent errors (quota, "still near
			// the limit") describe ongoing state and stay until a later send
			// supersedes them (review findings, rounds 6-7).
			this.error = null;
		}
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

	/** Generation counter for refreshStatus: overlapping calls (quick
	 *  provider/model switches) can resolve out of order, and a stale call
	 *  must not overwrite the newer status/window (review finding). Every
	 *  call bumps the counter; only the newest call's results land. */
	private statusGen = 0;
	/** The in-flight refresh, so send() can await it before reading the
	 *  window (a switch's refresh may still be running when the user
	 *  sends). Never rejects — the inner refresh catches everything. */
	private statusInflight: Promise<void> | null = null;

	refreshStatus(): Promise<void> {
		this.statusInflight = this.refreshStatusInner();
		return this.statusInflight;
	}

	private async refreshStatusInner(): Promise<void> {
		const gen = ++this.statusGen;
		const provider = this.activeProvider;
		if (!provider) {
			this.status = null;
			this.contextWindow = null;
			this.windowModel = null;
			this.windowProviderId = null;
			return;
		}
		// The two IPC calls are independent: run them together instead of
		// two sequential awaits (review finding — halves the window during
		// which send() could read a stale value). The model is captured here
		// and stamped with the window it was resolved for, so send() can tell
		// whether the window belongs to its model (review finding).
		const model = this.activeModel ?? provider.model;
		const [status, window] = await Promise.all([
			chatStatus(provider).catch(() => null),
			// Context window for the compaction trigger: override (or cached
			// probe value) on the record, else the heuristic table. Pure IPC,
			// no network — safe on every provider/model change.
			resolveContextWindow(provider, model).catch(() => null)
		]);
		if (gen !== this.statusGen) return;
		this.status = status;
		this.contextWindow = window;
		this.windowModel = model;
		this.windowProviderId = provider.id;
	}

	/** Estimated context tokens of the active conversation: the backend's
	 *  reported `input_tokens` of the last turn (calibration anchor) plus a
	 *  chars/4 estimate of everything added since; pure chars/4 before the
	 *  first report. The anchor includes the system/rules section while
	 *  `chars` counts messages only, so the estimate runs high by the
	 *  system-prompt size — the safe direction (the window is the TOTAL the
	 *  request occupies, and the trigger compares against it). The divergence
	 *  scales with the rules size, not "slightly": when it makes compaction
	 *  useless (the history fits the keep budget), compact()'s pre-check
	 *  skips the summary turn and surfaces the rules/window warning instead
	 *  (review finding). */
	get estimatedTokens(): number {
		const conv = this.active;
		return conv ? this.estimateTokensOf(conv) : 0;
	}

	/** Single-entry memo for the estimate (review finding): every streaming
	 *  render re-evaluates estimatedTokens / compactThresholdReached /
	 *  compactPending, and each used to run a full O(history) reduce. The key
	 *  is O(1) to check — the messages array, the calibration anchor and the
	 *  last message's length: a writeFinal filling the placeholder changes the
	 *  length, a compaction replaces the array, a calibration replaces the
	 *  anchor. Streaming deltas accumulate on the streaming state, not the
	 *  messages, so mid-turn renders all hit the memo. */
	private estMemo: {
		msgs: ChatMsg[];
		base: Conversation['contextBaseline'];
		tailLen: number;
		value: number;
	} | null = null;

	/** Token estimate for ONE conversation. The compaction guard needs the
	 *  passed conversation's own estimate: send() awaits the status refresh,
	 *  and the user may switch chats during that await — the guard must not
	 *  mix the new active conversation's state into the old one's decision
	 *  (review finding). */
	private estimateTokensOf(conv: Conversation): number {
		const msgs = conv.messages;
		const tailLen = msgs.length > 0 ? msgs[msgs.length - 1].content.length : 0;
		const memo = this.estMemo;
		if (
			memo !== null &&
			memo.msgs === msgs &&
			memo.base === conv.contextBaseline &&
			memo.tailLen === tailLen
		) {
			return memo.value;
		}
		const chars = inContextChars(msgs);
		const base = conv.contextBaseline;
		const value =
			base && base.chars <= chars
				? Math.round(base.tokens + (chars - base.chars) / CHARS_PER_TOKEN)
				: Math.round(chars / CHARS_PER_TOKEN);
		this.estMemo = { msgs, base, tailLen, value };
		return value;
	}

	/** True when the estimate crosses the auto-compaction trigger (needs a
	 *  known window; unknown window = estimate-only display). */
	get compactThresholdReached(): boolean {
		const w = this.contextWindow;
		return w !== null && this.estimatedTokens >= Math.floor(w * COMPACT_TRIGGER_RATIO);
	}

	/** Whether auto-compaction should run before the next turn: the trigger
	 *  is crossed AND the history grew enough since the last compaction.
	 *  The margin is the re-fire guard (review finding 2026-12-06): a
	 *  summary that did not free enough space — or a compaction whose error
	 *  the user is watching — must not make every single turn pay for
	 *  another compaction turn. */
	private compactDue(conv: Conversation): boolean {
		const w = this.contextWindow;
		if (w === null) return false;
		// At most ONE in-context message can never be compacted: the keep loop
		// always keeps the newest message, so nothing could be replaced —
		// compacting would spend a model summary turn and then fail with a
		// wrong "fits the keep budget" error (review finding). Once a second
		// in-context message exists, the older one becomes replaceable.
		// (Superseded messages don't count — they are already out of context.)
		if (conv.messages.filter((m) => !m.superseded).length <= 1) return false;
		const est = this.estimateTokensOf(conv);
		if (est < Math.floor(w * COMPACT_TRIGGER_RATIO)) return false;
		const last = conv.lastCompactTokens;
		return last == null || est >= last + w * COMPACT_RE_FIRE_MARGIN_RATIO;
	}

	/** True when the NEXT send will actually compact: threshold crossed AND
	 *  the re-fire guard allows it. The strip warning uses this, not the raw
	 *  threshold — after a suppressed attempt the raw threshold would
	 *  promise a compaction that will not run (review finding). */
	get compactPending(): boolean {
		const conv = this.active;
		return conv !== undefined && this.compactDue(conv);
	}

	// -- auto-compaction -------------------------------------------------------

	/** Summarizes the conversation history in place (auto-compaction, user
	 *  request 2026-12-06). Runs as a real model turn on its own channel —
	 *  same governor, cancellation and rules delivery as a normal turn — and
	 *  resolves when the stream ended. `'success'` replaced the history;
	 *  `'failed'` left it untouched (the error is set, the caller proceeds
	 *  with the original one); `'cancelled'` means Stop won — the caller
	 *  must abort the whole send, not stream after a cancelled summary. */
	private async compact(
		conv: Conversation,
		provider: Provider,
		model: string
	): Promise<'success' | 'failed' | 'cancelled'> {
		const channel = newId();
		// The window that triggered the compaction: a provider/conversation
		// switch mid-stream could null this.contextWindow, and the keep-budget
		// must not collapse to zero because of it (review finding).
		const windowAtCompact = this.contextWindow ?? 0;
		// Pre-check (review finding): when the WHOLE history already fits the
		// keep budget, applyCompact would replace nothing — the window pressure
		// comes from the system/rules section, which compaction cannot shrink
		// (the estimate intentionally includes it: the window is the TOTAL the
		// request occupies). Skipping the summary turn here saves a wasted model
		// turn per growth margin on heavy-rules setups and surfaces the
		// actionable warning instead of the puzzling "nothing to replace".
		if (windowAtCompact > 0) {
			const keepBudgetChars = Math.floor(windowAtCompact * COMPACT_KEEP_RATIO * CHARS_PER_TOKEN);
			// In-context chars only: superseded messages never reach the model,
			// so they cannot create window pressure.
			const totalChars = inContextChars(conv.messages);
			if (totalChars <= keepBudgetChars) {
				this.error = t('chat.compactNoRoom');
				this.errorPersistent = true;
				this.anchorCompactAttempt(conv);
				return 'failed';
			}
		}
		this.streaming = {
			channel,
			conversationId: conv.id,
			assistantIndex: -1,
			text: '',
			providerId: provider.id,
			mode: 'compact',
			historyChars: 0
		};
		// Name the operation in the status bar from the moment the summary turn
		// starts; closeStream() retires it on every exit (user request 2026-12-06).
		ui.setActivity('chat', t('chat.status.compacting'));
		this.error = null;
		this.errorPersistent = false;
		let compacted = false;
		// The resolve value carries the outcome: `false` = the stream ended
		// on its own (done/failed/invoke error), `true` = Stop claimed this
		// compaction. stop() claims the resolver synchronously *before* any
		// await, so a compaction started during a cancel await can never
		// receive the old stop's signal (review finding, round 6).
		let finalize: (cancelled: boolean) => void = () => {};
		const finished = new Promise<boolean>((resolve) => {
			finalize = resolve;
			this.compactResolve = resolve;
		});
		try {
			this.unlisten = await listen<ChatEvent>(`chat://${channel}`, (event) => {
				const state = this.streaming;
				if (!state || state.channel !== channel || state.mode !== 'compact') return;
				switch (event.payload.type) {
					case 'delta':
						state.text += event.payload.text;
						break;
					case 'done': {
						const text = state.text;
						this.closeStream();
						this.compactResolve = null;
						compacted = this.applyCompact(conv, text, windowAtCompact);
						finalize(false);
						break;
					}
					case 'failed': {
						this.closeStream();
						this.compactResolve = null;
						// History untouched; the turn proceeds and the error shows.
						this.error = `${t('chat.compactFailed')}: ${event.payload.message}`;
						finalize(false);
						break;
					}
				}
			});
		} catch (err) {
			// Event registration failed (webview teardown / IPC error): no
			// event can ever arrive on this channel. Without this the
			// deferred hangs send() forever and the streaming state silently
			// blocks the composer (review finding). Same shape as the
			// invoke-level failure below: history untouched, the turn
			// proceeds with the error shown.
			if (this.streaming?.channel !== channel) {
				// Stop landed during the listen await: report the cancel.
				return 'cancelled';
			}
			this.closeStream();
			this.compactResolve = null;
			this.error = `${t('chat.compactFailed')}: ${String(err)}`;
			finalize(false);
			this.anchorCompactAttempt(conv);
			return 'failed';
		}
		// Stop may have landed between the streaming setup and the invoke:
		// the cancel already resolved this promise — spawning the turn now
		// would burn tokens on an orphaned summary nobody reads (review
		// finding). No re-fire anchor: the cancel is the user's decision,
		// and the unchanged history must re-trigger compaction on the next
		// send (the opt-out stays the per-conversation toggle). The listener
		// resolved during the await above was stored AFTER closeStream() had
		// nulled this.unlisten — unregister it here instead of leaking it.
		if (this.streaming?.channel !== channel) {
			this.unlisten?.();
			this.unlisten = null;
			return 'cancelled';
		}
		try {
			// Failed turns keep their partial text / error message in the
			// slot; those fragments must not become part of the permanent
			// summary (review finding). Superseded messages stay out too —
			// the summary summarizes what the model actually saw (an older
			// summary is in-context and carries its facts forward).
			const history: ChatMessage[] = conv.messages
				.filter((m) => !m.failed && !m.superseded)
				.map((m) => ({ role: m.role, content: m.content }));
			const allOff =
				!rules.enabled.global && !rules.enabled.project && !rules.enabled.provider;
			await chatStream(
				channel,
				{ ...provider, model },
				[...history, { role: 'user', content: COMPACTION_INSTRUCTION }],
				allOff ? null : { project_root: ui.workspacePath, enabled: rules.enabled }
			);
			// Stop may have landed while the invoke was in flight: the
			// backend task is spawned by now, so a second cancel actually
			// reaches it — the pre-invoke guard cannot cover this window
			// (review finding).
			if (this.streaming?.channel !== channel) {
				void chatCancel(channel).catch(() => undefined);
			}
		} catch (err) {
			// Someone else closed the stream while the invoke was in flight:
			// either Stop claimed this compaction (the deferred carries
			// `true`) or a late done/failed event finalized it (`false`).
			// Await the claimed outcome instead of guessing — returning
			// 'cancelled' blindly would swallow a compaction that actually
			// succeeded (review finding, round 6).
			if (this.streaming?.channel !== channel) {
				const cancelledLate = await finished;
				if (compacted) return 'success';
				return cancelledLate ? 'cancelled' : 'failed';
			}
			// Invoke-level failure before streaming (e.g. governor rejection):
			// no task was spawned, so no `failed` event can ever arrive — the
			// deferred promise must be resolved here, or `await finished`
			// below hangs send() forever (security-review finding, 2026-12-06).
			this.closeStream();
			this.compactResolve = null;
			this.error = `${t('chat.compactFailed')}: ${String(err)}`;
			finalize(false);
		}
		const cancelled = await finished;
		if (compacted) return 'success';
		if (cancelled) {
			// Stop landed while the summary was streaming: no re-fire anchor —
			// the history is unchanged and still near the limit, so the next
			// send re-triggers compaction.
			return 'cancelled';
		}
		// Anchor the re-fire guard on failed/empty attempts too: a
		// persistently failing compaction must not re-run on every single
		// turn — the runaway the margin guard exists to prevent (review
		// finding).
		this.anchorCompactAttempt(conv);
		return 'failed';
	}

	/** Anchors the re-fire guard on a compaction attempt that did NOT
	 *  replace the history: the next automatic compaction only fires once
	 *  the (unchanged) history has grown by the margin again. The anchor
	 *  uses the SAME estimator as the guard (baseline-anchored) — storing a
	 *  raw chars/4 value would sit systematically below the calibrated
	 *  estimate and let the guard re-fire on every turn (review finding). */
	private anchorCompactAttempt(conv: Conversation): void {
		conv.lastCompactTokens = this.estimateTokensOf(conv);
		// Refresh updatedAt BEFORE persisting: persistConversations truncates
		// to MAX_CONVERSATIONS ordered by updatedAt — with more conversations
		// than the cap, a stale (oldest) anchor could slice off the very
		// conversation a send is running in, and send()'s liveness guard would
		// then drop the user's message silently (review finding). The anchor
		// IS activity on this conversation.
		conv.updatedAt = Date.now();
		this.persistConversations();
	}

	/** Applies a successful compaction: the summary becomes a distinct bubble
	 *  at the keep boundary, the most recent turns under COMPACT_KEEP_RATIO of
	 *  `window` stay raw, and everything older is marked superseded — kept in
	 *  the conversation for the user (dimmed, never sent to the model) instead
	 *  of deleted (user decision 2026-12-07). Returns true when the model
	 *  context was replaced (false on an empty summary — the history is kept
	 *  rather than lost). */
	private applyCompact(conv: Conversation, summary: string, window: number): boolean {
		let trimmed = summary.trim();
		if (!trimmed) {
			// Empty summary: keep the history rather than lose it, and say so.
			this.error = t('chat.compactEmpty');
			return false;
		}
		// Cap the summary so summary + kept tail stay under the trigger ratio
		// (0.5 + 0.25 < 0.8): one compaction then always frees enough space,
		// instead of an overlong summary re-firing compaction every turn
		// (review finding). Cut at a paragraph boundary, marker included.
		const maxSummaryChars = Math.floor(window * COMPACT_SUMMARY_MAX_RATIO * CHARS_PER_TOKEN);
		if (maxSummaryChars > 0 && trimmed.length > maxSummaryChars) {
			const cut = trimmed.slice(0, maxSummaryChars);
			const boundary = Math.max(cut.lastIndexOf('\n\n'), cut.lastIndexOf('\n'));
			trimmed = (boundary > 0 ? cut.slice(0, boundary + 1) : cut) + ' […]';
		}
		const keepBudgetChars = Math.floor(window * COMPACT_KEEP_RATIO * CHARS_PER_TOKEN);
		let kept = 0;
		let keepFrom = conv.messages.length;
		for (let i = conv.messages.length - 1; i >= 0; i--) {
			const m = conv.messages[i];
			// Superseded messages are already out of the model context: they
			// must not count toward the keep budget nor join the kept tail
			// (they stay in the array for the user, marked).
			if (m.superseded) continue;
			const len = m.content.length;
			// Always keep at least the newest message, even over budget.
			if (kept + len > keepBudgetChars && i < conv.messages.length - 1) break;
			kept += len;
			keepFrom = i;
		}
		if (keepFrom === 0) {
			// Defensive net, not a live path: unreachable while the invariants
			// hold — compactDue() rejects single-message histories and
			// compact()'s pre-check rejects a history that already fits the keep
			// budget, so the keep loop always breaks before index 0. Kept so a
			// future invariant break degrades to a visible error instead of
			// silently prepending a summary that only ADDS context (review
			// finding).
			this.error = t('chat.compactNothingToReplace');
			return false;
		}
		// The replaced messages STAY in the conversation, marked superseded
		// (user decision 2026-12-07: compacted history is kept, fully
		// visible, dimmed) — only the model context shrinks to summary +
		// kept tail. `replaced` counts the messages THIS compaction
		// supersedes (an earlier compacted prefix may already be marked).
		const replaced = conv.messages.slice(0, keepFrom).filter((m) => !m.superseded).length;
		conv.messages = [
			...conv.messages.slice(0, keepFrom).map((m) => ({ ...m, superseded: true })),
			{ role: 'user', content: trimmed, compacted: true },
			...conv.messages.slice(keepFrom)
		];
		// Re-anchor instead of nulling (review finding): the ESTIMATE and the
		// re-fire guard must speak the same units. The trigger compares against
		// a baseline-calibrated estimate that INCLUDES the system/rules section
		// (input_tokens is the whole request), so a raw chars/4 anchor sits
		// systematically below it — whenever the system section exceeds the
		// re-fire margin, compaction would re-run on EVERY turn. The old
		// baseline's system share is derivable: input_tokens (system + messages)
		// minus the messages' chars/4 at anchor time. The synthesized baseline
		// lives until the next turn's reported input_tokens calibrates it
		// again. Without a baseline (first compaction before any calibrated
		// turn) the system share is unknown — the anchor is raw chars/4 and the
		// guard can under-hold on system-heavy windows until that calibration.
		const base = conv.contextBaseline;
		const systemTokens =
			base != null ? Math.max(0, base.tokens - Math.round(base.chars / CHARS_PER_TOKEN)) : 0;
		// Post-compaction estimate, computed from THIS conversation — the user
		// may have switched mid-stream. In-context chars only: the superseded
		// prefix stays in the array but never enters the model context.
		const postChars = inContextChars(conv.messages);
		const postTokens = Math.round(postChars / CHARS_PER_TOKEN);
		conv.lastCompactTokens = postTokens + systemTokens;
		conv.contextBaseline =
			base != null ? { tokens: systemTokens + postTokens, chars: postChars } : null;
		conv.updatedAt = Date.now();
		this.persistConversations();
		// {n} = replaced count; {s}/{en} carry the English/German plural suffix
		// (a locale key that needs neither simply ignores the replaces).
		// Transient success note (kind 'ok'): renders in the success colour and
		// auto-clears, so a completed compaction never reads as a persistent
		// error in the status bar (review finding).
		ui.setStatus(
			t('chat.compactedStatus')
				.replace('{n}', String(replaced))
				.replace('{s}', replaced === 1 ? '' : 's')
				.replace('{en}', replaced === 1 ? '' : 'en'),
			'ok'
		);
		// Compaction did not free enough space (overlong history, tiny
		// window): say so — the re-fire guard holds off automatic compaction
		// until the history grows again (review finding).
		if (window > 0 && conv.lastCompactTokens >= Math.floor(window * COMPACT_TRIGGER_RATIO)) {
			this.error = t('chat.compactStillNear');
			// Persistent: this compaction did NOT solve the context problem —
			// the warning must survive the turn; the next send's clear retires
			// it (review finding).
			this.errorPersistent = true;
		}
		void this.refreshStatus();
		return true;
	}
}

export const chat = new ChatStore();
export type { ProviderKind };