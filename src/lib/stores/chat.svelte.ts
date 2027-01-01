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
	chatInject,
	chatModes,
	chatQuestionAnswer,
	chatStatus,
	chatStream,
	chatToolDecision,
	commandAccessGet,
	commandAccessSet,
	writeAccessGet,
	writeAccessSet,
	checkpointCreate,
	checkpointDelete,
	checkpointList,
	checkpointRead,
	fileBackupRewind,
	conversationsLoad,
	conversationsSave,
	conversationsSetAside,
	connectSubscription,
	keyDelete,
	keyPresent,
	keySave,
	keyStatus,
	memoryDocExists,
	probeServer,
	probeSlotUsage,
	providerModels,
	resolveContextWindow,
	vaultLock,
	vaultUnlock,
	type Attachment,
	type ChatEvent,
	type ChatMessage,
	type ChatStatus,
	type CheckpointInfo,
	type FileChange,
	type FileDiff,
	type KeyStatus,
	type ProbeInfo,
	type ProviderConfig,
	type QuestionOption,
	type ProviderKind,
	type SkillsReport,
	type SlotUsage,
	type Usage
} from '../ipc';
import { findSuggestions, stripSuggestion } from '../suggestion';
import { calibrationTokens, noToolsFlag, turnEstimate } from '../turn-fidelity';
import { canEditAt, regenerateFrom, turnsAfter } from '../regenerate';
import { settledPlan, type PlanStep } from '../plan';
import { freshChats } from '../backup';
import { filesToRewind } from '../rewind-files';
import { markSaved, pendingWrites, type Saved, type StoredForm } from '../conversation-store';
import { interruptedNote } from '../interrupted';
import { clearInjected, injectedIndex, takeForSendNow, type QueuedMsg } from '../queue';
import { droppedNames, freshNames } from '../attach-notice';
import { stoppedStreams } from '../orphans';
import { MAX_TEXT_BYTES, isImageMime, visionSupported } from '../attachments';
import {
	CHARS_PER_TOKEN,
	inContextChars,
	keepFromIndex,
	messageInContextChars,
	safeToResumeWithoutCompact
} from '../compaction';
import { t } from '../i18n';
import { notifyAway } from '../notify';
import { agents } from './agents.svelte';
import { rules } from './rules.svelte';
import { settings } from './settings.svelte';
import { ui } from './ui.svelte';
import { workspaces } from './workspaces.svelte';
// Circular with the tools store (it imports chat for "Use"); only the
// runtime call in send() touches it, so both modules can initialise in any
// order.
import { tools } from './tools.svelte';

/** Persisted provider record (identical shape to the Rust ProviderConfig). */
export type Provider = ProviderConfig;

/** Claude family the strip offers on Anthropic providers. */
export const CLAUDE_FAMILY_MODELS = [
	'claude-opus-5-5',
	'claude-sonnet-5-5',
	'claude-fable-5-1',
	'claude-haiku-5-5'
];

/** Models a provider offers for the per-conversation model picker. The
 *  API-provided list wins; the settings model is NOT appended (it would
 *  appear twice). Only providers with no list at all fall back to it. */
export function providerModelsList(p: Provider): string[] {
	if (p.api_models?.length) return p.api_models;
	if (p.extra_models?.length) return p.extra_models;
	return [p.model];
}

/** The `/token` character class, spelled once: the picker's tail match, the
 *  insertion, and the send-time extractor all derive from it. */
const SKILL_TOKEN_CLASS = '[A-Za-z0-9_-]';

/** The trailing `/token` grammar the composer's picker follows; group 2 is
 *  the typed token. */
export const SKILL_TOKEN_TAIL = new RegExp(
	`(^|\\s)\\/(${SKILL_TOKEN_CLASS}*)$`
);

/** Replaces the composer's trailing `/token` with `/name ` (the inserted
 *  form Rust resolves). */
export function insertSkillToken(text: string, name: string): string {
	return text.replace(new RegExp(`\\/${SKILL_TOKEN_CLASS}*$`), `/${name} `);
}

/** Extracts the `/name` skill tokens from user text: whitespace-delimited
 *  tokens starting with a slash, lower-cased and deduplicated. Callers
 *  intersect the result with the loadable slugs (when known) before sending:
 *  a pasted path (`/etc`, `/usr`) must not ride along as an invocation. */
export function extractSkillNames(text: string): string[] {
	const pattern = new RegExp(`(?:^|\\s)\\/(${SKILL_TOKEN_CLASS}+)`, 'g');
	const names: string[] = [];
	for (const m of text.matchAll(pattern)) {
		const name = m[1].toLowerCase();
		if (!names.includes(name)) names.push(name);
	}
	return names;
}

/** One message in a conversation. */
export interface ChatMsg {
	role: 'user' | 'assistant' | 'system';
	content: string;
	/** Set when the turn failed or was cancelled mid-stream. */
	failed?: string;
	/** The turn was stopped by "Send now": the message that follows says so
	 *  by itself, the transcript does not mark the stop. */
	sentOver?: boolean;
	/** Model that produced an assistant turn — the bubble identifies itself. */
	model?: string;
	/** Provider id that produced an assistant turn — the avatar icon follows
	 *  the provider of THIS answer, not the conversation's current one. */
	provider?: string;
	/** Auto-compaction artifact: a model-written summary that replaced older
	 *  messages. Rendered as a distinct "compacted context" bubble. */
	compacted?: boolean;
	/** Replaced by a summary: stays visible in the conversation (dimmed) but
	 *  is NEVER sent to the model — every history/estimate/keep-budget site
	 *  filters these out. */
	superseded?: boolean;
	/** Workspace file tool runs this turn produced (shown as a log line per
	 *  call: name, target path, outcome). */
	tools?: ToolActivity[];
	/** How long the turn ran, from send to its end (work statistics); absent
	 *  on older messages. */
	workMs?: number;
	/** The turn ended with ZERO tool calls while tools were available
	 *  (fabrication guard, user report 2026-12-13): the bubble carries a
	 *  subtle "no tool use" mark, so a narrated-but-never-run task is
	 *  visible at a glance. Stamped at turn end; legacy messages lack it. */
	noTools?: boolean;
	/** Ordered transcript segments (prose blocks, tool rows, mid-turn user
	 *  lines) for turns that had tool activity: the flat lines render outside
	 *  the bubble, the trailing prose block becomes the bubble's final report.
	 *  Absent on legacy messages and tool-less turns. */
	segs?: MsgSeg[];
	/** The step list the model kept for this turn (update_plan). */
	plan?: PlanStep[];
	/** A mid-turn user message: typed while a turn ran and injected into it.
	 *  It rides in the history as a real user message but renders as a flat
	 *  line inside the turn transcript, not as its own bubble. */
	midTurn?: boolean;
	/** The reply the model proposes for the user; the composer offers it. */
	suggestion?: string;
	/** All replies the answer proposed, when it proposed more than one. */
	suggestions?: string[];
	/** Phase 1g: images / PDFs / text files attached to this turn (user
	 *  messages). `data` is absent on a placeholder chip (payload not stored
	 *  this session) — those are never sent, and a send that meets one says so
	 *  instead of dropping it silently. */
	attachments?: Attachment[];
}

/** Grows the live draft, starting a new one when the source changes. A new
 *  draft's clock starts at `since`, the last event before it: the wait line
 *  counted from there, so the one live line runs on instead of restarting
 *  at 0:00 when the model starts thinking (user ask 2026-12-19). */
function pushDraft(
	state: ChatStream,
	key: string,
	name: string | null,
	text: string,
	since: number
): void {
	if (state.draft?.key === key) state.draft.text += text;
	else state.draft = { key, name, text, startedAt: since };
}

/** Append streamed text to the trailing prose segment, starting a new one
 *  after a tool row so prose blocks stay separate in the live bubble. */
function appendProseSeg(state: ChatStream, text: string): void {
	const last = state.segments[state.segments.length - 1];
	if (last && last.kind === 'prose') last.text += text;
	// The arrival time labels the prose block in the flat transcript; it is
	// set once per block, not per delta.
	else state.segments.push({ kind: 'prose', text, at: Date.now() });
}

/** One workspace file tool run inside a turn. */
export interface ToolActivity {
	name: string;
	/** Raw JSON arguments as the model sent them. */
	arguments: string;
	/** Undefined while the tool is still running. */
	ok?: boolean;
	detail?: string;
	/** True when the tool loop ended before this call ran (round limit /
	 *  tools off): rendered as "not run", never as a failure. */
	unrun?: boolean;
	/** Wall-clock ms when the call arrived: the live view labels each row
	 *  with it so progress pacing stays readable (user ask 2026-12-10). */
	at?: number;
	/** ask_user only: what the user answered. */
	answer?: string;
	/** Set when the call wrote a file. */
	change?: FileChange;
	/** Work statistics (user ask 2026-12-19), absent on older calls: ms the
	 *  model spent writing this call's arguments, ms it ran, and ms an
	 *  approval card or question waited for the user (not part of runMs). */
	genMs?: number;
	runMs?: number;
	waitMs?: number;
}

/** One live-turn segment: prose blocks, tool rows and mid-turn user lines in
 *  call order, so a running turn reads as alternating paragraphs, tool lines
 *  and the lines the user typed into it. */
export type StreamSeg =
	| { kind: 'prose'; text: string; at?: number }
	| { kind: 'tool'; tool: ToolActivity }
	| { kind: 'user'; text: string };

/** One persisted transcript segment of an assistant turn: prose blocks
 *  (with their arrival time), tool rows (index into the message's tools
 *  array) and mid-turn user lines. Absent on legacy messages, which render
 *  as one full-text bubble. */
export type MsgSeg =
	| { kind: 'p'; text: string; at?: number }
	| { kind: 't'; index: number }
	| { kind: 'u'; text: string };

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
	/** Per-conversation auto-compaction opt-out (absent = on). */
	autoCompact?: boolean;
	/** Per-conversation web-tools toggle (Phase 1d; absent = on). Only
	 *  narrows: the global Settings opt-out wins over this flag. */
	webTools?: boolean;
	/** Per-conversation command-tools toggle (Phase 1f; absent = on). Only
	 *  narrows: the global Settings opt-out wins, and a workspace must be
	 *  open (the command's cwd IS the workspace root). */
	execTools?: boolean;
	/** Per-conversation approval mode (absent = ask every time): true skips
	 *  the approval card for write_file in this conversation. Unlike the
	 *  toggles above this OPTS IN to less guarding, so the default is the
	 *  guarded one. */
	autoApprove?: boolean;
	/** Per-conversation command mode (absent = manual): true lets the
	 *  command guard's safe verdicts run without a card; manual asks before
	 *  every command. Also opt-in. */
	commandAuto?: boolean;
	/** Plan mode: turns only look and ask, and answer with a plan. */
	planMode?: boolean;
	/** Confined commands: they read and write nothing, held to it by the
	 *  operating system. Takes effect with the next message. Never together
	 *  with commandAuto. */
	commandConfined?: boolean;
	/** Project folder this conversation belongs to (Phase 4a); absent =
	 *  legacy/global chat. The send path runs turns against the
	 *  conversation's workspace, and the Projects page counts these. */
	workspace?: string;
	/** Calibration anchor for the token estimate: the backend-reported
	 *  `input_tokens` of the turn whose history was `chars` long. The delta
	 *  since then is estimated chars/4. Reset on compaction (new history). */
	contextBaseline?: { tokens: number; chars: number } | null;
	/** Estimated tokens right after the last compaction attempt; the re-fire
	 *  guard needs it so a summary that freed little space does not make every
	 *  subsequent turn pay for another compaction turn. */
	lastCompactTokens?: number | null;
}

/** The per-chat toggles as they apply before any conversation exists
 *  (and as the seed for conversations created from here on). */
interface NewChatPrefs {
	autoCompact: boolean;
	webTools: boolean;
	execTools: boolean;
	autoApprove: boolean;
	commandAuto: boolean;
}

const PROVIDERS_KEY = 'ai-studio.providers';
/** Provider records the loader rejected as incomplete. Quarantined instead of
 *  dropped: a load-time drop followed by any persist made the loss permanent. */
const PROVIDER_QUARANTINE_KEY = 'ai-studio.providers.quarantine';
/** Last provider picked in the status strip (persisted across opens). */
const SELECTED_PROVIDER_KEY = 'ai-studio.chat.selectedProvider';
/** Fallback provider for a new chat / first open when nothing was picked. */
const DEFAULT_PROVIDER_KEY = 'ai-studio.chat.defaultProvider';
/** Last open conversation — the chat reopens where it was left. */
const ACTIVE_CONVERSATION_KEY = 'ai-studio.chat.activeConversation';
const CONVERSATIONS_KEY = 'ai-studio.conversations';
/** Per-chat toggles as set BEFORE any conversation exists (the composer shows
 *  them from the first open): new conversations seed from these. */
const NEW_CHAT_PREFS_KEY = 'ai-studio.chat.newChatPrefs';
/** Auto-compaction trigger: at this fraction of the context window the
 *  history is summarized — early enough that the next turn always fits.
 *  Deliberately BELOW the backend mid-turn pause threshold (0.85,
 *  CONTEXT_PAUSE_PER_MILLE in runner.rs): the compaction turn carries the
 *  near-limit history, and the old 0.8/0.8 collision meant the backend
 *  paused the very turn that was supposed to free space (livelock). */
const COMPACT_TRIGGER_RATIO = 0.7;
/** After compaction, this fraction of the window (in chars/4) stays as raw
 *  recent turns; everything older lives on only through the summary. */
const COMPACT_KEEP_RATIO = 0.25;
/** Summary size cap: summary + kept tail must stay under the trigger ratio
 *  (0.4 + 0.25 < 0.7) so one compaction always frees space; an overlong
 *  summary is cut at a paragraph boundary. */
const COMPACT_SUMMARY_MAX_RATIO = 0.4;
/** Re-fire margin: after a compaction, the estimate must exceed the
 *  post-compaction value by this fraction of the window before the next
 *  automatic compaction may fire. */
const COMPACT_RE_FIRE_MARGIN_RATIO = 0.1;
/** Mirrors the backend pause level (CONTEXT_PAUSE_PER_MILLE = 850 in
 *  runner.rs): an estimate at or above this share of the window pauses the
 *  next turn BEFORE any model call. Compaction that still leaves the estimate
 *  here cannot free the resumed turn — the pause→compact→resume path stops
 *  instead of cycling forever when the system/rules section alone eats the
 *  window (Phase 3a caps that). */
const CONTEXT_PAUSE_RATIO = 0.85;
/** Context-window sanity bounds (tokens) — ONE source for the frontend so the
 *  form can never accept a window the loader drops. Mirrors Rust's
 *  MIN/MAX_CONTEXT_WINDOW in commands/context.rs: bound changes go in both. */
export const MIN_CONTEXT_WINDOW = 1024;
export const MAX_CONTEXT_WINDOW = 100_000_000;
/** Conservative fallback window (tokens) for a provider whose real window
 *  cannot be resolved (self-hosted server the probe never reached). A null
 *  window disarms BOTH overflow guards and lets the history grow past the
 *  server's real limit — the context-overflow hallucination. A floor keeps
 *  compaction active instead; conservative on purpose (firing early is safe,
 *  firing past the real limit is not). Replaced as soon as a probe lands. */
export const FALLBACK_CONTEXT_WINDOW = 32_768;
/** Real-time `/slots` probe cache TTL (Phase 1c): pool occupancy moves on
 *  the order of seconds and other apps share the server, so the measurement
 *  must be fresh around send time — but refreshStatus fires on every
 *  provider/model/conversation switch and record edit (send() awaits the
 *  in-flight one), so repeated calls inside the TTL reuse the cached
 *  measurement instead of hammering the server. Failures cache too (a dead
 *  endpoint is not retried on every refresh). */
const SLOT_USAGE_TTL_MS = 10_000;
/** Bound on how long a status refresh waits for the live /slots probe
 *  (Phase 1c): send() awaits the in-flight refresh, so a server that
 *  black-holes connections must not hold a send for the probe's full
 *  request timeout. A timed-out probe keeps running in the background and
 *  fills the cache for the next refresh; this refresh just gets "no
 *  measurement" (the window keeps its static posture). */
const SLOT_USAGE_WAIT_MS = 1_500;
/** Compaction buffer (tokens) subtracted from the pool share in the
 *  slot-aware window formula (Phase 1d): headroom for the compaction turn
 *  itself and generation overshoot, so the trigger never sits exactly at the
 *  real limit. */
const COMPACT_BUFFER_TOKENS = 8_192;
/** Manual slot-count ceiling — mirrors Rust's MAX_SLOTS (commands/context.rs):
 *  above u32::MAX or fractional, serde's Option<u32> fails on every command
 *  carrying the record. Out-of-range becomes "unset" at save and at load. */
export const MAX_SLOTS_TOTAL = 1024;
/** The attachments of a message that can actually ride the wire: only those
 *  with a payload. Placeholder chips (no `data`) are never sent. */
function sendableAttachments(m: ChatMsg): Attachment[] | undefined {
	if (!m.attachments) return undefined;
	const atts = m.attachments.filter((a) => !!a.data);
	return atts.length ? atts : undefined;
}
/** The attachments of a message that can ride the wire for the CURRENT
 *  provider: sendable ones minus any the provider/model cannot accept (images
 *  on a text-only model, PDFs on a non-Anthropic one). Rust only gates the
 *  turn being sent, so a stale history attachment must never reach a wire that
 *  would reject it — or 500 on it (an image to a text-only server). Stripping
 *  here keeps a provider/model switch from dead-ending the conversation; the
 *  store keeps the payloads, so they ride again when a capable model is
 *  reselected (Phase 1g). */
function wireAttachments(
	m: ChatMsg,
	provider: Provider,
	model: string
): Attachment[] | undefined {
	const atts = sendableAttachments(m);
	if (!atts) return undefined;
	const vision = visionSupported(provider.kind, model, provider.vision_override);
	// Every other file reaches every provider: Rust renders it as text or a
	// note where the provider cannot read it natively.
	const kept = atts.filter((a) => a.kind !== 'image' || vision);
	return kept.length ? kept : undefined;
}
/** Names of a message's payload-less placeholder chips — surfaced at send time
 *  so a dropped attachment is never silent (Phase 1g). */
function placeholderNames(m: ChatMsg): string[] {
	if (!m.attachments) return [];
	return m.attachments.filter((a) => !a.data).map((a) => a.name);
}
/** Whether an attachment's payload is safe to persist inline: images (already
 *  downscaled to a thumbnail) and text/json ride along; binary payloads (PDFs,
 *  up to 2 MiB each) would blow the localStorage quota and become name+size
 *  placeholder chips on disk instead (Phase 1g). */
function persistableAttachment(a: Attachment): boolean {
	return (
		isImageMime(a.mime) ||
		((a.mime.startsWith('text/') || a.mime === 'application/json') && a.size <= MAX_TEXT_BYTES)
	);
}
/** The serialization view of the conversations: binary attachment payloads
 *  stripped for storage. Builds fresh objects — the live `$state` (and its
 *  session payloads) is never mutated (Phase 1g).
 *
 *  `stripImages` is the quota-overflow fallback: it ALSO drops image payloads
 *  (to name+size chips, the same path PDFs take) so a screenshot-heavy history
 *  keeps saving instead of failing the quota forever. Text/json stay inline —
 *  they are small (Phase 1g). */
function toPersistedConversations(
	conversations: Conversation[],
	stripImages = false
): Conversation[] {
	return conversations.map((c) => ({
		...c,
		messages: c.messages.map((m) => {
			if (!m.attachments) return m;
			let changed = false;
			const attachments = m.attachments.map((a) => {
				const drop =
					a.data !== undefined &&
					(!persistableAttachment(a) || (stripImages && isImageMime(a.mime)));
				if (drop) {
					changed = true;
					return { ...a, data: undefined };
				}
				return a;
			});
			return changed ? { ...m, attachments } : m;
		})
	}));
}

/** `failed` marker of a turn the app was closed on. */
const TURN_INTERRUPTED = 'interrupted';
/** How often a running turn's progress is written to storage. */
const LIVE_SAVE_MS = 5000;

/** The last answer of a conversation that was left without any content: the
 *  app ended mid-turn before anything was saved. Marked so it does not read
 *  as an empty reply. Only valid at load, when nothing streams yet. */
function markInterrupted(c: Conversation): Conversation {
	const last = c.messages[c.messages.length - 1];
	if (last?.role !== 'assistant' || last.content || last.failed || last.tools?.length) return c;
	return { ...c, messages: [...c.messages.slice(0, -1), { ...last, failed: TURN_INTERRUPTED }] };
}

/** The compaction turn's instruction. English on purpose: it is model-
 *  agnostic infrastructure, not user content, and every backend handles it. */
const COMPACTION_INSTRUCTION = [
	'This conversation has grown close to the model\'s context limit.',
	'Summarize everything so far so the conversation can continue:',
	'preserve decisions, facts, file paths, code state, user preferences and',
	'open tasks; drop greetings and filler. Output only the summary, no preface.'
].join(' ');

/** The auto-resume turn after a context pause: continues the task where the
 *  pause stopped it, so long work does not wait for a manual "continue".
 *  Truthful both when the history was compacted and when the pause pressure
 *  was the paused turn's own tool traffic and no compaction was needed. */
const AUTO_RESUME_TEXT =
	'(system note: the previous turn was interrupted by the automatic context check and the conversation history is at a safe size. Continue the task exactly where it stopped — re-check your last step and keep working until the task is complete.)';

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
		// A non-string `instructions` would break every turn at the Rust
		// Option<String> boundary and crash the edit form.
		(p.instructions === undefined || typeof p.instructions === 'string') &&
		// context_window is deliberately NOT shape-checked here —
		// sanitizeBounded() normalizes every corrupt shape to null at load.
		// The probe stamp is a plain string; a corrupt one would mismatch
		// every model and silently disable the cached window.
		(p.context_window_model === undefined ||
			p.context_window_model === null ||
			typeof p.context_window_model === 'string')
	);
}

/** Maps a persisted numeric field onto the range Rust accepts: fractional
 *  values floor, out-of-range / NaN / non-number become null ("unset"), so
 *  one malformed field never drops the whole provider record. One helper for
 *  both fields so their bounds can never drift apart. */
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

/** context_window onto MIN..MAX_CONTEXT_WINDOW; the badge and the trigger
 *  must agree. */
function sanitizeContextWindow(p: Provider): Provider {
	return sanitizeBounded(p, 'context_window', MIN_CONTEXT_WINDOW, MAX_CONTEXT_WINDOW);
}

/** slots_total onto 1..MAX_SLOTS_TOTAL (≤0 is "unset" = unlimited; the form's
 *  min matches this floor). */
function sanitizeSlots(p: Provider): Provider {
	return sanitizeBounded(p, 'slots_total', 1, MAX_SLOTS_TOTAL);
}

/** Maps corrupted persisted compaction fields onto sane values: a corrupted
 *  contextBaseline (e.g. a string token count) would poison the estimate to
 *  NaN and silently disable auto-compaction. */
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
	// over one corrupt element would destroy the whole history. filter keeps
	// the survivors' identities, so an equal length means nothing was removed.
	// Attachments (Phase 1g) are sanitized the same way: a corrupt entry is
	// dropped, the message survives, and the message object is only replaced
	// when one of its attachments actually needed repair (identity preserved
	// otherwise, so a clean conversation is never needlessly re-persisted).
	let attachmentsRepaired = false;
	const messages = c.messages.filter(isWellFormedMessage).map((m) => {
		if (attachmentsWellFormed(m.attachments)) return m;
		attachmentsRepaired = true;
		return { ...m, attachments: sanitizeAttachments(m.attachments) };
	});
	// Keep the SAME object when nothing needed repair: init() compares
	// identities to detect whether storage held corrupt values, so the repair
	// is persisted once instead of leaving storage corrupt until the next
	// unrelated save.
	const baseUnchanged =
		contextBaseline === null
			? b === undefined || b === null
			: b != null && contextBaseline.tokens === b.tokens && contextBaseline.chars === b.chars;
	if (
		messages.length === c.messages.length &&
		!attachmentsRepaired &&
		baseUnchanged &&
		lastCompactTokens === (last ?? null) &&
		autoCompact === (c.autoCompact ?? true)
	) {
		return c;
	}
	return { ...c, messages, contextBaseline, lastCompactTokens, autoCompact };
}

/** True when an attachment field needs no repair: absent, or an array whose
 *  every entry has the shape the send/render paths deref (Phase 1g). */
function attachmentsWellFormed(v: unknown): boolean {
	if (v === undefined) return true;
	if (!Array.isArray(v)) return false;
	return v.every(attachmentWellFormed);
}

function attachmentWellFormed(a: unknown): boolean {
	if (a == null || typeof a !== 'object') return false;
	const att = a as Attachment;
	return (
		(att.kind === 'image' || att.kind === 'file') &&
		typeof att.name === 'string' &&
		typeof att.mime === 'string' &&
		typeof att.size === 'number' &&
		Number.isFinite(att.size) &&
		(att.data === undefined || typeof att.data === 'string') &&
		(att.thumb === undefined || typeof att.thumb === 'string')
	);
}

/** Drops the corrupt entries, keeps the valid ones (Phase 1g). Returns
 *  undefined when nothing survives, so the message carries no attachment list
 *  rather than an empty one. */
function sanitizeAttachments(v: unknown): Attachment[] | undefined {
	if (!Array.isArray(v)) return undefined;
	const out = v.filter(attachmentWellFormed) as Attachment[];
	return out.length ? out : undefined;
}

function isConversation(v: unknown): v is Conversation {
	const c = v as Conversation;
	// Only the record's shape is checked here: a malformed MESSAGE element is
	// salvaged field-by-field by sanitizeConversation — dropping the record
	// would destroy the rest of the history.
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

/** The per-chat toggle defaults: each field must be a real boolean, anything
 *  else falls back to "on" (the documented default of every toggle). */
function loadNewChatPrefs(): NewChatPrefs {
	const prefs: NewChatPrefs = { autoCompact: true, webTools: true, execTools: true, autoApprove: false, commandAuto: false };
	if (!browser) return prefs;
	try {
		const raw: unknown = JSON.parse(localStorage.getItem(NEW_CHAT_PREFS_KEY) ?? 'null');
		if (raw && typeof raw === 'object') {
			const r = raw as Record<string, unknown>;
			for (const k of ['autoCompact', 'webTools', 'execTools', 'autoApprove', 'commandAuto'] as const) {
				if (typeof r[k] === 'boolean') prefs[k] = r[k] as boolean;
			}
		}
	} catch {
		// Corrupt prefs are not worth a warning: the defaults are the safe pick.
	}
	return prefs;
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

/** One running turn (4c): one entry per conversation in `ChatStore.streams`.
 *  `mode: 'compact'` marks the auto-compaction turn (assistantIndex -1: it
 *  writes no chat bubble). */
export interface ChatStream {
	channel: string;
	conversationId: string;
	assistantIndex: number;
	text: string;
	providerId: string;
	mode: 'turn' | 'compact';
	/** Chars of the history sent this turn — the calibration anchor for
	 *  the token estimate once the backend reports input_tokens. */
	historyChars: number;
	/** Workspace tool runs so far this turn (live log in the bubble). */
	tools: ToolActivity[];
	/** Ordered live-bubble segments (prose blocks and tool rows); the tools
	 *  array holds the same tool objects, so results update both. */
	segments: StreamSeg[];
	/** The model's step list for this turn, once it sent one. */
	plan?: PlanStep[];
	/** What the model is producing right now but has not finished: a tool
	 *  call's JSON arguments (`name` set) or reasoning text (`name` null). */
	draft?: { key: string; name: string | null; text: string; startedAt: number };
	/** Wall-clock ms of the last backend event: the status line counts how
	 *  long the model has been silent from this. */
	lastEventAt: number;
	/** When the turn started: its length goes into the work statistics. */
	startedAt: number;
	/** Set while an approval card or question waits for the user. */
	waitSince?: number;
	/** Context fill the backend reported last. */
	contextTokens?: number;
	/** The backend's FIRST ANCHORED ContextSize estimate of this turn — the
	 *  growth reference for the blended strip value (see turnEstimate). The
	 *  raw chars/4 guess of round 1 never becomes the reference. */
	est0?: number | null;
	/** The conversation's calibrated estimate at turn start — the base of
	 *  the blended strip value. Unset on channels that do not blend
	 *  (compaction summary turns): the raw streamed value then shows. */
	estBase?: number | null;
	/** Round-limit auto-continue notice: seconds until the loop resumes by
	 *  itself. Cleared when the first tool result of the new segment lands. */
	autoContinueSecs?: number;
	/** A write_file / run_command approval waiting for the user (Phase 1f
	 *  / 3a). The turn is parked in Rust until chatToolDecision delivers
	 *  the answer; `class`+`target` drive the card's label. */
	approval?: {
		id: string;
		class: 'write' | 'command' | 'browse' | 'tool';
		target: string;
		argv: string[];
		cwd: string;
		always: boolean;
		forFolder: boolean;
		grantKind: string | null;
		grantTarget: string | null;
		diff: FileDiff | null;
		sensitive: boolean;
		/** Asks in every mode: a switch to auto does not answer it. */
		held: boolean;
	};
	/** A decision question (ask_user) waiting for the user: the turn is
	 *  parked in Rust until chatQuestionAnswer delivers the chosen option
	 *  or free text, which goes back to the model as the tool result. */
	question?: {
		id: string;
		/** Short header topic; absent falls back to a generic label. */
		title?: string | null;
		question: string;
		options: QuestionOption[];
	};
}

class ChatStore {
	providers = $state<Provider[]>([]);
	conversations = $state<Conversation[]>([]);
	activeId = $state<string | null>(null);
	/** Open chat tabs (conversation ids, open order). A project keeps several
	 *  chats open side by side; the set is per-project session state and is
	 *  restored with it. Transient while no project is open. */
	chatTabs = $state<string[]>([]);
	/** Project the conversation memory was last applied for (4a): the
	 *  effect that applies it re-fires on unrelated changes, and the guard
	 *  keeps a manual conversation switch from being undone. */
	private lastProjectPath: string | null = null;

	/** Per-conversation stream state (4c): one entry per running turn, keyed
	 *  by conversation id, so several tabs can stream side by side. */
	streams = $state<Record<string, ChatStream>>({});

	/** A send is in flight but has not claimed a stream yet (the status await
	 *  and a possible compaction run before the claim). The guard rejects a
	 *  second send FOR THE SAME CONVERSATION during that window: a race would
	 *  overwrite the stream state and leave the first turn's assistant slot
	 *  empty forever. Released by send()'s finally on every exit path. */
	private sendingIds = $state<Record<string, boolean>>({});

	/** Stop pressed while a send is in its PRE-stream phase (before the stream
	 *  is claimed and before any chat_cancel handle exists), per conversation:
	 *  send() checks the flag after the await and aborts cleanly. Reset when a
	 *  send claims. */
	private cancelIds = $state<Record<string, boolean>>({});
	/** Conversations whose turn paused on the context trigger (the
	 *  context_paused event); the done handler compacts and auto-resumes. */
	private pausedForCompact = new Set<string>();
	/** Conversations inside compact()'s attempt loop (between summary turns
	 *  there is NO stream and no resolver, so stop() would find nothing to
	 *  cancel): stop() honours this set and arms cancelIds for the retry. */
	private compactingIds = new Set<string>();
	/** Conversations inside autoResumeAfterCompact's pre-compaction awaits
	 *  (window resolution + slot probe — before compact() marks compactingIds
	 *  and before any stream exists): a Stop click there must still cancel the
	 *  pending resume, so stop() honours this set like compactingIds. */
	private resumePendingIds = new Set<string>();

	/** Messages sent while another turn runs, each bound to the conversation
	 *  it was typed in; flushed in order when that turn ends. */
	private queued = $state<QueuedMsg<Attachment>[]>([]);
	/** Placeholder attachments already named in a "not sent" notice. */
	private payloadNoticed = new Set<string>();
	/** Slugs the chat picker currently knows (ChatView keeps them in sync on
	 *  every refresh). Extraction intersects with this, so pasted paths like
	 *  `/etc` only become invocations when they really name a loadable
	 *  document. Empty until the first scan lands. */
	private skillSlugs = $state<string[]>([]);

	/** Syncs the loadable-slug set from a scan report. ChatView's picker
	 *  refresh AND SkillsView's mutations both feed it, so a toggle in the
	 *  library is never invisible to a /name typed seconds later. */
	syncSkillSlugs(report: SkillsReport): void {
		const slugs: string[] = [];
		for (const s of report.skills) if (s.enabled && s.slug) slugs.push(s.slug);
		for (const r of report.refs) if (r.enabled && r.slug) slugs.push(r.slug);
		this.skillSlugs = slugs;
	}

	/** Queue depth for the composer badge: the ACTIVE conversation's queue. */
	get queuedCount(): number {
		return this.queued.filter((q) => q.conversationId === this.activeId).length;
	}

	/** The queued messages of the active conversation, in send order — the
	 *  view renders them as provisional bubbles until the flush sends them. */
	get queuedForActive(): { text: string; attachments: Attachment[] }[] {
		return this.queued
			.filter((q) => q.conversationId === this.activeId)
			.map((q) => ({ text: q.text, attachments: q.attachments }));
	}

	/** The active conversation's running stream, or null. */
	get activeStream(): ChatStream | null {
		return this.activeId !== null ? (this.streams[this.activeId] ?? null) : null;
	}

	/** Running turns across ALL conversations (status strip counter). */
	get runningCount(): number {
		return Object.keys(this.streams).length;
	}

	/** True while THIS conversation has a send in flight in ANY phase. */
	isBusy(id: string | null): boolean {
		return id !== null && (this.streams[id] !== undefined || this.sendingIds[id] === true);
	}

	/** The composer's guard: busy for the ACTIVE conversation. It must see both
	 *  phases of a send: clearing the input before send()'s guard could reject
	 *  would silently lose the message. Both backing fields are `$state` so a
	 *  send that aborts before claiming a stream still re-renders the composer. */
	get busy(): boolean {
		return this.isBusy(this.activeId);
	}

	/** Sends the next queued message of ONE conversation once that conversation
	 *  is idle. Called on a turn's end (its own queue) and whenever the active
	 *  conversation changes (a queue built in a background conversation
	 *  resumes on return). */
	flushQueue(): void {
		this.flushQueueFor(this.activeId);
	}

	flushQueueFor(conversationId: string | null): void {
		if (conversationId === null || this.queued.length === 0) return;
		if (this.isBusy(conversationId)) return;
		const idx = this.queued.findIndex((q) => q.conversationId === conversationId);
		if (idx === -1) return;
		const entry = this.queued[idx];
		// The turn is over: whatever it did not take is handed to nothing now,
		// so a later turn's `injected` event can never retire it.
		this.queued = clearInjected(
			this.queued.filter((_, i) => i !== idx),
			conversationId
		);
		// The queued notice must not linger once the queue actually drains
		// (user report 2026-12-11 — it stayed in the status bar until a
		// manual close). Only clear it when it is still the visible status.
		if (
			!this.queued.some((q) => q.conversationId === conversationId) &&
			ui.statusMessage === t('chat.queuedTitle')
		) {
			ui.setStatus(null);
		}
		// send() takes the target id: a background flush streams in the
		// conversation it was typed in without yanking the view to it.
		void this.send(entry.text, entry.attachments, entry.conversationId);
	}

	/** Resolved context window (tokens) of the active provider+model, or null
	 *  when there is no provider at all. When a provider exists but its real
	 *  window is unknown, this carries FALLBACK_CONTEXT_WINDOW (never null) so
	 *  the compaction trigger stays armed; `windowIsFallback` says so. */
	contextWindow = $state<number | null>(null);

	/** True when `contextWindow` is the conservative FALLBACK, not a resolved
	 *  (probed/override/table) value. Drives the "window unknown" warning in
	 *  the status strip ONLY — the auto-probe's re-probe decision reads the
	 *  RECORD's probe stamps (needsProbe), not this per-active-provider flag,
	 *  which resets on every refresh. */
	private windowIsFallback = $state(false);

	/** Model the resolved contextWindow belongs to. A model switch inside
	 *  send()'s status await could land a window for the NEW model while the
	 *  turn was composed for the old one — send()'s compaction guard requires
	 *  a match. */
	private windowModel: string | null = null;

	/** Provider the resolved contextWindow belongs to: two providers can serve
	 *  the same model name with different real windows, so comparing only the
	 *  model name would compact against the wrong one. The guard requires both
	 *  model and provider to match. */
	private windowProviderId: string | null = null;

	/** TTL cache for the slot-usage probe (Phase 1c), keyed by provider id AND
	 *  base_url: refreshStatus fires on every switch and record edit (send()
	 *  awaits the in-flight one), so without this the server would be queried
	 *  on every turn; the base_url in the key means a repointed provider never
	 *  serves the old server's measurement. Overlapping refreshes share ONE
	 *  in-flight request per key. Failures cache as null for the same TTL — a
	 *  dead endpoint is not retried on every refresh. */
	private slotUsageCache = new Map<string, { at: number; usage: SlotUsage | null }>();
	private slotUsageInflight = new Map<string, Promise<SlotUsage | null>>();

	/** Resolves the deferred a running compaction waits on, per conversation;
	 *  the resolve value carries the outcome (`true` = cancelled by Stop).
	 *  stop() claims it synchronously *before* any await so an old stop cannot
	 *  fire a new compaction's resolver. */
	private compactResolves: Record<string, (cancelled: boolean) => void> = {};

	/** True while `error` describes an ongoing state problem (a failed history
	 *  persist, "context still near the limit after compaction") rather than a
	 *  one-turn failure: such errors survive a successful turn until a later
	 *  send supersedes them. */
	private errorPersistent = false;

	error = $state<string | null>(null);
	keys = $state<KeyStatus | null>(null);
	status = $state<ChatStatus | null>(null);

	/** Set when a key save hit a locked/absent vault; retried after unlock. */
	pendingKey = $state<{ providerId: string; secret: string } | null>(null);

	/** One Tauri listener per running stream, keyed by conversation id. */
	private unlistens: Record<string, UnlistenFn> = {};
	private loaded = false;
	/** The stored history is in `conversations`; saving starts with it. */
	private historyLoaded = false;

	/** Reads persisted state once (called from the view's mount). */
	init(): void {
		if (this.loaded || !browser) return;
		this.loaded = true;
		// A turn stopped from the agents view is aborted in the backend without
		// a closing event on its channel: settle its stream here like the
		// chat's own Stop, or the conversation stays "running" for good.
		$effect.root(() => {
			$effect(() => {
				if (stoppedStreams(agents.tasks, Object.values(this.streams)).length === 0) return;
				// Outside the effect: stop() reads and writes the stream state.
				// Looked up again there, so a stream settled meanwhile is not
				// stopped twice.
				queueMicrotask(() => {
					const ids = stoppedStreams(agents.tasks, Object.values(this.streams));
					for (const id of ids) void this.stop(id);
				});
			});
		});
		// Providers: validate every entry, but quarantine the rejects instead of
		// dropping them — a drop plus any later persist made the loss permanent.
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
		// Claude family offered. Only fills a missing field, never edits.
		let migrated = false;
		for (const p of this.providers) {
			if (p.kind === 'anthropic' && p.extra_models === undefined) {
				p.extra_models = [...CLAUDE_FAMILY_MODELS];
				migrated = true;
			}
		}
		// Persist the sanitized state ONCE: the sanitizers return the SAME object
		// when nothing changed, so this only writes when a value was repaired.
		if (migrated || this.providers.some((p, i) => p !== rawProviders[i])) {
			this.persistProviders();
		}
		// The history reads from disk (async): everything that needs the list
		// (active id, project restore) runs when it lands.
		void this.loadStoredConversations();
		setInterval(() => this.saveLiveTurns(), LIVE_SAVE_MS);
		window.addEventListener('pagehide', () => this.saveLiveTurns());
		// Remembered state: last strip pick and the default — each only when
		// its id still resolves to a record (a stale pick falls through to
		// the chain's next link).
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
		this.newChatPrefs = loadNewChatPrefs();
		void this.refreshKeys();
		void this.refreshStatus();
		// Background auto-probe (Phase 1a): resolve the window of every local
		// provider that has none, so the strip leaves the conservative fallback
		// without a manual Test. Fire-and-forget; each probe caches independently
		// and refreshStatus re-runs when a value lands.
		this.autoProbeAll();
	}

	/** The history is on disk now, so the list arrives one IPC later: the
	 *  conversation-dependent init tail (active id, project restore) runs
	 *  here, once the load has landed. */
	private async loadStoredConversations(): Promise<void> {
		const rawConversations = await this.loadConversations();
		// A chat started while the history was still loading stays: it joins
		// the list instead of being replaced by it.
		const stored = rawConversations.map(sanitizeConversation);
		const known = new Set(stored.map((c) => c.id));
		const early = this.conversations.filter((c) => !known.has(c.id));
		this.conversations = [...early, ...stored];
		this.historyLoaded = true;
		if (early.length > 0 || stored.some((c, i) => c !== rawConversations[i])) {
			void this.persistConversations();
		}
		this.conversations = this.conversations.map(markInterrupted);
		// Remembered state: the last open conversation — only when its id
		// still resolves to a record (a stale id falls through to the newest).
		const storedActive = this.readString(ACTIVE_CONVERSATION_KEY);
		// The chat the user is already in (started during the load) stays open.
		const current = early.find((c) => c.id === this.activeId)?.id;
		this.activeId =
			current ??
			(storedActive && this.conversations.some((c) => c.id === storedActive)
				? storedActive
				: (this.conversations[0]?.id ?? null));
		// 4a: the startup project restore can set the current project before
		// conversations exist (the chat view may not be mounted yet); re-run
		// the apply now that the list is loaded.
		this.lastProjectPath = null;
		this.applyProjectConversation();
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

	private persistNewChatPrefs(): void {
		if (browser) localStorage.setItem(NEW_CHAT_PREFS_KEY, JSON.stringify(this.newChatPrefs));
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

	/** Unreadable chats could not be set aside: saving would destroy them. */
	private keepStored = false;

	/** Parses a stored list document: the entries that are conversations,
	 *  and whether the document was damaged (unparseable, or with rejects). */
	private parseStoredList(raw: string): { good: Conversation[]; damaged: boolean } {
		let entries: unknown[] = [];
		let whole = false;
		try {
			const parsed: unknown = JSON.parse(raw);
			if (Array.isArray(parsed)) {
				entries = parsed;
				whole = true;
			}
		} catch {
			// Damaged: the caller decides what happens to the bytes.
		}
		const good = entries.filter(isConversation);
		return { good, damaged: !whole || good.length < entries.length };
	}

	/** What the disk holds, by conversation: a save writes only the ones
	 *  whose stored form differs. */
	private saved: Saved = new Map();

	private static storedForm(list: Conversation[]): StoredForm[] {
		return list.map((c) => ({ id: c.id, json: JSON.stringify(c) }));
	}

	/** Writes what differs from the disk; throws when the write failed. */
	private async writeStored(list: StoredForm[]): Promise<void> {
		const { order, changed } = pendingWrites(this.saved, list);
		await conversationsSave(order, changed);
		markSaved(this.saved, list);
	}

	/** The stored chats: the disk is the store. The old localStorage copy is
	 *  migrated once, then removed so the webview quota is freed. What cannot
	 *  be read is set aside first, because a save drops what is not in the
	 *  list. */
	private async loadConversations(): Promise<Conversation[]> {
		let raw: string | null = null;
		let unreadable = false;
		let perFile = false;
		try {
			const stored = await conversationsLoad();
			raw = stored.json;
			perFile = !stored.legacy;
			if (stored.set_aside > 0) ui.setStatus(t('chat.unreadable'));
		} catch {
			unreadable = true;
		}
		if (unreadable) {
			// The document could not be READ (not "missing"): its bytes might
			// be the history, so nothing may overwrite them — not even the
			// migration below. The legacy copy, if any, still loads into
			// memory; saving stays off until the document reads again.
			this.keepStored = true;
			this.error = t('chat.unreadableKept');
			this.errorPersistent = true;
			const legacy = this.readLegacyConversations();
			return legacy === null ? [] : this.parseStoredList(legacy).good;
		}
		if (raw !== null) {
			const { good, damaged } = this.parseStoredList(raw);
			if (!damaged) {
				// Each of these has its file already: only changes are written.
				// From the single document of older builds nothing has one yet.
				if (perFile) markSaved(this.saved, ChatStore.storedForm(good));
				return good;
			}
			// Damaged: set the bytes aside so the next save cannot overwrite
			// them, then fall back to the legacy copy when nothing parsed.
			try {
				await conversationsSetAside();
				ui.setStatus(t('chat.unreadable'));
			} catch {
				this.keepStored = true;
				this.error = t('chat.unreadableKept');
				this.errorPersistent = true;
				return [];
			}
			if (good.length) {
				// The readable ones go back at once: until the next change
				// nothing else would write them, and the store would be empty.
				try {
					await this.writeStored(ChatStore.storedForm(good));
				} catch {
					// The next save tries again.
				}
				return good;
			}
		}
		return this.migrateLegacyConversations();
	}

	/** Adds the chats of a backup the history does not hold yet and saves
	 *  them; returns how many came. Null when they could not be saved — the
	 *  list is then as it was. */
	async addFromBackup(raw: string): Promise<number | null> {
		const before = this.conversations;
		const fresh = freshChats(
			before.map((c) => c.id),
			this.parseStoredList(raw).good
		).map(sanitizeConversation);
		if (fresh.length === 0) return 0;
		this.conversations = [...before, ...fresh];
		if (await this.persistConversations()) return fresh.length;
		this.conversations = before;
		return null;
	}

	/** The pre-disk localStorage copy, if one is still there. */
	private readLegacyConversations(): string | null {
		if (!browser) return null;
		return localStorage.getItem(CONVERSATIONS_KEY);
	}

	/** One-time migration: pre-disk builds stored the chats in localStorage,
	 *  whose fixed quota heavy histories exhaust. The copy moves to disk and
	 *  is then removed so the quota is freed; nothing is dropped silently. */
	private async migrateLegacyConversations(): Promise<Conversation[]> {
		const legacy = this.readLegacyConversations();
		if (legacy === null) return [];
		const { good, damaged } = this.parseStoredList(legacy);
		if (damaged) {
			try {
				localStorage.setItem(`${CONVERSATIONS_KEY}.unreadable`, legacy);
				ui.setStatus(t('chat.unreadable'));
			} catch {
				// Quota: the unreadable bytes stay in localStorage, where
				// nothing overwrites them any more.
			}
		}
		try {
			await this.writeStored(ChatStore.storedForm(good));
		} catch (err) {
			// The disk write failed: the legacy copy stays — it is the only
			// copy left — and the next start tries the migration again.
			this.error = `${t('chat.notSaved')}: ${String(err)}`;
			this.errorPersistent = true;
			return good;
		}
		localStorage.removeItem(CONVERSATIONS_KEY);
		return good;
	}

	private liveSavedAt = 0;

	/** Writes the progress of running turns, when there is any since the last
	 *  write: an answer must survive the app closing before it is done. */
	private saveLiveTurns(): void {
		const since = this.liveSavedAt;
		const news = Object.values(this.streams).some(
			(s) => s.mode === 'turn' && s.lastEventAt > since
		);
		if (!news) return;
		this.liveSavedAt = Date.now();
		void this.persistConversations();
	}

	/** The conversations as they go to storage: a running turn's still-empty
	 *  slot carries what has arrived so far, marked interrupted. The finished
	 *  turn overwrites it; the in-memory list never sees it. */
	private conversationsToStore(): Conversation[] {
		return this.conversations.map((c) => {
			const stream = this.streams[c.id];
			if (stream === undefined || stream.mode !== 'turn') return c;
			const slot = c.messages[stream.assistantIndex];
			if (slot?.role !== 'assistant' || slot.content || slot.failed) return c;
			const segs = ChatStore.msgSegs(stream.segments);
			const tools = stream.tools.map((tool) =>
				tool.ok === undefined ? { ...tool, ok: false, detail: TURN_INTERRUPTED } : tool
			);
			const plan = settledPlan(stream.plan, false);
			const partial: ChatMsg = {
				...slot,
				content: stream.text,
				failed: TURN_INTERRUPTED,
				...(tools.length ? { tools } : {}),
				...(segs ? { segs } : {}),
				...(plan ? { plan } : {})
			};
			return {
				...c,
				messages: c.messages.map((m, i) => (i === stream.assistantIndex ? partial : m))
			};
		});
	}

	/** Writes queue up in this chain, so two overlapping saves can never land
	 *  out of order on disk; it must survive a failed write (the next save
	 *  still goes). */
	private saveChain: Promise<unknown> = Promise.resolve();

	/** Persists the conversations to disk — every one of them: none is dropped
	 *  for age, the user removes what they no longer want. False when the
	 *  write FAILED —
	 *  writeFinal must not let a turn error overwrite the persistent "history
	 *  could not be saved" error that just landed. */
	private persistConversations(): Promise<boolean> {
		if (!browser) return Promise.resolve(true);
		if (this.keepStored) return Promise.resolve(false);
		// Not before the history has landed: the list is still empty, and a
		// save drops from the disk what is not in it. The load saves what was
		// started meanwhile.
		if (!this.historyLoaded) return Promise.resolve(true);
		// Images (already downscaled) and text stay inline; PDFs are stripped
		// to placeholder chips for storage only — the in-memory state keeps
		// every payload for the session (Phase 1g). The disk has no quota, so
		// there is no slimmed retry tier: a failing write is a real I/O error.
		// The stored form is taken now; what of it has to be written is decided
		// when its turn in the chain comes, against what the disk holds then.
		const list = ChatStore.storedForm(toPersistedConversations(this.conversationsToStore()));
		const write = this.saveChain.then(async () => {
			try {
				await this.writeStored(list);
				return true;
			} catch (err) {
				// The history is NOT saved. Must not throw inside send/finalize;
				// persistent: the error must survive a successful turn.
				this.error = `${t('chat.notSaved')}: ${String(err)}`;
				this.errorPersistent = true;
				return false;
			}
		});
		this.saveChain = write.catch(() => false);
		return write;
	}

	// -- provider registry ---------------------------------------------------

	/** Provider picked in the status strip before any conversation exists.
	 *  Persisted: the chat remembers the last pick across opens. */
	selectedProviderId = $state<string | null>(null);
	/** Fallback pick for a new chat / first open ("Set as default" in the
	 *  provider manager); used only when nothing was picked. */
	defaultProviderId = $state<string | null>(null);

	get activeProvider(): Provider | undefined {
		return this.providerFor(this.active);
	}

	/** Provider chain for ONE conversation (4c background sends need the
	 *  target's own chain, not the active one's): the conversation's pick,
	 *  then the strip pick, then the default, then the first. Each link must
	 *  still resolve to a record: a stale persisted pick (deleted provider)
	 *  falls through instead of leaving the strip empty. */
	private providerFor(conv: Conversation | undefined): Provider | undefined {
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

	/** Per-chat toggle defaults for conversations not yet created. The
	 *  composer shows Auto-compact / Web / Cmd from the first open (before any
	 *  conversation exists the provider picker already shows via the fallback
	 *  chain — the toggles must not vanish there); a new conversation seeds
	 *  from these, then the conversation's own fields take over. */
	newChatPrefs = $state<NewChatPrefs>({ autoCompact: true, webTools: true, execTools: true, autoApprove: false, commandAuto: false });

	/** Model the next turn uses: conversation override, then the strip pick
	 *  (only when it belongs to the active provider), then the provider's
	 *  primary model. */
	get activeModel(): string | undefined {
		return this.modelFor(this.active, this.activeProvider);
	}

	/** Model for ONE conversation (4c): the conversation's override, then the
	 *  strip pick (only while the conversation IS the active one — a background
	 *  flush must not inherit the active tab's pick), then the provider's
	 *  primary model. */
	private modelFor(
		conv: Conversation | undefined,
		provider: Provider | undefined
	): string | undefined {
		if (!provider) return undefined;
		const offered = providerModelsList(provider);
		const pick =
			conv?.model ?? (conv !== undefined && conv.id === this.activeId ? this.selectedModelId : null);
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
			void this.persistConversations();
		} else {
			this.selectedProviderId = id;
			this.selectedModelId = null;
			this.persistSelectedProvider();
		}
		this.noteProjectDefaults();
		void this.refreshStatus();
	}

	/** Per-conversation model switch (status-strip model select). The resolved
	 *  context window is model-dependent, so the status must be refreshed too —
	 *  otherwise the strip keeps the previous model's window. */
	setActiveModel(model: string): void {
		const conv = this.active;
		if (conv) {
			conv.model = model;
			void this.persistConversations();
		} else {
			this.selectedModelId = model;
		}
		this.noteProjectDefaults();
		void this.refreshStatus();
	}

	/** 4c: whatever the strip resolves to while a project is open becomes the
	 *  project's remembered default — reopening it re-picks them. */
	private noteProjectDefaults(): void {
		const path = ui.workspacePath;
		if (path === null) return;
		workspaces.noteChatDefaults(path, this.activeProvider?.id ?? null, this.activeModel ?? null);
	}

	/** Per-conversation auto-compaction toggle (status strip). Opting out only
	 *  silences compaction for THIS conversation — the record is untouched.
	 *  Without an open conversation the pick becomes the default new chats
	 *  seed from (the composer shows the toggle from the first open). */
	setAutoCompact(on: boolean): void {
		const conv = this.active;
		if (conv) {
			conv.autoCompact = on;
			void this.persistConversations();
		} else {
			this.newChatPrefs = { ...this.newChatPrefs, autoCompact: on };
			this.persistNewChatPrefs();
		}
	}

	/** Per-conversation web-tools toggle (Phase 1d); the global Settings
	 *  opt-out still wins at send time. */
	setWebTools(on: boolean): void {
		const conv = this.active;
		if (conv) {
			conv.webTools = on;
			void this.persistConversations();
		} else {
			this.newChatPrefs = { ...this.newChatPrefs, webTools: on };
			this.persistNewChatPrefs();
		}
	}

	/** Per-conversation command-tools toggle (Phase 1f); the global Settings
	 *  opt-out still wins at send time, and a workspace must be open. */
	setExecTools(on: boolean): void {
		const conv = this.active;
		if (conv) {
			conv.execTools = on;
			void this.persistConversations();
		} else {
			this.newChatPrefs = { ...this.newChatPrefs, execTools: on };
			this.persistNewChatPrefs();
		}
	}

	/** Per-conversation approval mode: true skips the run_command and
	 *  write_file approval cards for this conversation. Opt-in — the
	 *  default is the guarded one. */
	setAutoApprove(on: boolean): void {
		const conv = this.active;
		if (conv) {
			conv.autoApprove = on;
			void this.persistConversations();
			this.modesSwitched(conv, on ? 'write' : null);
		} else {
			this.newChatPrefs = { ...this.newChatPrefs, autoApprove: on };
			this.persistNewChatPrefs();
		}
	}

	/** Per-conversation command mode: true lets the guard's safe verdicts run
	 *  without a card. Opt-in — manual (ask before every command) is the
	 *  default. */
	setCommandAuto(on: boolean): void {
		const conv = this.active;
		if (conv) {
			conv.commandAuto = on;
			void this.persistConversations();
			this.modesSwitched(conv, on ? 'command' : null);
		} else {
			this.newChatPrefs = { ...this.newChatPrefs, commandAuto: on };
			this.persistNewChatPrefs();
		}
	}

	/** A running turn goes by the modes as they are now, not as it started:
	 *  it is told, and a card of the kind that no longer asks is answered. */
	private modesSwitched(conv: Conversation, cleared: 'write' | 'command' | null): void {
		const stream = this.streams[conv.id];
		if (!stream) return;
		void chatModes(stream.channel, conv.autoApprove === true, conv.commandAuto === true).catch(
			() => undefined
		);
		if (cleared && stream.approval?.class === cleared && !stream.approval.held && this.activeStream === stream) {
			this.resolveApproval('allow');
		}
	}

	/** An answer to a card did not reach the backend: the turn still waits
	 *  there (without a time limit), so the card comes back and the error
	 *  shows — a card that stayed gone left Stop as the only way out. Not when
	 *  the backend no longer holds the card (nothing waits) or the stream has
	 *  moved on. */
	private answerFailed(stream: ChatStream, err: unknown, restore: () => void): void {
		const message = String(err);
		if (message.includes('no such pending')) return;
		if (this.streams[stream.conversationId]?.channel !== stream.channel) return;
		if (stream.approval || stream.question) return;
		restore();
		stream.waitSince = Date.now();
		this.error = message;
		this.errorPersistent = false;
	}

	/** Answers a parked write_file / run_command approval (Phase 1f / 3a).
	 *  Clears the card immediately — the Rust side resumes on its own; when
	 *  the answer does not arrive, the card comes back (answerFailed). */
	resolveApproval(decision: 'allow' | 'always' | 'deny', reason = ''): void {
		const stream = this.activeStream;
		const approval = stream?.approval;
		if (!stream || !approval) return;
		stream.approval = undefined;
		ChatStore.noteWaited(stream);
		void chatToolDecision(approval.id, decision, reason).catch((err: unknown) =>
			this.answerFailed(stream, err, () => (stream.approval = approval))
		);
		if (decision === 'always' && approval.forFolder) {
			if (approval.class === 'write') this.writeAccess = true;
			else this.commandAccess = true;
		}
	}

	/** The folder the open chat works in. */
	get activeWorkspace(): string | null {
		return this.active ? this.workspaceFor(this.active) : ui.workspacePath;
	}
	/** The model may write in that folder without asking. */
	writeAccess = $state(false);
	/** ...and build, start and delete files there. */
	commandAccess = $state(false);
	private writeAccessToken = 0;

	async refreshWriteAccess(root: string | null): Promise<void> {
		const token = ++this.writeAccessToken;
		const ask = async (get: (r: string) => Promise<boolean>): Promise<boolean> =>
			root ? get(root).catch(() => false) : false;
		const [write, commands] = await Promise.all([ask(writeAccessGet), ask(commandAccessGet)]);
		if (token !== this.writeAccessToken) return;
		this.writeAccess = write;
		this.commandAccess = commands;
	}

	setWriteAccess(on: boolean): Promise<void> {
		return this.setAccess(writeAccessSet, on);
	}

	setCommandAccess(on: boolean): Promise<void> {
		return this.setAccess(commandAccessSet, on);
	}

	private async setAccess(
		set: (root: string, on: boolean) => Promise<void>,
		on: boolean
	): Promise<void> {
		const root = this.activeWorkspace;
		if (!root) return;
		try {
			await set(root, on);
		} catch (err) {
			ui.setStatus(String(err));
		}
		await this.refreshWriteAccess(this.activeWorkspace);
	}

	/** Books the time an approval card or question waited on the call it
	 *  belongs to: the oldest still-running one (work statistics). */
	private static noteWaited(stream: ChatStream): void {
		if (stream.waitSince === undefined) return;
		const waited = Date.now() - stream.waitSince;
		stream.waitSince = undefined;
		const running = stream.tools.find((tool) => tool.ok === undefined);
		if (running) running.waitMs = (running.waitMs ?? 0) + waited;
	}

	/** Answers a parked ask_user question with the chosen option's text or
	 *  the free-text line; the card clears immediately, like resolveApproval,
	 *  and comes back when the answer does not arrive. */
	answerQuestion(answer: string): void {
		const stream = this.activeStream;
		const question = stream?.question;
		if (!stream || !question) return;
		stream.question = undefined;
		ChatStore.noteWaited(stream);
		// The transcript keeps the answer next to the question.
		const asked = stream.tools.find((tool) => tool.name === 'ask_user' && tool.ok === undefined);
		if (asked) asked.answer = answer;
		void chatQuestionAnswer(question.id, answer).catch((err: unknown) =>
			this.answerFailed(stream, err, () => {
				stream.question = question;
				if (asked) asked.answer = undefined;
			})
		);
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

	/** Marks a provider as the fallback for new chats / first open, persisted. */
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
	 *  strip's picker shows exactly what the API offers. */
	setApiModels(id: string, models: string[]): void {
		const p = this.providers.find((x) => x.id === id);
		if (!p) return;
		p.api_models = models;
		this.persistProviders();
		// A shrinking list can drop the active model from the offered set, and
		// activeModel then falls back to a DIFFERENT model whose window is
		// model-dependent — refresh so nothing keeps the old model's stamp.
		void this.refreshStatus();
	}

	/** Merges a patch into a provider record IN PLACE: a passive connection
	 *  test must not silently reorder the list (addProvider would move it). */
	patchProvider(id: string, patch: Partial<Provider>): void {
		const p = this.providers.find((x) => x.id === id);
		if (!p) return;
		Object.assign(p, patch);
		this.persistProviders();
		// The patch may carry the active provider's detected window/slots:
		// the status strip resolves them from the record.
		void this.refreshStatus();
	}

	/** Caches a local-server probe onto a provider record; one rule for every
	 *  probe path: a PROBE-cached value is replaced by the fresh probe, a
	 *  MANUAL value stays (the user's override outranks the probe), and
	 *  declared-only windows (no runtime value) are never cached. */
	cacheProbe(p: Provider, probe: ProbeInfo): void {
		// Validate against the LIVE record, not the passed reference: a probe
		// can land seconds after the caller captured `p` (autoProbe awaits the
		// round trip), and the user may have typed a manual override in
		// between. The guard rules below must see that override, or the fresh
		// probe would silently clobber it — patchProvider resolves the id
		// against the live list anyway, so only the check could go stale.
		const live = this.providers.find((x) => x.id === p.id) ?? p;
		const patch: Partial<Provider> = {};
		if (
			probe.context_window != null &&
			probe.context_window_runtime &&
			(live.context_window == null || live.context_window_probed === true)
		) {
			patch.context_window = probe.context_window;
			patch.context_window_probed = true;
			// Stamp the model the window belongs to (Ollama probes are
			// model-scoped; llama.cpp leaves it null — server-wide); without it
			// a model switch would budget against the wrong model's window.
			patch.context_window_model = probe.context_window_model ?? null;
		}
		if (probe.slots_total != null && (live.slots_total == null || live.slots_probed === true)) {
			patch.slots_total = probe.slots_total;
			patch.slots_probed = true;
		}
		// In-place patch: a passive probe must not reorder the list.
		if (Object.keys(patch).length) this.patchProvider(live.id, patch);
	}

	// -- auto-probe (Phase 1a) ------------------------------------------------

	/** Providers a background auto-probe already touched this session (success,
	 *  failure, or skip). Keeps startup + save from re-probing a server that
	 *  cannot answer or was just tried, so a dead endpoint is not retried on
	 *  every refresh. A save with a CHANGED model clears the entry (see
	 *  addProvider) so the new model still gets one probe. */
	private autoProbed = new Set<string>();

	/** True when a local probe could still teach this provider something: an
	 *  openai_compat record whose context window is NOT already resolved on the
	 *  record (no override, no usable probe cache). Mirrors the backend's
	 *  resolve rule — a window stamped for ANOTHER model does not count, so a
	 *  model switch re-probes. Cloud kinds and the official OpenAI host resolve
	 *  from the table or are skipped by Rust, so they never reach a probe. */
	private needsProbe(p: Provider): boolean {
		if (p.kind !== 'openai_compat') return false;
		const m = (p.model ?? '').trim().toLowerCase();
		const stamp = (p.context_window_model ?? '').trim().toLowerCase();
		const stampMatches = stamp === '' || stamp === m;
		const resolved =
			p.context_window != null && p.context_window >= MIN_CONTEXT_WINDOW && stampMatches;
		return !resolved;
	}

	/** Probes a local openai_compat server in the background and caches the
	 *  window/slots it reports, so the status strip stops showing the
	 *  conservative fallback and the compaction trigger budgets against the
	 *  server's real window. Never throws and never blocks the caller: a probe
	 *  that fails, is skipped (cloud/official host), or finds nothing is simply
	 *  remembered so it is not retried. A probe whose target moved while it was
	 *  in flight (base_url or model edited mid-round-trip) is DISCARDED and the
	 *  record is NOT marked probed: the measurement belongs to the old target,
	 *  and the new one gets its own probe on the next save (or the next startup
	 *  sweep — the refresh path does NOT auto-probe). */
	private async autoProbe(p: Provider): Promise<void> {
		if (!this.needsProbe(p)) return;
		if (this.autoProbed.has(p.id)) return;
		// The target as probed: compared against the live record after the
		// round trip so a mid-flight edit cannot cache one server's window
		// onto another server's record.
		const capturedBase = p.base_url ?? null;
		const capturedModel = p.model;
		try {
			const probe = await probeServer(p);
			const live = this.providers.find((x) => x.id === p.id);
			const targetMoved =
				live !== undefined &&
				((live.base_url ?? null) !== capturedBase || live.model !== capturedModel);
			// Mark ONLY after the move check: a marked-but-discarded probe
			// would suppress the new target's own probe until a save clears
			// the mark.
			if (targetMoved) return;
			this.autoProbed.add(p.id);
			if (probe && !probe.skipped) this.cacheProbe(p, probe);
		} catch {
			// Best-effort: a dead/offline endpoint must not surface as an error
			// or retry on every refresh. Remembered so it stays quiet.
			this.autoProbed.add(p.id);
		}
	}

	/** Saves a provider record and, when it is a local server whose window is
	 *  still unknown, kicks off a background auto-probe so the user does not
	 *  have to click Test to arm the real window. Replaces addProvider in the
	 *  save flow; the record is persisted first, the probe runs after. */
	saveProvider(p: Provider): void {
		this.addProvider(p);
		// Every save clears the dedupe mark so a record still awaiting a probe
		// (e.g. a model change dropped the cache via ProviderManager's
		// dropWindow) is probed again; records whose window is already resolved
		// are skipped by needsProbe, and a failed probe re-marks itself.
		this.autoProbed.delete(p.id);
		void this.autoProbe(p);
	}

	/** Startup sweep: probe every local provider whose window is still unknown
	 *  (and not yet probed this session), so a provider saved before auto-probe
	 *  existed — or one whose cache was cleared — resolves without a manual
	 *  Test. Fire-and-forget; each probe caches independently. */
	private autoProbeAll(): void {
		for (const p of this.providers) void this.autoProbe(p);
	}

	// -- conversations -------------------------------------------------------

	get active(): Conversation | undefined {
		return this.conversations.find((c) => c.id === this.activeId);
	}

	/** Draft reply for the composer: the last answer's proposal, until the
	 *  conversation moves on. */
	get suggestion(): string | null {
		const conv = this.active;
		if (!conv || this.isBusy(conv.id)) return null;
		return conv.messages.at(-1)?.suggestion ?? null;
	}

	/** The composer toggles as the composer shows them: the conversation's own
	 *  flag when one is open (absent = the documented default of each),
	 *  else the pre-conversation default. */
	get autoCompactOn(): boolean {
		const c = this.active;
		return c ? c.autoCompact !== false : this.newChatPrefs.autoCompact;
	}
	get webToolsOn(): boolean {
		const c = this.active;
		return c ? c.webTools !== false : this.newChatPrefs.webTools;
	}
	get execToolsOn(): boolean {
		const c = this.active;
		return c ? c.execTools !== false : this.newChatPrefs.execTools;
	}
	/** Approval mode: absent means ASK (the guarded default), so this reads
	 *  `=== true` where the toggles above read `!== false`. */
	get autoApproveOn(): boolean {
		const c = this.active;
		return c ? c.autoApprove === true : this.newChatPrefs.autoApprove;
	}
	/** Plan mode picked before the chat has its first message. Not kept
	 *  across starts: a new chat works unless the mode is picked for it. */
	private planPending = $state(false);

	get planModeOn(): boolean {
		const c = this.active;
		return c ? c.planMode === true : this.planPending;
	}

	/** Takes effect with the next message; a running turn ends as it began. */
	setPlanMode(on: boolean): void {
		const conv = this.active;
		if (conv) {
			conv.planMode = on || undefined;
			void this.persistConversations();
		} else {
			this.planPending = on;
		}
	}

	/** Leaves plan mode and has the plan carried out. */
	runPlan(): void {
		this.setPlanMode(false);
		void this.send(t('chat.planRunPrompt'));
	}

	/** Confined picked before the chat has its first message. Not kept
	 *  across starts, like the mode itself is not a default for new chats. */
	private confinedPending = $state(false);

	get commandConfinedOn(): boolean {
		const c = this.active;
		return c ? c.commandConfined === true && c.commandAuto !== true : this.confinedPending;
	}

	/** The command mode of the active chat: manual, auto or confined. */
	setCommandMode(mode: 'manual' | 'auto' | 'confined'): void {
		this.setCommandAuto(mode === 'auto');
		const conv = this.active;
		if (conv) {
			conv.commandConfined = mode === 'confined' || undefined;
			void this.persistConversations();
		} else {
			this.confinedPending = mode === 'confined';
		}
	}

	/** Command mode: absent means MANUAL (ask before every command), so this
	 *  reads `=== true` like autoApproveOn. */
	get commandAutoOn(): boolean {
		const c = this.active;
		return c ? c.commandAuto === true : this.newChatPrefs.commandAuto;
	}

	selectConversation(id: string): void {
		this.activeId = id;
		// Selecting a conversation opens it as a tab: the tab bar is the only
		// conversation switcher in the view, so the active one is always in it.
		if (!this.chatTabs.includes(id)) this.chatTabs = [...this.chatTabs, id];
		this.persistActiveConversation();
		void this.refreshStatus();
	}

	/** Opens a conversation in a chat tab (the Projects page's chat rows use
	 *  this); a conversation can only be open once. */
	openChatTab(id: string): void {
		if (this.activeId !== id) {
			this.selectConversation(id);
			return;
		}
		if (!this.chatTabs.includes(id)) this.chatTabs = [...this.chatTabs, id];
	}

	/** Acquire/release the pre-stream send claim of one conversation. */
	private setSending(id: string, on: boolean): void {
		const next = { ...this.sendingIds };
		if (on) next[id] = true;
		else delete next[id];
		this.sendingIds = next;
	}

	/** Drag-reorder (4c): move one tab to the position of another. */
	reorderChatTabs(fromId: string, toId: string): void {
		if (fromId === toId) return;
		const tabs = this.chatTabs.filter((t) => t !== fromId);
		const idx = tabs.indexOf(toId);
		if (idx === -1) return;
		tabs.splice(idx, 0, fromId);
		this.chatTabs = tabs;
	}

	/** Closes a chat TAB — the conversation record stays, like an editor tab
	 *  closing is not deleting the file. The active tab falls back to its
	 *  neighbour. */
	closeChatTab(id: string): void {
		const idx = this.chatTabs.indexOf(id);
		if (idx === -1) return;
		this.chatTabs = this.chatTabs.filter((t) => t !== id);
		if (this.activeId !== id) return;
		const fallback = this.chatTabs[idx] ?? this.chatTabs[idx - 1] ?? null;
		if (fallback !== null) {
			this.selectConversation(fallback);
			return;
		}
		this.activeId = null;
		this.persistActiveConversation();
		void this.refreshStatus();
	}

	/** Restores the conversation a project remembers (4a session). The
	 *  last-project guard makes the repeat calls from the apply effect
	 *  no-ops, so a manual conversation switch is never undone; init()
	 *  clears the guard so the apply also runs once conversations load.
	 *  A project without a chat to restore gets an empty one — the chat
	 *  surface must never show another project's conversation. */
	applyProjectConversation(): void {
		const path = workspaces.currentPath;
		if (path === this.lastProjectPath) return;
		this.lastProjectPath = path;
		if (path === null) {
			// No project: the tab bar is transient again (welcome state).
			this.chatTabs = [];
			return;
		}
		const session = workspaces.sessionFor(path);
		// 4c: the project's remembered provider/model re-pick on reopen, only
		// when both still resolve to live records.
		const def =
			session.defaultProvider !== null
				? this.providers.find((p) => p.id === session.defaultProvider)
				: undefined;
		if (def !== undefined) {
			this.selectedProviderId = def.id;
			if (session.defaultModel !== null) {
				const offered = providerModelsList(def);
				if (offered.includes(session.defaultModel)) this.selectedModelId = session.defaultModel;
			}
			// The strip picks changed: re-resolve the context window so the
			// compaction guard compares against THIS provider/model, not the
			// previous project's stamp.
			void this.refreshStatus();
		}
		// The project's open tabs come back with it, filtered to records that
		// still exist (a tab pointing at a missing conversation is a dead chip).
		this.chatTabs = session.chatTabs.filter((id) =>
			this.conversations.some((c) => c.id === id)
		);
		const remembered = session.activeConversation;
		if (remembered !== null && this.conversations.some((c) => c.id === remembered)) {
			if (remembered !== this.activeId) this.selectConversation(remembered);
		} else {
			// First open, or the remembered chat is gone: open an empty chat in
			// this project (same provider chain as the view's "+" button). It is
			// recorded into the session, so later opens restore it instead of
			// stacking empties.
			const provider = this.activeProvider ?? this.providers[0];
			if (provider !== undefined) this.newConversation(provider);
		}
		// The active chat is a tab too, whatever route got it here.
		if (
			this.activeId !== null &&
			!this.chatTabs.includes(this.activeId) &&
			this.conversations.some((c) => c.id === this.activeId)
		) {
			this.chatTabs = [...this.chatTabs, this.activeId];
		}
	}

	/** Records the active conversation into the current project's session, so
	 *  reopening the project reopens the chat that was left on it. Only the
	 *  project's OWN chats belong there: a chat from another project (or a
	 *  legacy global one) opened from the global list must not become this
	 *  project's remembered chat — its turns would then run against its own
	 *  folder while another project is open. A null active id never
	 *  overwrites a remembered one. */
	noteActiveConversation(): void {
		const path = workspaces.currentPath;
		if (path === null) return;
		const active = this.conversations.find((c) => c.id === this.activeId);
		if (active === undefined || active.workspace !== path) return;
		workspaces.noteActiveConversation(path, this.activeId);
	}

	/** The folder a turn runs against (4a): the conversation's project when
	 *  it has one, else the currently opened folder (legacy/global chats). */
	private workspaceFor(conv: Conversation): string | null {
		return typeof conv.workspace === 'string' && conv.workspace !== ''
			? conv.workspace
			: ui.workspacePath;
	}

	newConversation(provider: Provider): string {
		const conv: Conversation = {
			id: newId(),
			title: '',
			providerId: provider.id,
			messages: [],
			createdAt: Date.now(),
			updatedAt: Date.now(),
			usage: null,
			// Seed from the pre-conversation defaults so a toggle flipped
			// before the first message sticks for this conversation.
			autoCompact: this.newChatPrefs.autoCompact,
			webTools: this.newChatPrefs.webTools,
			execTools: this.newChatPrefs.execTools,
			autoApprove: this.newChatPrefs.autoApprove,
			commandAuto: this.newChatPrefs.commandAuto,
			...(this.planPending ? { planMode: true } : {}),
			...(this.confinedPending && !this.newChatPrefs.commandAuto ? { commandConfined: true } : {}),
			// 4a: a chat created inside a project belongs to it — the send
			// path runs its turns against this folder, not whatever happens
			// to be open when the chat is reopened.
			workspace: ui.workspacePath ?? undefined
		};
		this.planPending = false;
		this.confinedPending = false;
		this.conversations = [conv, ...this.conversations];
		this.chatTabs = [...this.chatTabs, conv.id];
		this.activeId = conv.id;
		void this.persistConversations();
		this.persistActiveConversation();
		return conv.id;
	}

	/** Names a conversation; a blank name keeps the current title. */
	renameConversation(id: string, title: string): void {
		const conv = this.conversations.find((c) => c.id === id);
		const name = title.trim().slice(0, 80);
		if (conv === undefined || name === '' || name === conv.title) return;
		conv.title = name;
		void this.persistConversations();
	}

	deleteConversation(id: string): void {
		// A deleted conversation must not keep its stream or compaction running:
		// the events would mutate a detached conversation and the backend task
		// would burn tokens and a governor slot for nothing. Cancel like stop()
		// does — the compact resolver is claimed synchronously so the waiting
		// send() sees the outcome and its liveness guard drops the turn.
		const st = this.streams[id];
		if (st !== undefined) {
			const claimedCompactResolve = st.mode === 'compact' ? (this.compactResolves[id] ?? null) : null;
			delete this.compactResolves[id];
			this.closeStream(id);
			if (st.mode === 'compact') claimedCompactResolve?.(true);
			void chatCancel(st.channel).catch(() => undefined);
		}
		this.setSending(id, false);
		// ARM the cancel flag — but only while something is actually in flight
		// keyed by this id: the paused-retry compaction loop checks cancelIds
		// before every attempt, and a pending auto-resume checks it after every
		// await (window resolution runs without a stream, so the cancel above
		// has nothing to close there). With nothing in flight the flag would
		// only leak a permanent entry nobody reads, so the id is cleared as
		// before — a normal turn is dropped by send()'s liveness guard once the
		// record is gone.
		if (this.compactingIds.has(id) || this.resumePendingIds.has(id)) {
			this.cancelIds = { ...this.cancelIds, [id]: true };
		} else {
			const rest = { ...this.cancelIds };
			delete rest[id];
			this.cancelIds = rest;
		}
		this.pausedForCompact.delete(id);
		this.conversations = this.conversations.filter((c) => c.id !== id);
		// The deleted conversation's tab goes with it: a tab pointing at a
		// missing record renders as a dead chip. Same for its queued
		// messages — stop() drops them too.
		this.chatTabs = this.chatTabs.filter((t) => t !== id);
		this.queued = this.queued.filter((q) => q.conversationId !== id);
		if (this.activeId === id) {
			// Fall back to a remaining tab before any arbitrary conversation.
			this.activeId = this.chatTabs[0] ?? this.conversations[0]?.id ?? null;
			this.persistActiveConversation();
			// The resolved window was stamped for the DELETED conversation's
			// provider/model; re-resolve so nothing budgets against it.
			void this.refreshStatus();
		}
		void this.persistConversations();
	}

	/** Drops a cancel flag once nothing keyed by the id can read it: a
	 *  conversation deleted mid-compaction/resume had its flag armed to halt
	 *  that work, and deleteConversation only arms while work is in flight — it
	 *  never cleans up after it. With the work finished and the record gone the
	 *  entry would otherwise stay for the session (send()'s clear never runs for
	 *  a deleted conversation). An EXISTING conversation keeps its flag: stop()
	 *  arms it and the waiting send() still reads it. */
	private releaseCancelFlag(id: string): void {
		if (this.conversations.some((c) => c.id === id)) return;
		const rest = { ...this.cancelIds };
		delete rest[id];
		this.cancelIds = rest;
	}

	/** Assigns a legacy/global chat to a project (Projects page; the view
	 *  carries the confirm). Persists the list so the assignment survives. */
	setConversationWorkspace(id: string, workspace: string | null): void {
		const conv = this.conversations.find((c) => c.id === id);
		if (conv === undefined) return;
		if (workspace === null) delete conv.workspace;
		else conv.workspace = workspace;
		void this.persistConversations();
	}

	/** Drops the project stamp of every conversation of one path (remove/relink
	 *  on the Projects page): they land in the Global group instead of matching
	 *  no project at all, where the assign/delete UI can still reach them. */
	unstampWorkspace(workspace: string): void {
		let touched = false;
		for (const conv of this.conversations) {
			if (conv.workspace === workspace) {
				delete conv.workspace;
				touched = true;
			}
		}
		if (touched) void this.persistConversations();
	}

	/** Moves the project stamp of every conversation from one path to another
	 *  (relink on the Projects page: the folder moved, its chats stay with it). */
	restampWorkspace(from: string, to: string): void {
		let touched = false;
		for (const conv of this.conversations) {
			if (conv.workspace === from) {
				conv.workspace = to;
				touched = true;
			}
		}
		if (touched) void this.persistConversations();
	}

	/** What a conversation leaves behind when it goes: the memory doc and the
	 *  checkpoints, both keyed by conversation id in the config dir. The
	 *  delete cleanup offer asks before removing either (never drop orphaned
	 *  state silently, never keep it silently). */
	async artifactsOf(id: string): Promise<{ memory: boolean; checkpoints: CheckpointInfo[] }> {
		const [memory, checkpoints] = await Promise.all([
			memoryDocExists(id).catch(() => false),
			checkpointList(id).catch(() => [] as CheckpointInfo[])
		]);
		return { memory, checkpoints };
	}

	// -- streaming -----------------------------------------------------------

	/** Writes a cancelled turn into the conversation: the user message plus an
	 *  empty assistant slot marked `failed: 'cancelled'` — the same shape a
	 *  normal turn takes when stop() lands mid-stream. Shared by the two send()
	 *  cancel paths so the two cannot drift. */
	private writeCancelledTurn(
		conv: Conversation,
		trimmed: string,
		model: string,
		provider: Provider,
		attachments: Attachment[] = []
	): void {
		conv.messages = [
			...conv.messages,
			{ role: 'user', content: trimmed, ...(attachments.length ? { attachments } : {}) },
			{ role: 'assistant', content: '', model, provider: provider.id, failed: 'cancelled' }
		];
		const titleSource = trimmed || attachments.map((a) => a.name).join(', ');
		if (!conv.title && titleSource)
			conv.title = titleSource.slice(0, 48) + (titleSource.length > 48 ? '…' : '');
		conv.updatedAt = Date.now();
		void this.persistConversations();
	}

	/** Sends a user turn; resolves when the stream finished or failed.
	 *  The result says whether the message was taken (written to the history
	 *  or queued); false means nothing was written and the caller still owns
	 *  the text.
	 *  `attachments` (Phase 1g) ride with the turn: images/PDFs/text files the
	 *  composer collected. An attachment-only turn (no text) is valid. */
	/** Whether the active conversation's last answer can be produced again. */
	get canRegenerate(): boolean {
		const conv = this.active;
		return (
			!!conv &&
			!this.isBusy(conv.id) &&
			!this.queued.some((q) => q.conversationId === conv.id) &&
			regenerateFrom(conv.messages) !== null
		);
	}

	/** Drops the last answer of the active conversation and sends its user
	 *  message again. What the dropped turn did to files stays as it is. */
	async regenerate(): Promise<void> {
		const conv = this.active;
		if (!conv || !this.canRegenerate) return;
		const from = regenerateFrom(conv.messages);
		if (from === null) return;
		const user = conv.messages[from];
		conv.messages = conv.messages.slice(0, from);
		await this.send(user.content, user.attachments ?? [], conv.id);
	}

	/** Whether the user message at `index` of the active conversation can
	 *  be edited now. */
	canEdit(index: number): boolean {
		const conv = this.active;
		return (
			!!conv &&
			!this.isBusy(conv.id) &&
			!this.queued.some((q) => q.conversationId === conv.id) &&
			canEditAt(conv.messages, index)
		);
	}

	/** The turns of the user an edit at `index` drops besides its own. */
	turnsAfter(index: number): number {
		return this.active ? turnsAfter(this.active.messages, index) : 0;
	}

	/** Replaces the user message at `index` by `text` and sends it again;
	 *  everything after it is dropped. What the dropped turns did to files
	 *  stays as it is. */
	async editAndResend(index: number, text: string): Promise<void> {
		const conv = this.active;
		if (!conv || !this.canEdit(index) || !text.trim()) return;
		const attachments = conv.messages[index].attachments ?? [];
		conv.messages = conv.messages.slice(0, index);
		await this.send(text, attachments, conv.id);
	}

	async send(text: string, attachments: Attachment[] = [], convId?: string): Promise<boolean> {
		const trimmed = text.trim();
		if (!trimmed && attachments.length === 0) return false;
		// The target conversation: the active one for the composer, an explicit
		// id for a background queue flush (4c — a turn's queue resumes without
		// yanking the view to it).
		let conv = convId !== undefined ? this.conversations.find((c) => c.id === convId) : this.active;
		if (!conv) {
			if (convId !== undefined) return false; // deleted between queue and flush
			const fresh = this.activeProvider;
			if (!fresh) {
				this.error = t('chat.noProvider');
				return false;
			}
			this.newConversation(fresh);
			conv = this.active;
			if (!conv) return false;
		}
		const provider = this.providerFor(conv);
		if (!provider) {
			this.error = t('chat.noProvider');
			return false;
		}
		// A turn is already running FOR THIS CONVERSATION: queue the message
		// instead of dropping it. Other conversations stream in parallel (4c).
		// It carries the conversation it was typed in, so flushing can never
		// land it in a conversation the user switched to. Stop discards the
		// queue (the user cancelled on purpose).
		if (this.isBusy(conv.id)) {
			// Mid-turn injection (user ask 2026-12-10): the running turn drains
			// the injection at its next round boundary and joins the message
			// inline. The queued entry stays until the `injected` event retires
			// it — if the turn ends first, the flush sends it as its own turn.
			// Only a real turn takes one: a compaction turn has no second round,
			// so a message handed to it would vanish there.
			const live = this.streams[conv.id];
			const inject = live?.mode === 'turn' && attachments.length === 0;
			const queuedId = newId();
			this.queued = [
				...this.queued,
				{ id: queuedId, conversationId: conv.id, text: trimmed, attachments, injected: inject }
			];
			ui.setStatus(t('chat.queuedTitle'));
			if (live && inject) {
				// A hand-over that failed never produces an `injected` event:
				// the entry is a plain queued one again.
				void chatInject(live.channel, trimmed).catch(() => {
					const entry = this.queued.find((q) => q.id === queuedId);
					if (entry) entry.injected = false;
				});
			}
			return true;
		}

		// Model is captured BEFORE the status await: the await can let the user
		// switch conversations, and the turn must answer with the model it was
		// composed against.
		const model = this.modelFor(conv, provider) ?? provider.model;

		// Claim the send synchronously: a second Enter during the pre-stream
		// window would race two sends to the same slots. The finally releases
		// the claim on every exit.
		this.setSending(conv.id, true);
		this.cancelIds = { ...this.cancelIds, [conv.id]: false };
		try {
			// A provider/model switch may still be refreshing the status; await it
			// so the compaction trigger never reads the previous provider's
			// window. The inner refresh catches everything, so this never rejects.
			await this.statusInflight;
			// Stop during this await: nothing has been written yet — abort cleanly
			// instead of launching a turn the user cancelled before it started.
			// Not accepted: the caller puts the text back into the composer.
			if (this.cancelIds[conv.id]) return false;
			// Auto-compaction: before this turn lands, a history crossing the
			// trigger ratio is summarized first. A failed compaction leaves the
			// history untouched; the turn proceeds and the error shows.
			let compactError = false;
			// The status await above may have let the user switch conversations or
			// providers: the resolved window now belongs to the NEW active one —
			// skip auto-compaction for this send (the next one re-checks); the
			// message still lands where it was composed. The same guard excludes
			// background queue flushes (4c): the resolved window belongs to the
			// ACTIVE conversation, so those turns skip compaction — the safe
			// direction; the next active send re-checks.
			if (
				this.windowMatchesTurn(conv, provider, model) &&
				conv.messages.length > 0 &&
				conv.autoCompact !== false &&
				this.compactDue(conv)
			) {
				const outcome = await this.compact(conv, provider, model, this.contextWindow);
				// The conversation can be deleted while compaction runs: the captured
				// conv is then detached and the turn would vanish — drop the send.
				if (!this.conversations.some((c) => c.id === conv.id)) return true;
				if (outcome === 'cancelled') {
					// Stop during the pre-turn compaction cancels the whole send: the
					// user message stays visible with a cancelled assistant slot and
					// no answer is streamed. stop() already set the error.
					this.writeCancelledTurn(conv, trimmed, model, provider, attachments);
					return true;
				}
				// Success leaves a compacted history, failure the original — either
				// way this turn proceeds. Errors set DURING compaction must survive
				// the error-clear further down; compact() nulls the error at its
				// start, so a non-null error after it belongs to this compaction.
				compactError = outcome === 'failed' || this.error !== null;
			}
			// Per-conversation wire window (2d): the ACTIVE chat's window
			// belongs to the active conversation — it only rides a turn when it
			// provably belongs to THIS turn's provider+model. Background queue
			// flushes (and a provider/model switch landing during the status
			// await) resolve the conversation's OWN window: the runner's
			// mid-turn pause guard must budget against the server the history
			// actually goes to, never against another chat's FALLBACK floor or
			// a stamp-refused override. Resolution is pure IPC; the slot probe
			// is TTL-cached and capped at SLOT_USAGE_WAIT_MS for this caller.
			let turnWindow: number;
			if (this.contextWindow !== null && this.windowMatchesTurn(conv, provider, model)) {
				turnWindow = this.contextWindow;
			} else {
				turnWindow = await this.windowForConversation(conv, provider, model);
			}
			// Same liveness guard for the no-compaction path.
			if (!this.conversations.some((c) => c.id === conv.id)) return true;
			// Stop may have landed while compaction was finishing (stop() then only
			// set the cancel flag); re-check before the turn is committed or the
			// cancelled turn would stream anyway.
			if (this.cancelIds[conv.id]) {
				this.writeCancelledTurn(conv, trimmed, model, provider, attachments);
				return true;
			}
			// A compaction claimed the conversation WHILE this send was suspended
			// (autoResumeAfterCompact compacts right after a paused turn's done,
			// and a queue flush can race it — including the retry handoff, where
			// no stream exists yet): installing a stream now would overwrite the
			// compaction's and orphan its resolver, hanging the compaction loop.
			// A PENDING resume counts the same way even before its stream exists
			// (resumePendingIds): its compact() would find this turn's stream live
			// and bail, skipping the compaction+resume for the whole cycle. Queue
			// the message instead — the resume's own done flushes it.
			if (
				this.compactingIds.has(conv.id) ||
				this.resumePendingIds.has(conv.id) ||
				this.streams[conv.id]?.mode === 'compact'
			) {
				this.queued = [
					...this.queued,
					{ id: newId(), conversationId: conv.id, text: trimmed, attachments }
				];
				ui.setStatus(t('chat.queuedTitle'));
				return true;
			}
			conv.messages = [
				...conv.messages,
				{ role: 'user', content: trimmed, ...(attachments.length ? { attachments } : {}) }
			];
			const assistantIndex = conv.messages.length;
			conv.messages = [...conv.messages, { role: 'assistant', content: '', model, provider: provider.id }];
			const titleSource = trimmed || attachments.map((a) => a.name).join(', ');
			if (!conv.title && titleSource)
				conv.title = titleSource.slice(0, 48) + (titleSource.length > 48 ? '…' : '');
			conv.updatedAt = Date.now();
			// An error set by this send's compaction stays visible; every other
			// start clears the previous turn's error — including a persistent one
			// that this turn supersedes.
			if (!compactError) {
				this.error = null;
				this.errorPersistent = false;
			}
			void this.persistConversations();

			const channel = newId();
			// /name tokens ride to Rust as the explicit skill invocation list.
			// Intersect with the known slugs ONLY when a scan landed: a pasted
			// path token (/etc, /usr) never becomes an invocation, while an
			// empty set (scan in flight, failed, or no sources yet) leaves
			// hand-typed tokens to Rust's resolver instead of silently
			// dropping them.
			const extracted = extractSkillNames(trimmed);
			const skillNames =
				this.skillSlugs.length === 0
					? extracted
					: extracted.filter((n) => this.skillSlugs.includes(n));
			// History = everything up to (not including) the empty assistant slot,
			// minus the superseded messages: visible in the conversation, never
			// sent to the model. Attachments ride along — only the ones with a
			// payload AND the ones the current provider can accept (wireAttachments
			// drops a stale image on a text-only model, a PDF on a non-Anthropic
			// one); a placeholder chip (reloaded conversation, payload not stored)
			// is skipped and SAID so, never dropped silently (Phase 1g).
			const active = conv.messages.slice(0, assistantIndex).filter((m) => !m.superseded);
			const skipped = active.flatMap(placeholderNames);
			const history: ChatMessage[] = active.map((m) => {
				const atts = wireAttachments(m, provider, model);
				// A turn "Send now" stopped left no answer that says where it
				// stood; the note does.
				const note = m.sentOver ? interruptedNote(m) : '';
				const content = note ? [m.content, note].filter(Boolean).join('\n\n') : m.content;
				return { role: m.role, content, ...(atts ? { attachments: atts } : {}) };
			});
			// The calibration anchor counts attachment payload too, so it stays in
			// the same units as the estimate (inContextChars).
			const historyChars = active.reduce((sum, m) => sum + messageInContextChars(m), 0);
			// Said once per conversation and file: a reloaded chat carries its
			// placeholders in every later turn, and the same notice on each
			// send told nothing new.
			const unsaid = freshNames(this.payloadNoticed, conv.id, skipped);
			if (unsaid.length) {
				ui.setStatus(t('chat.attachNoPayload').replace('{names}', () => unsaid.join(', ')));
			}
			// The NEW message's own attachments the current model cannot take
			// (an image attached before a switch to a text-only model): the
			// bubble shows them, the model never sees them — say so.
			const newMsg = conv.messages[assistantIndex - 1];
			const dropped = droppedNames(newMsg?.attachments, wireAttachments(newMsg, provider, model));
			if (dropped.length) {
				ui.setStatus(t('chat.attachNotAccepted').replace('{names}', () => dropped.join(', ')));
			}
			this.streams = {
				...this.streams,
				[conv.id]: {
					channel,
					conversationId: conv.id,
					assistantIndex,
					text: '',
					providerId: provider.id,
					mode: 'turn',
					historyChars,
					tools: [],
					segments: [],
					lastEventAt: Date.now(),
					startedAt: Date.now(),
					// The blended strip value: the calibrated estimate at turn
					// start is the base; the backend's first ANCHORED ContextSize
					// event (est0) becomes the growth reference (see turnEstimate).
					est0: null,
					estBase: this.estimateTokensOf(conv)
				}
			};
			// Name the operation in the status bar for the whole stream;
			// closeStream() retires it on every exit.
			ui.setActivity('chat', t('chat.status.generating'));

			try {
				this.unlistens[conv.id] = await listen<ChatEvent>(`chat://${channel}`, (event) => {
					const state = this.streams[conv.id];
					if (!state || state.channel !== channel) return;
					const quietSince = state.lastEventAt;
					state.lastEventAt = Date.now();
					// The call's arguments streamed as this draft: its start
					// dates the call's generation (work statistics).
					const draftBefore = state.draft;
					if (!['tool_draft', 'reasoning', 'context_size'].includes(event.payload.type)) {
						state.draft = undefined;
					}
					switch (event.payload.type) {
						case 'tool_draft':
							pushDraft(
								state,
								`tool:${event.payload.index}:${event.payload.name}`,
								event.payload.name,
								event.payload.text,
								quietSince
							);
							break;
						case 'reasoning':
							pushDraft(state, 'reasoning', null, event.payload.text, quietSince);
							break;
						case 'context_size':
							state.contextTokens = event.payload.tokens;
							// The growth reference for the blended strip value (see
							// turnEstimate) is the first ANCHORED estimate: the raw
							// chars/4 guess of round 1 runs ~2.6x high on dense
							// content, and a reference built on it sawed the strip
							// up-and-down at every turn-end re-anchor (user report
							// 2026-12-13). Until one arrives the base shows.
							if (event.payload.anchored && state.est0 == null)
								state.est0 = event.payload.tokens;
							break;
						case 'skills_short':
							// An invoked skill the turn does not carry (whole).
							{
								const names = event.payload.names.join(', ');
								ui.setStatus(t('chat.skillsShort').replace('{names}', () => names));
							}
							break;
						case 'prose_void':
							// Fabrication guard fired: the prose so far was a
							// hallucinated narration of work that never happened.
							// Drop it from the draft answer — text and prose blocks —
							// and keep everything else (tool rows, mid-turn user
							// lines): the nudged round streams on as real work.
							state.text = '';
							state.segments = state.segments.filter((s) => s.kind !== 'prose');
							break;
						case 'delta':
							// A new block after a tool: without the gap two sentences
							// would run into one.
							if (state.segments.at(-1)?.kind === 'tool' && /\S$/.test(state.text)) {
								state.text += '\n\n';
							}
							state.text += event.payload.text;
							appendProseSeg(state, event.payload.text);
							break;
						case 'tool_call': {
							const now = Date.now();
							const tool: ToolActivity = {
								name: event.payload.name,
								arguments: event.payload.arguments,
								at: now,
								...(draftBefore?.name === event.payload.name
									? { genMs: now - draftBefore.startedAt }
									: {})
							};
							state.tools.push(tool);
							state.segments.push({ kind: 'tool', tool });
							break;
						}
						case 'tool_result': {
							// Work resumed: the auto-continue pause is over.
							state.autoContinueSecs = undefined;
							// Match the oldest still-running entry with this name:
							// one round can call the same tool several times.
							const result = event.payload;
							const pending = state.tools.find(
								(t) => t.name === result.name && t.ok === undefined
							);
							if (pending) {
								pending.ok = result.ok;
								pending.detail = result.detail;
								pending.runMs = Math.max(
									0,
									Date.now() - (pending.at ?? Date.now()) - (pending.waitMs ?? 0)
								);
								if (result.change) pending.change = result.change;
							}
							break;
						}
						case 'tool_unrun': {
							// The loop ended before this call ran: it lands in the
							// log as "not run" so it never reads as a failed tool.
							const tool: ToolActivity = {
								name: event.payload.name,
								arguments: event.payload.arguments,
								ok: false,
								unrun: true,
								detail: event.payload.reason,
								at: Date.now()
							};
							state.tools.push(tool);
							state.segments.push({ kind: 'tool', tool });
							break;
						}
						case 'auto_continue':
							// The loop hit the round limit and resumes by itself
							// after a short pause; the bubble shows the pause so a
							// Stop click can catch it.
							state.autoContinueSecs = event.payload.after_secs;
							break;
						case 'context_paused':
							// The turn paused before a model call on the compaction
							// trigger: remember it so the done handler compacts and
							// auto-resumes instead of the task stalling over the limit.
							this.pausedForCompact.add(conv.id);
							break;
						case 'plan':
							state.plan = event.payload.steps;
							break;
						case 'injected': {
							// A mid-turn message joined the running turn: its line
							// shows inline in the transcript, and it rides the NEXT
							// turn's history as a real user message — flagged midTurn
							// so the list renders it inside this turn, not as a bubble.
							state.segments.push({ kind: 'user', text: event.payload.text });
							conv!.messages = [
								...conv!.messages,
								{ role: 'user', content: event.payload.text, midTurn: true }
							];
							// Retire the queued entry it was typed from: the one
							// handed to this turn with this text (see injectedIndex).
							const qi = injectedIndex(this.queued, conv!.id, event.payload.text);
							if (qi !== -1) {
								this.queued = this.queued.filter((_, i) => i !== qi);
								// Same as the flush path: an emptied queue retires
								// its status-bar notice instead of leaving it for a
								// manual close.
								if (
									!this.queued.some((q) => q.conversationId === conv!.id) &&
									ui.statusMessage === t('chat.queuedTitle')
								) {
									ui.setStatus(null);
								}
							}
							void this.persistConversations();
							break;
						}
						case 'approval_request':
							// The turn is parked in Rust until the user answers;
							// the card renders from this state (Phase 1f).
							state.waitSince = Date.now();
							state.approval = {
								id: event.payload.id,
								class: event.payload.class,
								target: event.payload.target,
								argv: event.payload.argv,
								cwd: event.payload.cwd,
								always: event.payload.always,
								forFolder: event.payload.for_folder,
								grantKind: event.payload.grant_kind,
								grantTarget: event.payload.grant_target,
								diff: event.payload.diff,
								sensitive: event.payload.sensitive,
								held: event.payload.held === true
							};
							notifyAway(t('notify.approval'), event.payload.target);
							break;
						case 'question_request':
							// The turn is parked in Rust until the user answers
							// with an option or free text (ask_user).
							state.waitSince = Date.now();
							state.question = {
								id: event.payload.id,
								title: event.payload.title ?? null,
								question: event.payload.question,
								options: event.payload.options
							};
							notifyAway(t('notify.question'), event.payload.question);
							break;
						case 'done': {
							const text = state.text;
							const chars = state.historyChars;
							const tools = state.tools;
							const segments = state.segments;
							const plan = settledPlan(state.plan, true);
							// Fabrication-guard flag (2026-12-13): zero tool rounds while
							// tools were available — the backend's round count and the
							// observed tool activity must agree (see noToolsFlag).
							const noTools = noToolsFlag(
								event.payload.tool_rounds,
								event.payload.tools_enabled,
								tools.length,
								event.payload.held_without_tools
							);
							const workMs = Date.now() - state.startedAt;
							// The next turn's estimate is calibrated on what the
							// stored history cost, not on the last round with all
							// its tool traffic (see calibrationTokens).
							const calib = calibrationTokens(state.est0, event.payload.usage?.input_tokens);
							this.closeStream(conv.id);
							void this.writeFinal(conv!, assistantIndex, text, event.payload.usage ?? null, undefined, chars, tools, segments, noTools, workMs, calib, plan);
							if (tools.some((tool) => tool.change)) {
								// Files landed in the workspace: the explorer tree must
								// show them without a manual collapse/expand.
								void ui.reloadWorkspace();
							}
							this.flushQueueFor(conv.id);
							if (this.pausedForCompact.delete(conv.id)) {
								void this.autoResumeAfterCompact(conv.id);
							}
							break;
						}
						case 'failed': {
							const text = state.text;
							const chars = state.historyChars;
							const tools = state.tools;
							const segments = state.segments;
							const plan = settledPlan(state.plan, false);
							const workMs = Date.now() - state.startedAt;
							this.closeStream(conv.id);
							void this.writeFinal(conv!, assistantIndex, text, null, event.payload.message, chars, tools, segments, undefined, workMs, undefined, plan);
							this.flushQueueFor(conv.id);
							break;
						}
					}
				});
			} catch (err) {
				// Event registration failed (webview teardown / IPC error): this turn
				// can never report back. Finalize the slot as failed instead of
				// leaving the streaming state stuck, and STOP the send: falling
				// through would spawn the backend task for a turn nobody reads,
				// holding a governor slot until the orphan ends.
				if (this.streams[conv.id]?.channel !== channel) return true;
				this.closeStream(conv.id);
				void this.writeFinal(conv, assistantIndex, '', null, String(err));
				return true;
			}
			// Stop (or deleteConversation) may have landed DURING the listen await:
			// spawning now would burn a governor slot on an orphan streaming to a
			// dead channel. The listener resolved during that await was stored
			// AFTER closeStream() unregistered it — unregister it here instead of
			// leaking one Tauri listener per occurrence.
			if (this.streams[conv.id]?.channel !== channel) {
				this.unlistens[conv.id]?.();
				delete this.unlistens[conv.id];
				return true;
			}

			try {
				// Rust assembles the enabled rule scopes (global file, the opened
				// workspace's AGENTS.md/NORN.md, this provider's instructions) into
				// the system section. With every scope off the request is omitted
				// entirely, so "disable all rules" costs no file I/O per turn.
				const allOff =
					!rules.enabled.global && !rules.enabled.project && !rules.enabled.provider;
				await chatStream(
					channel,
					// The per-conversation resolved window rides the turn so
					// the runner's mid-turn compaction guard can fire against
					// the RIGHT server (user report 2026-12-11 — a turn ran to
					// the provider's own "Context size exceeded"). No record
					// fallback here: the resolution above already folded the
					// record's window (override/probe/table) into turnWindow,
					// with FALLBACK for unknown — a raw `provider.context_window`
					// could be a stamp refused for this very model.
					{
						...provider,
						model,
						context_window: turnWindow
					},
					history,
					allOff ? null : { project_root: this.workspaceFor(conv), enabled: rules.enabled },
					this.workspaceFor(conv),
					skillNames.length > 0 ? skillNames : null,
					// Web tools: default on, narrowed by BOTH the per-conversation
					// toggle and the global Settings opt-out (either off = off).
					settings.webTools && conv.webTools !== false,
					// Command tools (Phase 1f): same narrowing; cwd is the workspace
					// root when open, the home directory otherwise. The scope key
					// makes "always allow" conversation-scoped, not turn-scoped.
					settings.commandTools && conv.execTools !== false,
					// Approval mode (per-conversation opt-in): skips the write
					// cards for this conversation.
					conv.autoApprove === true,
					// Command mode (per-conversation opt-in): manual by default.
					conv.commandAuto === true,
					conv.id,
					// Tools page endpoints: system-section note + generate_image
					// surface (user report 2026-12-10: the model kept asking
					// whether ComfyUI was reachable).
					tools.modelEndpoints(),
					// Interface language as the reply-language fallback: the
					// model's guess from the user's writing alone leaked a
					// German draft reply into an English app (user report
					// 2026-12-12).
					settings.resolvedLanguage,
					settings.answerSymbols,
					settings.sshTargets,
					conv.planMode === true,
					conv.commandConfined === true && conv.commandAuto !== true
				);
				// Stop may have landed while the invoke was in flight: the backend
				// task is spawned by the time the invoke resolves, so a second
				// cancel actually reaches it — the pre-invoke guard cannot cover
				// this window.
				if (this.streams[conv.id]?.channel !== channel) {
					void chatCancel(channel).catch(() => undefined);
				}
				// The turn now holds a governor slot: refresh the strip so the
				// counter shows it WHILE the turn runs, not only at its end.
				void this.refreshStatus();
			} catch (err) {
				// Invoke-level failure (e.g. governor rejection) before streaming.
				// Only finalize if nobody else already did (stop/done race).
				if (this.streams[conv.id]?.channel !== channel) return true;
				const text = this.streams[conv.id].text;
				this.closeStream(conv.id);
				void this.writeFinal(conv, assistantIndex, text, null, String(err));
			}
		} finally {
			this.setSending(conv.id, false);
			// The cancel flag only lives for the pre-stream window; drop it so
			// the record does not accumulate one entry per sent conversation.
			const rest = { ...this.cancelIds };
			delete rest[conv.id];
			this.cancelIds = rest;
		}
		return true;
	}

	/** Aborts the running stream of one conversation (default: the active
	 *  one); partial text stays as the final answer. */
	async stop(conversationId?: string): Promise<void> {
		const id = conversationId ?? this.activeId;
		if (id === null) return;
		// Stop ends the pause→compact→resume intent: a turn that paused but
		// whose `done` never arrives (the stream closes here) would otherwise
		// leave a stale marker — the NEXT completed turn's done handler would
		// fire an unrequested auto-resume (unconditional compaction + a resume
		// turn in a conversation the user believes they stopped).
		this.pausedForCompact.delete(id);
		const state = this.streams[id];
		if (!state) {
			// No stream yet: a send in its pre-stream phase is cancelled by
			// request — send() checks the flag after the await. A compaction
			// retry handoff (no stream between two summary attempts) and a
			// pending auto-resume (awaits before compact() marks anything) are
			// cancelled the same way: the pending work checks the flag — and
			// gets the same visible "compaction cancelled" note the streaming
			// branch shows, so the user action is never silent.
			if (this.sendingIds[id] === true) this.cancelIds = { ...this.cancelIds, [id]: true };
			if (this.compactingIds.has(id) || this.resumePendingIds.has(id)) {
				this.error = t('chat.compactCancelled');
				this.errorPersistent = false;
				this.cancelIds = { ...this.cancelIds, [id]: true };
			}
			return;
		}
		// Claim finalization synchronously *before* awaiting: a `done` event or a
		// second Stop click must not write over this result.
		const { text, conversationId: streamConvId, assistantIndex, mode, segments } = state;
		const workMs = Date.now() - state.startedAt;
		const plan = settledPlan(state.plan, false);
		const tools = state.tools.map((tool) =>
			tool.ok === undefined ? { ...tool, ok: false, detail: 'cancelled' } : tool
		);
		// The assistant slot OBJECT, captured before the cancel await below: a new
		// send during that await can re-index conv.messages, so the deferred
		// writeFinal must resolve the slot by identity, not the captured index.
		const convAtStop = this.conversations.find((c) => c.id === streamConvId);
		const assistantSlot = convAtStop?.messages[assistantIndex];
		// Claim the compaction deferred synchronously too: a new compaction during
		// the cancel await would overwrite the field, and resolving the
		// *then-current* resolver would cancel the wrong compaction.
		const claimedCompactResolve = mode === 'compact' ? (this.compactResolves[id] ?? null) : null;
		delete this.compactResolves[id];
		// Stop cancels on purpose: THIS conversation's queued messages go with it,
		// they are not resent after an interrupted turn.
		this.queued = this.queued.filter((q) => q.conversationId !== id);
		this.closeStream(id);
		if (mode === 'compact') {
			// Compaction aborted: the history is untouched and the waiting send()
			// aborts the whole turn. The effects land synchronously, BEFORE the
			// cancel await below: writing the error after the await would
			// attribute a stale "compaction cancelled" message to a new, healthy
			// turn.
			this.error = t('chat.compactCancelled');
			claimedCompactResolve?.(true);
		}
		await chatCancel(state.channel).catch(() => undefined);
		// The aborted stream releases its governor slot: the strip must show
		// the freed slot right away, not at the next provider switch.
		void this.refreshStatus();
		if (mode === 'compact') return;
		const conv = this.conversations.find((c) => c.id === streamConvId);
		if (!conv) return;
		// Identity, not the captured index: compaction during the await may have
		// re-indexed the history; indexOf -1 = the slot was replaced away —
		// nothing left to finalize.
		const idx = assistantSlot ? conv.messages.indexOf(assistantSlot) : -1;
		if (idx !== -1)
			void this.writeFinal(conv, idx, text, null, 'cancelled', undefined, tools, segments, undefined, workMs, undefined, plan);
	}

	/** "Send now" on a waiting message of the active conversation: stops the
	 *  running turn and sends the message as its own turn. What else waits
	 *  there follows after it. What the stopped turn did so far stays. */
	async sendNow(index: number): Promise<void> {
		const id = this.activeId;
		if (id === null) return;
		const taken = takeForSendNow(this.queued, id, index);
		if (!taken) return;
		// The stop is the user's next message, not a cancel to point at. Set
		// before the stop, which finalizes this slot and keeps its fields.
		const stream = this.streams[id];
		const conv = this.conversations.find((c) => c.id === id);
		if (stream?.mode === 'turn' && conv) {
			conv.messages = conv.messages.map((m, i) =>
				i === stream.assistantIndex ? { ...m, sentOver: true } : m
			);
		}
		// Stop drops the conversation's queue, this entry with it.
		await this.stop(id);
		// The send claims the conversation before its first await, so the
		// others are back in the queue before anything could flush them.
		const sending = this.send(taken.entry.text, taken.entry.attachments, id);
		this.queued = [...this.queued, ...taken.rest];
		await sending;
	}

	/** Detaches one stream's event listener and marks it finished. The
	 *  status-bar "working" signal clears only when the LAST stream ends, so
	 *  no exit path can leave a stuck indicator or cut a sibling's signal. */
	private closeStream(id: string): void {
		const un = this.unlistens[id];
		delete this.unlistens[id];
		const next = { ...this.streams };
		delete next[id];
		this.streams = next;
		if (Object.keys(next).length === 0) ui.setActivity('chat', null);
		void un?.();
	}

	/** The persisted transcript split for a settled turn: only turns that
	 *  actually had process activity (tool rows or mid-turn user lines) carry
	 *  segs — a pure prose answer renders as one bubble either way. Tool rows
	 *  store their index into the message's tools array, which was pushed in
	 *  the same order as the segments. */
	private static msgSegs(segments: StreamSeg[] | undefined): MsgSeg[] | undefined {
		if (!segments?.length) return undefined;
		if (!segments.some((s) => s.kind !== 'prose')) return undefined;
		let ti = 0;
		const out: MsgSeg[] = [];
		for (const s of segments) {
			if (s.kind === 'prose') out.push({ kind: 'p', text: stripSuggestion(s.text), at: s.at });
			else if (s.kind === 'tool') {
				out.push({ kind: 't', index: ti });
				ti += 1;
			} else out.push({ kind: 'u', text: s.text });
		}
		return out;
	}

	/** Takes back what a turn did to one file. */
	async undoChange(message: ChatMsg, fullPath: string): Promise<void> {
		const mine = (message.tools ?? []).flatMap((tool) =>
			tool.change?.full_path === fullPath ? [tool.change] : []
		);
		const first = mine[0];
		if (!first) return;
		const done =
			first.backup === null
				? await ui.deleteEntry(fullPath)
				: await ui.restoreVersion(fullPath, first.backup);
		if (!done) return;
		for (const change of mine) change.undone = true;
		void this.persistConversations();
		void ui.reloadWorkspace();
	}

	/** Writes the final assistant message; single writer per turn.
	 *  `historyChars` (the chars sent this turn) plus a reported
	 *  `input_tokens` re-anchor the token estimate for the next turn;
	 *  `calibTokens` replaces that count when the caller knows what the
	 *  history alone cost (a turn with tool rounds).
	 *  `noTools` marks a turn that ended with zero tool calls while
	 *  tools were available (fabrication guard): the bubble carries
	 *  the "no tool use" mark.
	 *  Async: the final persist is awaited so the error precedence below
	 *  knows whether the write landed; callers fire and forget. */
	private async writeFinal(
		conv: Conversation,
		assistantIndex: number,
		text: string,
		usage: Usage | null,
		failure?: string,
		historyChars?: number,
		tools?: ToolActivity[],
		segments?: StreamSeg[],
		noTools?: boolean,
		workMs?: number,
		calibTokens?: number | null,
		plan?: PlanStep[]
	): Promise<void> {
		const segs = ChatStore.msgSegs(segments);
		const suggestions = failure ? [] : findSuggestions(text);
		const suggestion = suggestions[0] ?? null;
		// Spread keeps the model stamp (and role) the slot was created with.
		conv.messages = conv.messages.map((m, i) =>
			i === assistantIndex
				? {
						...m,
						content: stripSuggestion(text),
						failed: failure,
						...(suggestion ? { suggestion } : {}),
						...(suggestions.length > 1 ? { suggestions } : {}),
						...(tools?.length ? { tools } : {}),
						...(noTools ? { noTools: true } : {}),
						...(workMs !== undefined && workMs > 0 ? { workMs } : {}),
						...(segs ? { segs } : {}),
						...(plan ? { plan } : {})
					}
				: m
		);
		conv.usage = usage ?? conv.usage;
		const baseTokens = calibTokens ?? usage?.input_tokens;
		if (baseTokens != null && historyChars !== undefined) {
			conv.contextBaseline = { tokens: baseTokens, chars: historyChars };
		}
		conv.updatedAt = Date.now();
		if (failure !== 'cancelled') {
			notifyAway(t(failure ? 'notify.failed' : 'notify.done'), conv.title);
		}
		// persistConversations may set a quota error — a persistent state
		// problem (the history is NOT saved) that must survive this turn.
		const saved = await this.persistConversations();
		if (failure) {
			if (failure !== 'cancelled' && saved) {
				// The persist JUST failed: its "history could not be saved" error is
				// the more urgent fact and must not be overwritten by the turn
				// error; the failure stays visible in the bubble either way.
				this.error = failure;
				this.errorPersistent = false;
			}
		} else if (!this.errorPersistent) {
			// A successful turn clears one-turn errors: a compaction failure the
			// turn survived must not linger next to a completed answer.
			// Persistent errors (quota, "still near the limit") stay until a
			// later send supersedes them.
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

	/** Generation counter for refreshStatus: overlapping calls can resolve out
	 *  of order, and a stale call must not overwrite the newer status/window. */
	private statusGen = 0;
	/** The in-flight refresh, so send() can await it before reading the
	 *  window (a switch's refresh may still be running when the user
	 *  sends). Never rejects — the inner refresh catches everything. */
	private statusInflight: Promise<void> | null = null;

	refreshStatus(): Promise<void> {
		this.statusInflight = this.refreshStatusInner();
		return this.statusInflight;
	}

	/** Live /slots pool occupancy for a provider (Phase 1c), cached for
	 *  SLOT_USAGE_TTL_MS so a provider switch followed by a send does not
	 *  query the server twice; overlapping refreshes share ONE in-flight
	 *  request per provider+base_url. Only local openai_compat records can
	 *  carry a measurement (Rust skips cloud kinds without a network call).
	 *  Never throws: a failed probe is "no measurement" (null), and the null
	 *  is cached for the TTL so a dead endpoint is not retried on every
	 *  refresh. A caller waits at most SLOT_USAGE_WAIT_MS for the probe (the
	 *  status refresh runs inside send()'s await path); a timed-out probe
	 *  keeps running in the background and fills the cache for the next
	 *  refresh. */
	private slotUsageFor(p: Provider): Promise<SlotUsage | null> {
		if (p.kind !== 'openai_compat') return Promise.resolve(null);
		const key = `${p.id}\u0000${p.base_url ?? ''}`;
		const hit = this.slotUsageCache.get(key);
		if (hit && Date.now() - hit.at < SLOT_USAGE_TTL_MS) return Promise.resolve(hit.usage);
		let run = this.slotUsageInflight.get(key);
		if (!run) {
			run = (async (): Promise<SlotUsage | null> => {
				let usage: SlotUsage | null = null;
				try {
					const measured = await probeSlotUsage(p);
					if (measured?.recognized) usage = measured;
				} catch {
					usage = null;
				}
				this.slotUsageCache.set(key, { at: Date.now(), usage });
				this.slotUsageInflight.delete(key);
				return usage;
			})();
			this.slotUsageInflight.set(key, run);
		}
		// The shared request outlives the race and fills the cache for later
		// refreshes; this caller just gets "no measurement" on timeout.
		let timer: ReturnType<typeof setTimeout> | undefined;
		const wait = new Promise<null>((resolve) => {
			timer = setTimeout(() => resolve(null), SLOT_USAGE_WAIT_MS);
		});
		// Clear the loser timer when the shared probe settles: otherwise a
		// fast-resolving probe leaves its timeout timer (and closure) alive
		// for the full wait — one per cache-miss refresh.
		void run.then(
			() => clearTimeout(timer),
			() => clearTimeout(timer)
		);
		return Promise.race([run, wait]);
	}

	/** The conversation's OWN wire window (2d): resolved for the provider+model
	 *  its history goes to, slot-adjusted, with the conversation's own estimate
	 *  feeding the free-pool cap. send() (background flushes, or an active
	 *  window that does not provably belong to the turn) and
	 *  autoResumeAfterCompact BOTH go through this — duplicating the resolution
	 *  is how the two paths would silently diverge and re-open the cross-chat
	 *  window mismatch. Resolution is pure IPC; the slot probe is TTL-cached,
	 *  capped for the caller and skipped when no adjustment can apply. */
	private async windowForConversation(
		conv: Conversation,
		provider: Provider,
		model: string
	): Promise<number> {
		// The two lookups are independent: run them together — this sits on
		// the user-visible turn-start path (background flush, auto-resume).
		const [resolved, usage] = await Promise.all([
			resolveContextWindow(provider, model).catch(() => null),
			this.slotAdjustable(provider) ? this.slotUsageFor(provider) : Promise.resolve(null)
		]);
		return this.effectiveContextWindow(resolved, provider, usage, this.estimateTokensOf(conv));
	}

	/** True when the resolved ACTIVE window provably belongs to this turn's
	 *  provider+model. The same model name can be served from two servers
	 *  with different real windows, and a provider/model switch landing
	 *  during send()'s status await stamps the window for the NEW pair. Both
	 *  gates that read this.contextWindow (the pre-turn compaction gate and
	 *  the turn-window gate) go through this — two hand-copied guards are
	 *  how the cross-chat window mismatch re-opens. */
	private windowMatchesTurn(conv: Conversation, provider: Provider, model: string): boolean {
		return (
			this.active?.id === conv.id &&
			this.activeProvider?.id === provider.id &&
			this.windowModel === model &&
			this.windowProviderId === provider.id
		);
	}

	/** True when a provider record could carry a slot-usage adjustment at all
	 *  (the same guards effectiveContextWindow applies, minus the
	 *  resolved-value comparison, which needs the resolution result). Gates
	 *  the /slots probe so records whose measurement could never apply — a
	 *  manual override, an unprobed window or slot count — never pay for the
	 *  round trip; a black-holing endpoint would otherwise tax every send
	 *  inside the TTL window for nothing. */
	private slotAdjustable(p: Provider): boolean {
		return (
			p.kind === 'openai_compat' &&
			p.context_window_probed === true &&
			p.slots_probed === true &&
			p.context_window != null &&
			p.slots_total != null &&
			p.slots_total >= 1
		);
	}

	/** Effective context window for the compaction trigger (Phases 1c/1d):
	 *  the resolved window, adjusted by the server's REAL pool occupancy when
	 *  the window came from a llama.cpp probe. The adjustment assumes ONE
	 *  dynamic KV pool shared by all sequences (--kv-unified; the launch
	 *  flags were verified live 2026-12-13 AND the mode is now verified per
	 *  measurement against the per-slot n_ctx /slots reports — plan 3e, see
	 *  the gate below): a static n_ctx/np split would make the reconstruction
	 *  over-budget, so such servers keep the static posture. On unified
	 *  servers the static split the probe caches is over-conservative — but
	 *  other apps' busy or RETAINED sequences take pool space the current
	 *  conversation cannot safely use. Two caps, the smaller wins:
	 *  1. EVEN SHARE — pool / effective, where effective is the more
	 *     conservative of (a) the app's own governor baseline (mirrors
	 *     runner.rs `governor_cap`: floor(slots × 0.75) — the app never runs
	 *     more concurrent streams) and (b) the slots actually holding the
	 *     pool (busy OR idle-retained). Assumes the pool splits evenly.
	 *  2. FREE POOL — pool − (tokens held by OTHERS). tokens_held includes
	 *     the conversation's OWN retained sequence (it IS the context being
	 *     budgeted), so its estimate (`ownEstimate`) is added back; without
	 *     this cap a few slots holding very large sequences beat the even
	 *     share (another app retaining 200k of a 262k pool leaves 62k free,
	 *     not the 87k an even split of 3 would suggest). The add-back assumes
	 *     the sequence IS retained — after a server restart or KV eviction it
	 *     is not, and the window over-credits by the estimate (accepted
	 *     trade-off: not checkable from /slots, and bounded by one
	 *     conversation's own size).
	 *  A user override is never adjusted: the adjustment applies only when
	 *  the record's window AND slot count are probe-cached
	 *  (context_window_probed / slots_probed) and the resolved value still
	 *  equals the record's (a stamp-refused window does not). The result
	 *  stays inside [min(FALLBACK floor, pool), pool] — the floor may never
	 *  RAISE a window above a small server's real pool — and pool = the
	 *  cached per-slot window × slots_total reconstructs the server-wide
	 *  n_ctx. Under total saturation (other apps hold nearly the whole pool)
	 *  the floor CAN exceed the truly free space: an accepted posture —
	 *  compaction cannot free other apps' retained tokens, so a window near
	 *  zero would only livelock compaction every turn, while the floor keeps
	 *  the trigger armed and a visible overflow error beats silent eviction. */
	private effectiveContextWindow(
		resolved: number | null,
		p: Provider,
		usage: SlotUsage | null,
		ownEstimate: number = this.estimatedTokens
	): number {
		const base = resolved ?? FALLBACK_CONTEXT_WINDOW;
		// Locals, not the helper alone: TS cannot narrow the record's optional
		// fields across a function call, and the formula below needs both.
		const recordWindow = p.context_window;
		const recordSlots = p.slots_total;
		if (
			usage === null ||
			recordWindow == null ||
			recordSlots == null ||
			recordSlots < 1 ||
			!this.slotAdjustable(p) ||
			resolved !== recordWindow
		) {
			return base;
		}
		// Pool-mode verification (plan 3e): the formula reconstructs the
		// server-wide n_ctx as window × slots — valid only when the server
		// shares ONE dynamic KV pool (--kv-unified). Against a static split,
		// every sequence is hard-capped at the per-slot window and the
		// reconstructed pool over-budgets a single sequence by the slot
		// count. /slots carries the mode signal: the per-slot n_ctx equals
		// the server-wide total on unified servers and the per-slot split on
		// static ones (the same integer division the probe used), so anything
		// at or below the resolved per-slot window — or unverifiable on a
		// multi-slot record — refuses the adjustment and keeps the static
		// posture. A single-slot record needs no check: pool = window, and
		// the formula is bounded by it either way.
		if (recordSlots > 1 && (usage.slot_ctx === null || usage.slot_ctx <= recordWindow)) {
			return base;
		}
		const pool = recordWindow * recordSlots;
		const governor = Math.max(1, Math.floor(recordSlots * 0.75));
		const effective = Math.max(governor, usage.slots_used);
		const evenShare = Math.floor(pool / effective) - COMPACT_BUFFER_TOKENS;
		const freePool = pool - usage.tokens_held + ownEstimate - COMPACT_BUFFER_TOKENS;
		const budget = Math.min(evenShare, freePool);
		return Math.max(Math.min(FALLBACK_CONTEXT_WINDOW, pool), Math.min(pool, budget));
	}

	private async refreshStatusInner(): Promise<void> {
		const gen = ++this.statusGen;
		const provider = this.activeProvider;
		if (!provider) {
			this.status = null;
			this.contextWindow = null;
			this.windowIsFallback = false;
			this.windowModel = null;
			this.windowProviderId = null;
			return;
		}
		// The three IPC calls are independent: run them together instead of
		// three sequential awaits. The model is captured here and stamped with
		// the window it was resolved for, so send() can verify the match.
		const model = this.activeModel ?? provider.model;
		const [status, window, usage] = await Promise.all([
			chatStatus(provider).catch(() => null),
			// Context window for the compaction trigger: override (or cached
			// probe value) on the record, else the heuristic table. Pure IPC,
			// no network — safe on every provider/model change.
			resolveContextWindow(provider, model).catch(() => null),
			// Live pool occupancy (Phase 1c): ONLY probed for records whose
			// measurement could apply (slotAdjustable) — an override or an
			// unprobed record discards it anyway, and probing a black-holing
			// endpoint would tax every send inside the TTL window. TTL-cached
			// and never throwing — null = no measurement, static posture.
			this.slotAdjustable(provider) ? this.slotUsageFor(provider) : Promise.resolve(null)
		]);
		if (gen !== this.statusGen) return;
		this.status = status;
		// A null resolved window means "unknown" (self-hosted server the probe
		// never reached). Fall back to the conservative floor so the compaction
		// trigger stays armed instead of silently disarming — the disarmed path is
		// the context-overflow hallucination. The flag drives the warning and the
		// auto-probe's "still worth probing" check. The slot-usage adjustment
		// (Phases 1c/1d) only ever narrows or lifts a PROBE-derived window;
		// overrides and unknowns pass through untouched.
		this.contextWindow = this.effectiveContextWindow(window, provider, usage);
		this.windowIsFallback = window === null;
		this.windowModel = model;
		this.windowProviderId = provider.id;
	}

	/** Context fill for display: the running turn shows the BLENDED
	 *  estimate (calibrated base + the backend's growth since its first
	 *  event, see turnEstimate), else the history estimate. The raw
	 *  backend number alone jumped DOWN at turn end (uncalibrated chars/4
	 *  guess -> calibrated anchor) and read as lost content. */
	get contextTokens(): number {
		const stream = this.activeStream;
		if (!stream) return this.estimatedTokens;
		return turnEstimate(stream.estBase, stream.est0, stream.contextTokens, this.estimatedTokens);
	}

	/** Estimated context tokens of the active conversation: the backend's
	 *  reported `input_tokens` of the last turn (calibration anchor) plus a
	 *  chars/4 estimate of everything added since. The anchor includes the
	 *  system/rules section while `chars` counts messages only, so the estimate
	 *  runs high by the system-prompt size — the safe direction (the window is
	 *  the TOTAL the request occupies). */
	get estimatedTokens(): number {
		const conv = this.active;
		return conv ? this.estimateTokensOf(conv) : 0;
	}

	/** Single-entry memo for the estimate: every streaming render re-evaluates
	 *  the estimate getters, and each would run a full O(history) reduce. The
	 *  key is O(1) to check — the messages array, the calibration anchor and
	 *  the last message's length. Streaming deltas accumulate on the streaming
	 *  state, not the messages, so mid-turn renders hit the memo. */
	private estMemo: {
		msgs: ChatMsg[];
		base: Conversation['contextBaseline'];
		tailLen: number;
		value: number;
	} | null = null;

	/** Token estimate for ONE conversation: the compaction guard must not mix
	 *  the new active conversation's state into the old one's decision (the
	 *  user may switch chats during send()'s status await). */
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

	/** True when the resolved window is the conservative FALLBACK, not a real
	 *  probe/override/table value: the provider exists but its true window is
	 *  unknown. Compaction is still armed (the floor keeps the trigger live), but
	 *  the strip must warn that the limit is a guess and point at Test/override. */
	get contextWindowIsFallback(): boolean {
		return this.windowIsFallback;
	}

	/** True when the estimate crosses the auto-compaction trigger (needs a
	 *  known window; unknown window = estimate-only display). */
	get compactThresholdReached(): boolean {
		const w = this.contextWindow;
		return w !== null && this.estimatedTokens >= Math.floor(w * COMPACT_TRIGGER_RATIO);
	}

	/** Whether auto-compaction should run before the next turn: the trigger is
	 *  crossed AND the history grew enough since the last attempt — the margin
	 *  is the re-fire guard so a summary that freed little space does not make
	 *  every turn pay for another compaction turn. */
	private compactDue(conv: Conversation): boolean {
		const w = this.contextWindow;
		if (w === null) return false;
		// At most ONE in-context message can never be compacted: the keep loop
		// always keeps the newest message, so nothing could be replaced. Once a
		// second in-context message exists, the older one becomes replaceable.
		// (Superseded messages don't count — already out of context.)
		if (conv.messages.filter((m) => !m.superseded).length <= 1) return false;
		const est = this.estimateTokensOf(conv);
		if (est < Math.floor(w * COMPACT_TRIGGER_RATIO)) return false;
		const last = conv.lastCompactTokens;
		// Above the backend pause ratio the re-fire margin must not hold the
		// compaction back: the turn would pause anyway, and a send that
		// skipped compaction here is the resume-into-over-100%-context path
		// (user report 2026-12-16). The cycle stop keeps this from paying a
		// summary turn on every send: once a compaction STILL left the
		// estimate at/above the pause ratio, later sends wait for the margin
		// like everyone else.
		if (est >= w * CONTEXT_PAUSE_RATIO) {
			return last == null || last < w * CONTEXT_PAUSE_RATIO;
		}
		return last == null || est >= last + w * COMPACT_RE_FIRE_MARGIN_RATIO;
	}

	/** True when the NEXT send will actually compact: threshold crossed AND the
	 *  re-fire guard allows it. The strip warning uses this, not the raw
	 *  threshold, so it never promises a compaction that will not run. */
	get compactPending(): boolean {
		const conv = this.active;
		return conv !== undefined && this.compactDue(conv);
	}

	// -- auto-compaction -------------------------------------------------------

	/** Summarizes the conversation history in place. Runs as a real model turn
	 *  on its own channel — same governor, cancellation and rules delivery as a
	 *  normal turn. `'success'` replaced the history; `'failed'` left it
	 *  untouched (the caller proceeds with the original); `'cancelled'` means
	 *  Stop won — the caller must abort the whole send. */
	/** One snapshot of a conversation's current history. Returns null when it
	 *  failed: the caller decides whether that is fatal (a restore's safety
	 *  net) or merely visible (an automatic pre-compaction capture). */
	async snapshot(conv: Conversation, auto: boolean): Promise<CheckpointInfo | null> {
		try {
			// The persisted view strips binary payloads, like localStorage, so a
			// snapshot never carries session-only bytes.
			const view = toPersistedConversations([conv])[0].messages;
			return await checkpointCreate({
				conversationId: conv.id,
				id: newId(),
				auto,
				messages: view
			});
		} catch (err) {
			this.error = `${t('chat.checkpointFailed')}: ${String(err)}`;
			return null;
		}
	}

	async checkpointsFor(conversationId: string): Promise<CheckpointInfo[]> {
		try {
			return await checkpointList(conversationId);
		} catch {
			return [];
		}
	}

	async deleteCheckpoint(conversationId: string, id: string): Promise<boolean> {
		try {
			await checkpointDelete(conversationId, id);
			return true;
		} catch (err) {
			this.error = `${t('chat.checkpointFailed')}: ${String(err)}`;
			return false;
		}
	}

	/** Rewinds a conversation to one of its checkpoints. The rewind is itself
	 *  reversible: the current history is snapshotted first, and a failed
	 *  safety snapshot aborts the restore instead of making it one-way. */
	async restoreCheckpoint(conversationId: string, id: string, files = false): Promise<boolean> {
		const conv = this.conversations.find((c) => c.id === conversationId);
		if (!conv) return false;
		// A rewind during a running turn collides with writeFinal's
		// index-based write-back into the very array being replaced.
		if (this.streams[conversationId] !== undefined) {
			this.error = t('chat.restoreBusy');
			return false;
		}
		// Safety net first: the rewind is itself reversible.
		if ((await this.snapshot(conv, true)) === null) return false;
		// The safety snapshot awaits IPC; a turn may have started in between.
		if (this.streams[conversationId] !== undefined) {
			this.error = t('chat.restoreBusy');
			return false;
		}
		let raw: unknown;
		try {
			raw = await checkpointRead(conversationId, id);
		} catch (err) {
			this.error = `${t('chat.checkpointFailed')}: ${String(err)}`;
			return false;
		}
		if (!Array.isArray(raw)) return false;
		// Same attachment repair as the load path: a hand-edited or corrupt
		// doc must not inject malformed attachment entries the send/render
		// paths deref.
		const messages = raw
			.filter((m): m is ChatMsg => isWellFormedMessage(m))
			.map((m) =>
				attachmentsWellFormed(m.attachments)
					? m
					: { ...m, attachments: sanitizeAttachments(m.attachments) }
			);
		if (messages.length === 0) {
			this.error = t('chat.restoreEmpty');
			return false;
		}
		// With files: what the turns after the checkpoint wrote goes back too.
		// Each file's current version is kept first, so this can be undone
		// from the explorer like any other write.
		const back = files ? filesToRewind(conv.messages, messages) : [];
		conv.messages = messages;
		if (back.length > 0) {
			try {
				const failed = await fileBackupRewind(
					back.map((f) => ({ path: f.fullPath, backup: f.backup }))
				);
				if (failed.length > 0) {
					this.error = `${t('chat.rewindFilesFailed')}: ${failed.join('; ')}`;
				}
				ui.setStatus(
					t('chat.filesRewound').replace('{n}', String(back.length - failed.length)),
					'ok'
				);
			} catch (err) {
				this.error = `${t('chat.rewindFilesFailed')}: ${String(err)}`;
			}
		}
		conv.updatedAt = Date.now();
		// The compaction anchors describe the OLD history; nulling them drops
		// the trigger back to raw chars/4, which errs toward compacting early.
		conv.contextBaseline = null;
		conv.lastCompactTokens = null;
		// The conversation LIST key, not the active-id key: the rewind must
		// survive a restart.
		void this.persistConversations();
		return true;
	}

	/** Context-paused turn: compact, then continue the task by itself. The
	 *  BACKEND pause is the authoritative signal that space is needed — the
	 *  frontend re-fire margin (COMPACT_RE_FIRE_MARGIN_RATIO) does NOT gate
	 *  this path: gating on compactDue() here would livelock (the margin
	 *  still holds right after a pause, so compaction would be skipped and
	 *  the resume would pause again). Compaction runs unconditionally when
	 *  auto-compact is on; a failed compaction or a Stop click leaves the
	 *  turn stopped for a manual resume. */
	private async autoResumeAfterCompact(convId: string): Promise<void> {
		const conv = this.conversations.find((c) => c.id === convId);
		if (!conv || this.cancelIds[convId]) return;
		// The conversation's OWN provider, not the active chat's: a background
		// conversation paused mid-turn must summarize under the provider its
		// history was built for (2e — the "switching between chats" defect).
		const provider = this.providerFor(conv);
		if (!provider) return;
		const model = this.modelFor(conv, provider) ?? provider.model;
		if (conv.autoCompact === false) {
			// Auto-compact off: never touch the history without opt-in — and
			// resuming would only re-pause at the same threshold, livelocking
			// the turn (each cycle appends a resume message and burns a slot).
			// The status strip already says auto-compaction is off for this
			// chat; the turn stays stopped for a manual decision.
			return;
		}
		// The conversation's OWN window (2d), not the active chat's: the active
		// window can belong to a different provider/model, and a background
		// conversation must budget its keep tail, summary cap and pause level
		// against the server its history goes to. Resolution is pure IPC (no
		// network); the slot probe is TTL-cached, capped for this caller and
		// skipped when no adjustment can apply. The OWN-conversation estimate
		// feeds the free-pool cap. The whole pre-compaction phase is marked
		// resumePending: a Stop click during these awaits cancels the resume
		// (stop() arms cancelIds; the check below honours it).
		this.resumePendingIds.add(convId);
		try {
			if (this.cancelIds[convId]) return;
			const convWindow = await this.windowForConversation(conv, provider, model);
			if (this.cancelIds[convId]) return;
			// The error state BEFORE compact() runs: its pre-check may leave an
			// informational "history already fits the keep budget" note, which
			// the resume-below branch below clears again when the task continues.
			const errBeforeCompact = this.error;
			const outcome = await this.compact(conv, provider, model, convWindow);
			if (outcome === 'success') {
				// Cycle guard: a compaction that STILL leaves the estimate at or above
				// the backend pause level cannot free the resumed turn — it would pause
				// again and re-enter this path forever (the system/rules section alone
				// can eat the window; Phase 3a caps that). Stop; applyCompact already
				// surfaced the persistent near-limit warning.
				if (
					convWindow > 0 &&
					conv.lastCompactTokens != null &&
					conv.lastCompactTokens >= convWindow * CONTEXT_PAUSE_RATIO
				) {
					// Same stranding guard as the failed compaction below.
					this.flushQueueFor(convId);
					return;
				}
			} else if (
				outcome === 'failed' &&
				safeToResumeWithoutCompact(
					this.estimateTokensOf(conv),
					convWindow,
					CONTEXT_PAUSE_RATIO
				)
			) {
				// The pause pressure lived in the paused turn's IN-MEMORY tool
				// traffic — tool rounds are never persisted as messages, so the
				// persisted history is far smaller than what the backend paused
				// on — and the fresh estimate of that history sits below the
				// pause level: a fresh turn cannot re-pause. Resume WITHOUT
				// compaction instead of ending the task silently (user report
				// 2026-12-18: a 61-round build turn paused at 85%, the
				// persisted history fit the keep budget, compaction refused,
				// and the phase stopped mid-work with no finishing message).
				// A 'cancelled' outcome never reaches here — stop() owns it.
				this.error = errBeforeCompact;
			} else {
				// The queue-stranding path: send() queued messages while the
				// compaction stream was up ("the resume's done flushes them"),
				// and a failed resume never sends. Flush now — each queued
				// message becomes its own turn (it may pause and re-enter this
				// path; bounded by the queue length and the cycle guard). The
				// fresh estimate is still at/above the pause level (or the
				// window is unknown): resuming would pause again and cycle.
				this.flushQueueFor(convId);
				return;
			}
		} finally {
			this.resumePendingIds.delete(convId);
			this.releaseCancelFlag(convId);
		}
		// The conversation can be deleted and a new turn can start while the
		// compaction runs: re-check both before resuming.
		if (!this.conversations.some((c) => c.id === convId)) return;
		if (this.streams[convId] || this.cancelIds[convId]) return;
		await this.send(AUTO_RESUME_TEXT, [], convId);
	}

	private async compact(
		conv: Conversation,
		provider: Provider,
		model: string,
		window: number | null
	): Promise<'success' | 'failed' | 'cancelled'> {
		// ONE compaction per conversation, and never while ANY stream runs:
		// a queue-flush send can race autoResumeAfterCompact here (both fire
		// off one paused turn's done), and a second compactAttempt would
		// overwrite the running stream + resolver — the first loop's `finished`
		// await would hang forever with its backend task orphaned. Whoever got
		// here first owns the conversation; this caller proceeds without a
		// compaction (a later pause re-triggers the path).
		if (this.compactingIds.has(conv.id) || this.streams[conv.id] !== undefined) {
			return 'failed';
		}
		// The window this compaction budgets against, CAPTURED up front: the
		// caller passes the conversation's own resolved window (send(): the
		// active one its gate just verified; autoResume: the per-conversation
		// one), so a provider/conversation switch or a status refresh landing
		// mid-stream cannot resize the keep budget or the summary turn's pause
		// threshold underneath a payload already composed for the old window.
		const windowAtCompact = window ?? 0;
		// Pre-check: when the WHOLE history already fits the keep budget,
		// applyCompact would replace nothing — the window pressure comes from
		// the system/rules section, which compaction cannot shrink. Skip the
		// summary turn and surface the actionable warning instead.
		if (windowAtCompact > 0) {
			const keepBudgetChars = Math.floor(windowAtCompact * COMPACT_KEEP_RATIO * CHARS_PER_TOKEN);
			// In-context chars only: superseded messages never reach the model,
			// so they cannot create window pressure.
			const totalChars = inContextChars(conv.messages);
			if (totalChars <= keepBudgetChars) {
				// The pressure lives in the calibration baseline — it counted
				// the previous turn's transient tool results, which are not in
				// the history compaction could replace. Re-anchor the baseline
				// to the real payload so the trigger reflects the NEXT turn,
				// and keep the note informational: a persistent red error used
				// to block the conversation over a number that was already
				// stale (user report 2026-12-11).
				this.error = t('chat.compactNoRoom');
				this.errorPersistent = false;
				conv.contextBaseline = {
					tokens: Math.floor(totalChars / CHARS_PER_TOKEN),
					chars: totalChars
				};
				this.anchorCompactAttempt(conv);
				return 'failed';
			}
		}

		// Rewind safety net (Phase 3e): the pre-compaction history is captured
		// before the summary replaces it — only once the pre-check decided a
		// summary turn runs at all, so a "fits already" exit leaves no point
		// behind. A failed capture surfaces as an error but never blocks the
		// compaction.
		void this.snapshot(conv, true);
		// One summary turn per attempt. A turn the BACKEND PAUSED mid-summary
		// (Phase 2b) never produced a summary — its partial text must not be
		// applied — and is retried ONCE with only the replaceable portion of
		// the history (everything older than the keep budget): that payload
		// sits ~keep-budget tokens under the one that just paused, so it stays
		// under the backend pause threshold. A second pause stops here: the
		// history is untouched and the error says what to do.
		let smallerHistory = false;
		this.compactingIds.add(conv.id);
		try {
			for (let attempt = 1; attempt <= 2; attempt++) {
				// Stop may have landed while the previous attempt wound down
				// (between attempts there is no stream for stop() to claim):
				// the retry must not spawn a summary task after a Stop click.
				if (this.cancelIds[conv.id]) return 'cancelled';
				const outcome = await this.compactAttempt(
					conv,
					provider,
					model,
					windowAtCompact,
					smallerHistory
				);
				if (outcome === 'success' || outcome === 'cancelled') return outcome;
				if (outcome === 'paused' && attempt === 1) {
					smallerHistory = true;
					continue;
				}
				if (outcome === 'paused') this.error = t('chat.compactPaused');
				// Anchor the re-fire guard on failed/empty/paused attempts too: a
				// persistently failing compaction must not re-run on every turn.
				this.anchorCompactAttempt(conv);
				return 'failed';
			}
			return 'failed';
		} finally {
			this.compactingIds.delete(conv.id);
			this.releaseCancelFlag(conv.id);
		}
	}


	/** ONE summary turn: streams the summary, applies it on a clean `done`,
	 *  and reports how the attempt ended. `paused` = the backend paused the
	 *  turn mid-summary — the partial text is NOT a summary and is never
	 *  applied; the caller decides on the smaller-history retry.
	 *  `smallerHistory` limits the summarized payload to the replaceable
	 *  portion (the keep boundary applyCompact would supersede). */
	private async compactAttempt(
		conv: Conversation,
		provider: Provider,
		model: string,
		windowAtCompact: number,
		smallerHistory: boolean
	): Promise<'success' | 'failed' | 'cancelled' | 'paused'> {
		const channel = newId();
		this.streams = {
			...this.streams,
			[conv.id]: {
				channel,
				conversationId: conv.id,
				assistantIndex: -1,
				text: '',
				providerId: provider.id,
				mode: 'compact',
				historyChars: 0,
				tools: [],
				segments: [],
				lastEventAt: Date.now(),
				startedAt: Date.now()
			}
		};
		// Name the operation in the status bar from the moment the summary turn
		// starts; closeStream() retires it on every exit.
		ui.setActivity('chat', t('chat.status.compacting'));
		this.error = null;
		this.errorPersistent = false;
		let compacted = false;
		// The summary turn was paused by the backend mid-generation: the `done`
		// that follows carries partial text — never a summary (Phase 2b).
		let pausedMid = false;
		// The resolve value carries the outcome: `false` = the stream ended on its
		// own, `true` = Stop claimed this compaction. stop() claims the resolver
		// synchronously *before* any await, so a new compaction can never receive
		// an old stop's signal.
		let finalize: (cancelled: boolean) => void = () => {};
		const finished = new Promise<boolean>((resolve) => {
			finalize = resolve;
			this.compactResolves[conv.id] = resolve;
		});
		try {
			this.unlistens[conv.id] = await listen<ChatEvent>(`chat://${channel}`, (event) => {
				const state = this.streams[conv.id];
				if (!state || state.channel !== channel || state.mode !== 'compact') return;
				state.lastEventAt = Date.now();
				switch (event.payload.type) {
					case 'delta':
						state.text += event.payload.text;
						appendProseSeg(state, event.payload.text);
						break;
					case 'context_paused':
						// The backend paused the summary turn mid-generation; the
						// `done` that follows carries partial text, not a summary.
						pausedMid = true;
						break;
					case 'done': {
						const text = state.text;
						this.closeStream(conv.id);
						delete this.compactResolves[conv.id];
						if (pausedMid) {
							// Never apply a partial summary — the caller decides
							// on the smaller-history retry.
							finalize(false);
							break;
						}
						compacted = this.applyCompact(conv, text, windowAtCompact);
						finalize(false);
						break;
					}
					case 'failed': {
						this.closeStream(conv.id);
						delete this.compactResolves[conv.id];
						// History untouched; the turn proceeds and the error shows.
						this.error = `${t('chat.compactFailed')}: ${event.payload.message}`;
						finalize(false);
						break;
					}
				}
			});
		} catch (err) {
			// Event registration failed (webview teardown / IPC error): no event can
			// ever arrive on this channel — without this the deferred hangs send()
			// forever. History untouched, the turn proceeds with the error shown.
			if (this.streams[conv.id]?.channel !== channel) {
				// Stop landed during the listen await: report the cancel.
				return 'cancelled';
			}
			this.closeStream(conv.id);
			delete this.compactResolves[conv.id];
			this.error = `${t('chat.compactFailed')}: ${String(err)}`;
			finalize(false);
			return 'failed';
		}
		// Stop may have landed between the streaming setup and the invoke: the
		// cancel already resolved this promise — spawning now would burn tokens
		// on an orphaned summary nobody reads. No re-fire anchor: the unchanged
		// history must re-trigger compaction on the next send. The listener
		// resolved during the await was stored AFTER closeStream() unregistered
		// it — unregister it here instead of leaking it.
		if (this.streams[conv.id]?.channel !== channel) {
			this.unlistens[conv.id]?.();
			delete this.unlistens[conv.id];
			return 'cancelled';
		}
		try {
			// Failed turns keep their partial text in the slot; those fragments
			// must not become part of the permanent summary. Superseded messages
			// stay out too — the summary summarizes what the model actually saw.
			// Attachments ride along only if they have a payload AND the compaction
			// provider can accept them (wireAttachments); placeholders and stale
			// ones cannot (Phase 1g).
			// The paused-retry (Phase 2b) summarizes ONLY the replaceable portion:
			// everything older than the keep boundary applyCompact would supersede.
			// That payload sits ~keep-budget tokens under the one that just paused.
			const summarizable =
				smallerHistory && windowAtCompact > 0
					? conv.messages.slice(0, keepFromIndex(conv.messages, windowAtCompact, COMPACT_KEEP_RATIO))
					: conv.messages;
			const history: ChatMessage[] = summarizable
				.filter((m) => !m.failed && !m.superseded)
				.map((m) => {
					const atts = wireAttachments(m, provider, model);
					return { role: m.role, content: m.content, ...(atts ? { attachments: atts } : {}) };
				});
			if (history.length === 0) {
				this.closeStream(conv.id);
				delete this.compactResolves[conv.id];
				// The replaceable slice can still hold messages the model
				// carries (failed turns keep their partial text in context):
				// nothing worth a model summary, but real window pressure —
				// supersede it with a canned one-liner instead of discarding
				// the compaction (user decision 2026-12-17). Only a truly
				// empty slice keeps the error.
				const replaceable = conv.messages
					.slice(0, keepFromIndex(conv.messages, windowAtCompact, COMPACT_KEEP_RATIO))
					.filter((m) => !m.superseded);
				if (replaceable.length > 0) {
					compacted = this.applyCompact(
						conv,
						t('chat.compactCannedSummary'),
						windowAtCompact
					);
					finalize(false);
					return compacted ? 'success' : 'failed';
				}
				this.error = t('chat.compactNothingToReplace');
				finalize(false);
				return 'failed';
			}
			const allOff =
				!rules.enabled.global && !rules.enabled.project && !rules.enabled.provider;
			await chatStream(
				channel,
				// The CAPTURED window, not a re-read of this.contextWindow: the
				// summary turn must be measured by the backend pause guard
				// against the window its payload was composed for (2d — a
				// provider switch or refresh landing mid-stream cannot resize
				// the threshold underneath it). Zero = unknown → null, the
				// honest "no window" value the backend covers with its own
				// posture; re-reading the provider record here would re-open
				// exactly the stale-window budgeting send()'s gate refuses.
				{
					...provider,
					model,
					context_window: windowAtCompact > 0 ? windowAtCompact : null
				},
				[...history, { role: 'user', content: COMPACTION_INSTRUCTION }],
				allOff ? null : { project_root: this.workspaceFor(conv), enabled: rules.enabled },
				// No file tools, no skills, no web tools and no command tools in a
				// compaction turn: the summary never writes, never fetches, never
				// runs commands and never needs skill instructions.
				null,
				null,
				false,
				false,
				false,
				false,
				null
			);
			// Stop may have landed while the invoke was in flight: the backend task
			// is spawned by now, so a second cancel actually reaches it.
			if (this.streams[conv.id]?.channel !== channel) {
				void chatCancel(channel).catch(() => undefined);
			}
			// Same as a normal turn: the compaction stream holds a slot too.
			void this.refreshStatus();
		} catch (err) {
			// Someone else closed the stream while the invoke was in flight: await
			// the claimed outcome instead of guessing — returning 'cancelled'
			// blindly would swallow a compaction that actually succeeded.
			if (this.streams[conv.id]?.channel !== channel) {
				const cancelledLate = await finished;
				if (compacted) return 'success';
				return cancelledLate ? 'cancelled' : 'failed';
			}
			// Invoke-level failure before streaming (e.g. governor rejection): no
			// task was spawned, so no `failed` event can arrive — the deferred
			// must be resolved here, or `await finished` below hangs send() forever.
			this.closeStream(conv.id);
			delete this.compactResolves[conv.id];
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
		if (pausedMid) return 'paused';
		return 'failed';
	}

	/** Anchors the re-fire guard on a compaction attempt that did NOT replace
	 *  the history. The anchor uses the SAME estimator as the guard
	 *  (baseline-anchored) — a raw chars/4 value would sit systematically
	 *  below the calibrated estimate and let the guard re-fire on every turn. */
	private anchorCompactAttempt(conv: Conversation): void {
		conv.lastCompactTokens = this.estimateTokensOf(conv);
		// The anchor IS activity on this conversation.
		conv.updatedAt = Date.now();
		void this.persistConversations();
	}

	/** Applies a successful compaction: the summary becomes a distinct bubble at
	 *  the keep boundary, the most recent turns under COMPACT_KEEP_RATIO stay
	 *  raw, and everything older is marked superseded — kept visible but never
	 *  sent to the model. Returns true when the model context was replaced. */
	private applyCompact(conv: Conversation, summary: string, window: number): boolean {
		let trimmed = summary.trim();
		if (!trimmed) {
			// Empty summary: keep the history rather than lose it, and say so.
			this.error = t('chat.compactEmpty');
			return false;
		}
		// Cap the summary so summary + kept tail stay under the trigger ratio
		// (0.4 + 0.25 < 0.7): one compaction then always frees enough space.
		// Cut at a paragraph boundary, marker included.
		const maxSummaryChars = Math.floor(window * COMPACT_SUMMARY_MAX_RATIO * CHARS_PER_TOKEN);
		if (maxSummaryChars > 0 && trimmed.length > maxSummaryChars) {
			const cut = trimmed.slice(0, maxSummaryChars);
			const boundary = Math.max(cut.lastIndexOf('\n\n'), cut.lastIndexOf('\n'));
			trimmed = (boundary > 0 ? cut.slice(0, boundary + 1) : cut) + ' […]';
		}
		const keepFrom = keepFromIndex(conv.messages, window, COMPACT_KEEP_RATIO);
		if (keepFrom === 0) {
			// Defensive net, not a live path: unreachable while compactDue() and
			// compact()'s pre-check hold. Kept so a future invariant break
			// degrades to a visible error instead of prepending a summary that
			// only ADDS context.
			this.error = t('chat.compactNothingToReplace');
			return false;
		}
		// The replaced messages STAY in the conversation, marked superseded —
		// only the model context shrinks to summary + kept tail. `replaced`
		// counts the messages THIS compaction supersedes.
		const replaced = conv.messages.slice(0, keepFrom).filter((m) => !m.superseded).length;
		conv.messages = [
			...conv.messages.slice(0, keepFrom).map((m) => ({ ...m, superseded: true })),
			{ role: 'user', content: stripSuggestion(trimmed), compacted: true },
			...conv.messages.slice(keepFrom)
		];
		// Re-anchor instead of nulling: the ESTIMATE and the re-fire guard must
		// speak the same units. The trigger compares against a
		// baseline-calibrated estimate that INCLUDES the system/rules section,
		// so a raw chars/4 anchor would sit systematically below it and let
		// compaction re-run on every turn. The old baseline's system share is
		// derivable (input_tokens minus the messages' chars/4 at anchor time);
		// the synthesized baseline lives until the next calibration.
		const base = conv.contextBaseline;
		const systemTokens =
			base != null ? Math.max(0, base.tokens - Math.round(base.chars / CHARS_PER_TOKEN)) : 0;
		// Post-compaction estimate, computed from THIS conversation — the user may
		// have switched mid-stream. In-context chars only.
		const postChars = inContextChars(conv.messages);
		const postTokens = Math.round(postChars / CHARS_PER_TOKEN);
		conv.lastCompactTokens = postTokens + systemTokens;
		conv.contextBaseline =
			base != null ? { tokens: systemTokens + postTokens, chars: postChars } : null;
		conv.updatedAt = Date.now();
		void this.persistConversations();
		// {n} = replaced count; {s}/{en} carry the English/German plural suffix.
		// Transient success note (kind 'ok'): a completed compaction never reads
		// as a persistent error in the status bar.
		ui.setStatus(
			t('chat.compactedStatus')
				.replace('{n}', String(replaced))
				.replace('{s}', replaced === 1 ? '' : 's')
				.replace('{en}', replaced === 1 ? '' : 'en'),
			'ok'
		);
		// Compaction did not free enough space: say so — the re-fire guard holds
		// off automatic compaction until the history grows again.
		if (window > 0 && conv.lastCompactTokens >= Math.floor(window * COMPACT_TRIGGER_RATIO)) {
			this.error = t('chat.compactStillNear');
			// Persistent: this compaction did NOT solve the context problem — the
			// warning must survive the turn; the next send's clear retires it.
			this.errorPersistent = true;
		}
		void this.refreshStatus();
		return true;
	}
}

export const chat = new ChatStore();
export type { ProviderKind };