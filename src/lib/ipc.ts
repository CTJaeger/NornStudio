/**
 * Typed bridge to the Rust IPC commands (src-tauri/src/commands/).
 *
 * Every command has exactly one typed wrapper here; views never call
 * `invoke` directly, so command signatures stay in one auditable place.
 */
import { invoke } from '@tauri-apps/api/core';
import type { PlanStep } from './plan';

/** One entry of a directory listing (mirrors Rust `DirEntry`). */
export interface DirEntry {
	name: string;
	path: string;
	is_dir: boolean;
	is_symlink: boolean;
	/** Symlink resolving into its own ancestor: expanding would grow an
	 *  infinite tree — the explorer refuses to expand these. */
	cyclic: boolean;
}

/** A text file plus the mtime the save conflict check compares against
 *  (mirrors Rust `FileRead`). */
export interface FileRead {
	content: string;
	mtime_ms: number;
}

/** Directory listing with truncation flag (mirrors Rust `DirListing`). */
export interface DirListing {
	entries: DirEntry[];
	truncated: boolean;
}

/** App identity for the status bar / about view. */
export interface AppInfo {
	name: string;
	version: string;
}

/** The newest release against this build. */
export interface UpdateInfo {
	current: string;
	latest: string;
	newer: boolean;
	url: string;
}

/** Asks the project's release feed once; nothing is downloaded. */
export function updateCheck(): Promise<UpdateInfo> {
	return invoke<UpdateInfo>('update_check');
}

/** How this build can be updated (issue #117): in place, or notice only. */
export type UpdateMode = 'installable' | 'notice_only';

/** One progress report of the running download. */
export interface UpdateProgress {
	received: number;
	/** 0 when unknown. */
	total: number;
}

/** How this copy of the app can be updated. */
export function updateMode(): Promise<UpdateMode> {
	return invoke<UpdateMode>('update_mode');
}

/** Downloads, verifies and installs the newer release, then restarts.
 *  Progress arrives on the `update://progress` named event; a failure is
 *  one of the short codes the store turns into words. */
export function updateInstall(): Promise<void> {
	return invoke<void>('update_install');
}

/** Stops the running download. */
export function updateCancel(): Promise<void> {
	return invoke<void>('update_cancel');
}

/** Whether this build can hold commands to reading (confined mode). */
export function commandConfineAvailable(): Promise<boolean> {
	return invoke<boolean>('command_confine_available');
}

/** Whether confined commands can write in this project folder. */
export function commandConfineProject(root: string): Promise<boolean> {
	return invoke<boolean>('command_confine_project', { root });
}

/** Opens the project folder to confined commands, or closes it again: a
 *  lasting mark on the folder. Answers what holds afterwards. */
export function commandConfineProjectSet(root: string, on: boolean): Promise<boolean> {
	return invoke<boolean>('command_confine_project_set', { root, on });
}

/** Lists one directory level; rejects invalid paths and >1000-entry dirs. */
export function listDir(path: string): Promise<DirListing> {
	return invoke<DirListing>('list_dir', { path });
}

/** 2.5 explorer file management: create / rename / permanent delete. */
export function fsCreateDir(path: string): Promise<void> {
	return invoke('fs_create_dir', { path });
}

export function fsCreateFile(path: string): Promise<void> {
	return invoke('fs_create_file', { path });
}

export function fsRename(from: string, to: string): Promise<void> {
	return invoke('fs_rename', { from, to });
}

/** What a write changes in a file. */
export interface FileDiff {
	/** Unified hunks. */
	text: string;
	added: number;
	removed: number;
	truncated: boolean;
}

/** One write of the model that happened (mirrors Rust `FileChange`). */
export interface FileChange {
	path: string;
	full_path: string;
	added: number;
	removed: number;
	/** The version kept from before; null for a new file. */
	backup: number | null;
	/** Set by the UI once the user took it back. */
	undone?: boolean;
}

/** How a file differs now from a kept version, or from nothing. */
export function fileChangeDiff(path: string, backup: number | null): Promise<FileDiff> {
	return invoke('file_change_diff', { path, backup });
}

export interface SearchResult {
	files: { path: string; shown: string; hits: { line: number; text: string }[] }[];
	truncated: boolean;
}

export function projectSearch(
	root: string,
	query: string,
	matchCase: boolean,
	regex: boolean
): Promise<SearchResult> {
	return invoke('project_search', { root, query, matchCase, regex });
}

/** Into the system trash, or for good. */
export function fsDelete(path: string, permanent = false): Promise<void> {
	return invoke('fs_delete', { path, permanent });
}

/** Reads a text file (max 5 MiB, UTF-8); binary/oversized files are rejected.
 *  Carries the disk mtime so a later save can detect external edits. */
export function readTextFile(path: string): Promise<FileRead> {
	return invoke<FileRead>('read_text_file', { path });
}

/**
 * Reads an image/binary file as raw bytes. Tauri returns `ipc::Response`
 * payloads as an ArrayBuffer, avoiding a JSON array of millions of numbers.
 */
export function readImageFile(path: string): Promise<ArrayBuffer> {
	return invoke<ArrayBuffer>('read_image_file', { path });
}

/** Reads the system clipboard's image as PNG bytes (Phase 1g). The webview
 *  cannot see the clipboard's image selection on its own, so Rust grabs it
 *  (arboard), re-encodes RGBA→PNG, and returns the bytes. Rejects when the
 *  clipboard holds no image or the platform clipboard is unreadable. */
export function clipboardReadImage(): Promise<ArrayBuffer> {
	return invoke<ArrayBuffer>('clipboard_read_image', {});
}

/** Writes text back (atomic temp+rename); same size cap as reading.
 *  `expectedMtimeMs` is the mtime the file was read with — Rust refuses the
 *  save when the disk moved in between (external editor). Returns the new
 *  mtime so the next save compares against it. */
export function writeTextFile(
	path: string,
	content: string,
	expectedMtimeMs: number | null
): Promise<number> {
	return invoke<number>('write_text_file', { path, content, expectedMtimeMs });
}

/** App name + version, straight from the crate manifest. */
export function appInfo(): Promise<AppInfo> {
	return invoke<AppInfo>('app_info');
}

// ---------------------------------------------------------------------------
// Window lifecycle (Phase 0 follow-up C6)
// ---------------------------------------------------------------------------

/** Tells Rust whether any editor tab is dirty; with dirty tabs Rust refuses
 *  the window close and asks the frontend (`app://confirm-close`). */
export function setDirtyTabs(dirty: boolean): Promise<void> {
	return invoke<void>('set_dirty_tabs', { dirty });
}

/** The user confirmed closing with dirty tabs — Rust lets the window close. */
export function closeWindowConfirmed(): Promise<void> {
	return invoke<void>('close_window_confirmed');
}

// ---------------------------------------------------------------------------
// Phase 1: keys (OS keyring / encrypted vault) and streaming chat
// ---------------------------------------------------------------------------

/** Wire protocol family of a provider (mirrors Rust `ProviderKind`). */
export type ProviderKind = 'openai_compat' | 'anthropic' | 'gemini';

/** Everything needed to reach a model, minus the secret (mirrors Rust). */
export interface ProviderConfig {
	id: string;
	name: string;
	kind: ProviderKind;
	model: string;
	/** Optional base URL override; null uses the protocol default. */
	base_url: string | null;
	/** Parallel-slot capacity when known; null means unlimited (cloud). */
	slots_total: number | null;
	/** Further models the backend serves, switchable per conversation
	 *  (Anthropic ships several; the strip renders a model picker). */
	extra_models?: string[];
	/** Models the backend's /models endpoint actually reported, cached by a
	 *  connection test or the subscription connect. The picker prefers this
	 *  list over the settings model + extras so nothing is shown twice.
	 *  Frontend-only cache: Rust ignores the unknown field. */
	api_models?: string[];
	/** Phase 1e provider scope: standing instructions for this provider,
	 *  delivered as part of the assembled rules system section (Rust reads
	 *  it from the config on every turn). Not a secret. */
	instructions?: string;
	/** Context-window size in tokens (user override, or cached from a local
	 *  server probe). Null/absent = heuristic table for official endpoints.
	 *  Drives the auto-compaction trigger. */
	context_window?: number | null;
	/** The model a probe-cached `context_window` belongs to — set only by
	 *  model-scoped probes (Ollama `/api/show`). The backend refuses the
	 *  cached window for a different model; a manual override carries no
	 *  stamp and applies to every model. */
	context_window_model?: string | null;
	/** Frontend-only provenance: true when `context_window` / `slots_total`
	 *  came from a server probe. A re-test replaces probe-cached values (the
	 *  server may have changed its `-c`/`-np`), but never a manual override
	 * . Rust ignores the unknown fields. */
	context_window_probed?: boolean;
	slots_probed?: boolean;
	/** Frontend-only provenance: the scanner tool flavor ("Use in chat"
	 *  stamps it, e.g. `llamacpp`, `ollama`) — picks a dedicated provider
	 *  icon instead of the generic kind icon. Rust ignores unknown fields. */
	tool_flavor?: string | null;
	/** Phase 1g capability override for image attachments: `true` forces
	 *  images allowed, `false` forces them refused, regardless of the static
	 *  vision table — for local servers whose vision support the model id
	 *  does not reveal (llama.cpp builds with/without mmproj share one id).
	 *  Absent/null = follow the table. Read by BOTH the composer gating and
	 *  the Rust send boundary, so the two never disagree. */
	vision_override?: boolean | null;
}

/** What a local-server probe learned (mirrors Rust `ProbeInfo`; nulls =
 *  the endpoint did not expose the value). `skipped` = the probe did not run
 *  (cloud kind or official OpenAI host) — no result line should be shown. */
export interface ProbeInfo {
	context_window: number | null;
	slots_total: number | null;
	/** The model the window belongs to when the probe was model-scoped
	 *  (Ollama); null = unscoped (llama.cpp's n_ctx is server-wide). Cached
	 *  alongside the window so the backend refuses it for other models. */
	context_window_model: string | null;
	/** True when the window is what the server actually serves (llama.cpp
	 *  n_ctx, Ollama runtime num_ctx). False = a declared model maximum
	 *  (Ollama *.context_length fallback): reportable, but never cached —
	 *  Ollama's default runtime is much smaller. */
	context_window_runtime: boolean;
	/** True when a probe endpoint answered with a parseable body the probe
	 *  did not recognize (schema drift) — report it as such instead of
	 *  "found nothing". */
	unrecognized_response: boolean;
	skipped: boolean;
}

/** Live slot-usage measurement from a llama.cpp server's `/slots` (mirrors
 *  Rust `SlotUsage`). `recognized: false` = no measurement (unreachable or
 *  schema drift) — the window formula must fall back, never guess. Field
 *  semantics verified under load 2026-12-13: `slots_used` counts busy AND
 *  idle-retained sequences (a finished task's tokens stay in the shared KV
 *  pool until evicted); `tokens_held` is their sum. */
export interface SlotUsage {
	slots_total: number;
	slots_busy: number;
	slots_used: number;
	tokens_held: number;
	/** The per-slot `n_ctx` every slot agrees on (plan 3e — pool-mode
	 *  verification); `null` = unverifiable (a slot omits the key, values
	 *  disagree, or one is out of range). The window formula compares it
	 *  against the resolved per-slot window: at or below it means a static
	 *  `n_ctx / slots` split — the unified-pool premise breaks — and the
	 *  adjustment is refused. */
	slot_ctx: number | null;
	recognized: boolean;
}

/** One attachment riding with a chat turn (Phase 1g): an image, a PDF, or a
 *  text file. The payload travels as base64 end to end — every provider wire
 *  shape accepts base64 directly — so no decode/encode round trips happen in
 *  the frontend beyond the initial file/clipboard read. `data` is absent on a
 *  placeholder chip (payload not stored this session): those are never put on
 *  the wire. */
export interface Attachment {
	/** `"image"` or `"file"`. */
	kind: 'image' | 'file';
	/** File name (clipboard screenshots arrive as `screenshot.jpg`). */
	name: string;
	/** Mime type; the Rust boundary validates it against the allowlist. */
	mime: string;
	/** Size in bytes (the on-disk / decoded size, for the chip label).
	 *  Frontend-only: the Rust boundary measures payload size from the base64
	 *  length, so it ignores this field (same pattern as `api_models`). */
	size: number;
	/** Base64 payload (the wire/resolution copy). Absent = placeholder (not
	 *  stored this session). */
	data?: string;
	/** Frontend-only: a small (~96 px) base64 JPEG thumbnail rendered in the
	 *  chip, so the DOM never carries the full-resolution `data` payload for a
	 *  28 px image (Phase 1g N1). The Rust boundary ignores it (serde skips
	 *  unknown fields), same as `size`. */
	thumb?: string;
}

/** One chat turn sent to a provider. */
export interface ChatMessage {
	role: 'user' | 'assistant' | 'system';
	content: string;
	/** Phase 1g: attachments riding with this turn (user messages only). */
	attachments?: Attachment[];
}

/** Token usage reported by a backend, when available. */
export interface Usage {
	input_tokens: number | null;
	output_tokens: number | null;
}

/** Streamed chat event (mirrors Rust `ChatEvent`, tagged by `type`). */
export type ChatEvent =
	| { type: 'delta'; text: string }
	/** Display-only progress: a tool call's JSON arguments, or the model's
	 *  reasoning, while they are still streaming in. */
	| { type: 'tool_draft'; index: number; name: string; text: string }
	| { type: 'reasoning'; text: string }
	/** How full the model's context is right now, tool results included.
	 *  `anchored`: calibrated against the provider's real input tokens —
	 *  only anchored events are a valid growth reference (the first round's
	 *  pre-usage number is the raw chars/4 wire guess). */
	| { type: 'context_size'; tokens: number; anchored: boolean }
	/** The prose streamed so far this turn is void: the fabrication guard
	 *  held the turn (zero tool rounds while tools were available) and the
	 *  draft answer was a hallucinated narration. Drop it; the work that
	 *  follows streams as real. */
	| { type: 'prose_void' }
	| { type: 'skills_short'; names: string[] }
	| { type: 'tool_call'; name: string; arguments: string }
	| { type: 'tool_result'; name: string; ok: boolean; detail: string; change?: FileChange }
	/** The model requested the tool but the tool loop ended before it ran
	 *  (round limit / tools off): shown as "not run", never as a failure. */
	| { type: 'tool_unrun'; name: string; arguments: string; reason: string }
	/** The round limit was reached mid-work: the loop pauses and continues
	 *  by itself; the bubble shows the pause while it lasts. */
	| { type: 'auto_continue'; after_secs: number }
	| { type: 'context_paused'; est_tokens: number; window: number }
	/** A mid-turn user message joined the running turn at a round boundary;
	 *  the transcript shows its line inline. */
	| { type: 'injected'; text: string }
	/** The model's step list for this turn, whole, each time it changes. */
	| { type: 'plan'; steps: PlanStep[] }
	/** The model wants to run a command or write a file (Phase 1f / 3a); the
	 *  turn is parked until the user answers through `chatToolDecision`.
	 *  `class`+`target` drive the card's label; `argv`/`cwd` stay for the
	 *  command class (what the user approves is literally the argv shown). */
	| {
			type: 'approval_request';
			id: string;
			class: 'write' | 'command' | 'browse' | 'tool';
			target: string;
			argv: string[];
			cwd: string;
			/** The card may offer "always". */
			always: boolean;
			/** "Always" covers the whole folder instead of this one command. */
			for_folder: boolean;
			/** "Always" covers more than this line: read/send (a computer of the
			    own network), ssh, desktop (that computer) or powershell. */
			grant_kind: string | null;
			/** The computer it covers; empty for a program. */
			grant_target: string | null;
			/** Writes: what would change in the file. */
			diff: FileDiff | null;
			/** Writes: the file can run code or steer the project, so it asks
			    even in auto mode. */
			sensitive: boolean;
			held: boolean;
	  }
	/** The model called ask_user (decision question): the turn is parked
	 *  until the user picks an option or types free text through
	 *  `chatQuestionAnswer`; the answer goes back as the tool result. */
	| {
			type: 'question_request';
			id: string;
			/** Short header topic; absent falls back to a generic label. */
			title?: string | null;
			question: string;
			options: QuestionOption[];
	  }
	/** The turn finished. `tool_rounds` counts the tool rounds actually run
	 *  (a fabrication-guard nudge does NOT count); `tools_enabled` says
	 *  whether any tool surface was available — together they drive the
	 *  no-tool-use flag on the bubble. */
	| {
			type: 'done';
			usage: Usage | null;
			tool_rounds: number;
			tools_enabled: boolean;
			/** The answer reported work without a single tool call. */
			held_without_tools?: boolean;
	  }
	| { type: 'failed'; message: string };

/** Which secret store is active (mirrors Rust `KeyStatus`; serde lowercase). */
export interface KeyStatus {
	mode: 'oskeyring' | 'vaultfile';
	keyring_available: boolean;
	vault_unlocked: boolean;
	vault_exists: boolean;
}

/** Slot governor snapshot for one provider (mirrors Rust `ChatStatus`). */
export interface ChatStatus {
	slots_total: number | null;
	inflight: number;
	governor_cap: number | null;
}

/** Stable error codes the UI branches on (mirrors keys.rs constants). */
export const ERR_VAULT_LOCKED = 'vault:locked';
export const ERR_VAULT_NO_PASSWORD = 'vault:no-password';

/** Reports which secret store is active and the vault lock state. */
export function keyStatus(): Promise<KeyStatus> {
	return invoke<KeyStatus>('key_status');
}

/** Unlocks (or first-creates) the age vault with the master password. */
export function vaultUnlock(password: string): Promise<void> {
	return invoke<void>('vault_unlock', { password });
}

/** Drops the in-memory master password; the vault file stays encrypted. */
export function vaultLock(): Promise<void> {
	return invoke<void>('vault_lock');
}

/** Stores a provider secret in the keyring or the unlocked vault. */
export function keySave(providerId: string, secret: string): Promise<void> {
	return invoke<void>('key_save', { providerId, secret });
}

/** Removes a provider secret from whichever store holds it. */
export function keyDelete(providerId: string): Promise<void> {
	return invoke<void>('key_delete', { providerId });
}

/** Search services for web_search (mirrors Rust `SearchConfig`). */
export interface SearchConfig {
	/** All services, most wanted first. */
	order: string[];
	/** The services that may be asked. */
	on: string[];
	searxngUrl: string;
}

export function searchConfigGet(): Promise<SearchConfig> {
	return invoke<SearchConfig>('search_config_get');
}

export function searchConfigSet(config: SearchConfig): Promise<SearchConfig> {
	return invoke<SearchConfig>('search_config_set', { config });
}

/** One test search against one service: the number of results. */
export function searchServiceTest(id: string): Promise<number> {
	return invoke<number>('search_service_test', { id });
}

/** Whether a secret is stored for a provider (presence only, never the value). */
export function keyPresent(providerId: string): Promise<boolean> {
	return invoke<boolean>('key_present', { providerId });
}

/** Connects a Claude subscription: runs `claude setup-token` in Rust and
 *  stores the token in the keyring/vault; the token never reaches the UI. */
export function connectSubscription(providerId: string): Promise<void> {
	return invoke<void>('subscription_connect', { providerId });
}

/** Starts a streaming chat turn; events arrive on `chat://<channel>`.
 *  `rules` (Phase 1e) selects which rule scopes Rust assembles into the
 *  system section for this turn; null sends no rules at all.
 *  `workspaceRoot` (the opened folder, if any) enables the workspace file
 *  tools: the model may read/write/list files there instead of pasting code
 *  into the conversation.
 *  `skillNames` (Phase 1c) carries the `/name` tokens typed in the composer:
 *  Rust assembles exactly those skill documents into the system section.
 *  Null/empty sends no skills at all — no skill I/O on that turn.
 *  `webTools` (Phase 1d) enables the web_search/web_fetch tools for the turn:
 *  the frontend computes it from the per-conversation toggle AND the global
 *  Settings opt-out (default on). Rust fails closed — false sends no web
 *  tools. `execTools` (Phase 1f) does the same for run_command, which Rust
 *  additionally requires a workspace for (the command's cwd IS the workspace
 *  root). `autoApprove` is the per-conversation approval mode: true skips
 *  the approval card for write_file; absent/false = ask for everything that
 *  is not allowed already. `commandAuto` is the command mode: true (auto)
 *  runs every command the blocked floor let through without a card;
 *  absent/false (the default, manual) lets the guard decide — safe reads
 *  and granted project work run, the rest ask.
 *  `execScope` is the conversation id the Rust side keys its "always allow"
 *  argv set by (per-send stream channels would only suppress one turn).
 *  `uiLanguage` is the resolved interface language ('en'/'de'): the model's
 *  fallback reply language for a turn whose user writing shows no language
 *  (absent = the model infers from the user alone). */
/** One ask_user option on the wire: label + optional one-line description. */
export interface QuestionOption {
	label: string;
	description?: string | null;
}

export function chatStream(
	channel: string,
	config: ProviderConfig,
	messages: ChatMessage[],
	rules: ChatRulesRequest | null,
	workspaceRoot: string | null,
	skillNames: string[] | null,
	webTools: boolean,
	execTools: boolean,
	autoApprove: boolean,
	commandAuto: boolean,
	execScope: string | null,
	localTools: { name: string; flavor: string; base_url: string }[] | null = null,
	uiLanguage: string | null = null,
	/** Answers may carry symbols (an emoji as each heading's icon). */
	answerSymbols = true,
	/** Tell the model the host names of the user's ssh config. */
	sshTargets = true,
	/** Plan mode: the turn only looks and asks, and answers with a plan. */
	planMode = false,
	/** Commands of the turn run confined: they read, they write nothing. */
	commandConfined = false
): Promise<void> {
	return invoke<void>('chat_stream', {
		channel,
		config,
		messages,
		rules,
		workspaceRoot,
		skillNames,
		webTools,
		execTools,
		autoApprove,
		commandAuto,
		execScope,
		localTools,
		uiLanguage,
		answerSymbols,
		sshTargets,
		planMode,
		commandConfined
	});
}

/** Aborts the running stream for a channel; partial text stays as final. */
export function chatCancel(channel: string): Promise<void> {
	return invoke<void>('chat_cancel', { channel });
}

/** Asks the running turn on `channel` to absorb a message typed mid-turn. */
export function chatInject(channel: string, text: string): Promise<void> {
	return invoke<void>('chat_inject', { channel, text });
}

/** Tells the running turn on `channel` the approval modes the user switched
 *  to: the rest of the turn goes by them. */
export function chatModes(channel: string, autoApprove: boolean, commandAuto: boolean): Promise<void> {
	return invoke<void>('chat_modes', { channel, autoApprove, commandAuto });
}

/** One tool call of the model, as the journal keeps it. */
export interface JournalEntry {
	id: string;
	at_ms: number;
	chat: string;
	folder: string;
	tool: string;
	target: string;
	/** Who let it run or stopped it; empty when no approval was needed. */
	decision: string;
	/** null: still running, or cut short. */
	ok: boolean | null;
	detail: string;
}

/** Newest first. */
export function journalRead(limit: number): Promise<JournalEntry[]> {
	return invoke<JournalEntry[]>('journal_read', { limit });
}

/** Whether the model may write files in this folder without a card. */
export function writeAccessGet(root: string): Promise<boolean> {
	return invoke<boolean>('write_access_get', { root });
}

export function writeAccessSet(root: string, on: boolean): Promise<void> {
	return invoke<void>('write_access_set', { root, on });
}

/** Whether the model may build, start and delete files in this folder without
 *  a card. */
export function commandAccessGet(root: string): Promise<boolean> {
	return invoke<boolean>('command_access_get', { root });
}

export function commandAccessSet(root: string, on: boolean): Promise<void> {
	return invoke<void>('command_access_set', { root, on });
}

/** The other computers this folder allowed for good, as grant keys
 *  (`ssh:user@host`, `desktop:host`, `own-network:host`, …). */
export function machineAccessList(root: string): Promise<string[]> {
	return invoke<string[]>('machine_access_list', { root });
}

export function machineAccessRemove(root: string, key: string): Promise<void> {
	return invoke<void>('machine_access_remove', { root, key });
}

/** A kept file that is gone from the disk; `path` is relative to the folder. */
export interface DeletedFile {
	id: string;
	path: string;
	at_ms: number;
}

/** Latest first. */
export function fileBackupDeleted(folder: string): Promise<DeletedFile[]> {
	return invoke<DeletedFile[]>('file_backup_deleted', { folder });
}

export function fileBackupUndelete(id: string): Promise<void> {
	return invoke<void>('file_backup_undelete', { id });
}

/** A version of a file the model has overwritten. */
export interface FileBackup {
	at_ms: number;
	size: number;
}

/** Newest first. */
export function fileBackupList(path: string): Promise<FileBackup[]> {
	return invoke<FileBackup[]>('file_backup_list', { path });
}

/** Takes files back for a rewind: to the kept version, or away (`backup`
 *  null: the rewound turns created it). Resolves to the ones that failed. */
export function fileBackupRewind(
	items: { path: string; backup: number | null }[]
): Promise<string[]> {
	return invoke<string[]>('file_backup_rewind', { items });
}

export function fileBackupRestore(path: string, atMs: number): Promise<void> {
	return invoke<void>('file_backup_restore', { path, atMs });
}

/** The user's answer to a parked approval (Phase 1f). `always` remembers the
 *  exact argv for the conversation, or the folder (`for_folder`) — Rust knows
 *  both, so only the decision travels back. */
export function chatToolDecision(
	id: string,
	decision: 'allow' | 'always' | 'deny',
	/** With a denial: what the user tells the model about it. */
	reason = ''
): Promise<void> {
	return invoke<void>('chat_tool_decision', { id, decision, reason: reason.trim() || null });
}

/** Answers a parked ask_user question: the chosen option's text or the
 *  free text typed into the "other" line. */
export function chatQuestionAnswer(id: string, answer: string): Promise<void> {
	return invoke<void>('chat_question_answer', { id, answer });
}

/** One tool step inside an agent task (Phase 3b follow view). */
export interface AgentToolStep {
	name: string;
	/** One-line target: path, pattern or argv. */
	target: string;
	/** `null` while the tool is still running. */
	ok: boolean | null;
}

/** Task lifecycle; `waiting_approval` is a parked approval card. */
export type AgentTaskStatus = 'running' | 'waiting_approval' | 'done' | 'failed' | 'stopped';

/** How loud a review finding is (Phase 3c). */
export type FindingSeverity = 'critical' | 'warning' | 'note';

/** One structured review finding, reported live by a review run through the
 *  `report_finding` tool (Phase 3c). */
export interface AgentFinding {
	severity: FindingSeverity;
	file: string;
	line: number;
	description: string;
	suggestion: string;
}

/** One built-in specialist review workflow (Phase 3c). */
export interface WorkflowInfo {
	id: string;
	name: string;
	description: string;
}

/** One agent task: a chat turn today, a workflow run from Phase 3c on. The
 *  registry pushes the WHOLE list as `agent://tasks` on every change. */
export interface AgentTask {
	id: string;
	parent: string | null;
	conversation: string | null;
	kind: string;
	label: string;
	status: AgentTaskStatus;
	/** Live one-liner: current tool target or approval target. */
	detail: string;
	/** Stream channel whose handle can abort the task, when it can. */
	cancel_channel: string | null;
	started_ms: number;
	tools: AgentToolStep[];
	/** Review findings reported during a workflow turn (Phase 3c). */
	findings: AgentFinding[];
	/** Audit pipeline stages (Phase 3d); empty outside audit runs. */
	audit_stages: AuditStage[];
}

/** One stage of an audit run (Phase 3d): a fixed-argv tool, a chained
 *  review, or both — status doubles as the wire spelling. */
export interface AuditStage {
	id: string;
	label: string;
	status: 'running' | 'ok' | 'warn' | 'fail' | 'skipped' | 'timeout';
	detail: string;
	findings: AgentFinding[];
	tail: string;
}

/** What the launch form shows before a run: the detected stages and
 *  whether a findings file already sits in the workspace root. */
export interface AuditPlan {
	stages: { id: string; label: string }[];
	report_exists: boolean;
}

export function auditPlan(root: string | null): Promise<AuditPlan> {
	return invoke<AuditPlan>('audit_plan', { root });
}

export function auditStart(args: {
	channel: string;
	workspaceRoot: string;
	stageIds: string[];
	runReviews: boolean;
	writeReport: boolean;
	reportMode: 'append' | 'fresh' | null;
	config: ProviderConfig | null;
	conversation: string | null;
}): Promise<void> {
	return invoke<void>('audit_start', {
		channel: args.channel,
		workspaceRoot: args.workspaceRoot,
		stageIds: args.stageIds,
		runReviews: args.runReviews,
		writeReport: args.writeReport,
		reportMode: args.reportMode,
		config: args.config,
		conversation: args.conversation
	});
}

/** One rewind point (metadata only; the messages cross the wire solely on
 *  checkpointRead for the restore path). */
export interface CheckpointInfo {
	id: string;
	at_ms: number;
	auto: boolean;
	message_count: number;
}

export function checkpointList(conversationId: string): Promise<CheckpointInfo[]> {
	return invoke<CheckpointInfo[]>('checkpoint_list', { conversationId });
}

/** Stores the conversation's persisted message view (binary payloads
 *  already stripped by the store) as one bounded, atomic snapshot. */
export function checkpointCreate(args: {
	conversationId: string;
	id: string;
	auto: boolean;
	messages: unknown;
}): Promise<CheckpointInfo> {
	return invoke<CheckpointInfo>('checkpoint_create', {
		conversationId: args.conversationId,
		id: args.id,
		auto: args.auto,
		messages: args.messages
	});
}

export function checkpointDelete(conversationId: string, id: string): Promise<void> {
	return invoke<void>('checkpoint_delete', { conversationId, id });
}

export function checkpointRead(conversationId: string, id: string): Promise<unknown> {
	return invoke<unknown>('checkpoint_read', { conversationId, id });
}

/** What the history store holds at start (mirrors Rust `Stored`). */
export interface StoredConversations {
	/** The conversations as one JSON array; null when nothing was ever stored. */
	json: string | null;
	/** From the single document of older builds: the first save writes all. */
	legacy: boolean;
	/** Files that held no JSON and were set aside. */
	set_aside: number;
}

/** The chat history. It lives on disk (config dir, one file per
 *  conversation), not in the webview's localStorage, whose fixed quota heavy
 *  histories exhaust. */
export function conversationsLoad(): Promise<StoredConversations> {
	return invoke<StoredConversations>('conversations_load');
}

/** Writes the conversations that changed and the order of all of them;
 *  conversations that are not in `order` are removed from disk. */
export function conversationsSave(
	order: string[],
	changed: { id: string; json: string }[]
): Promise<void> {
	return invoke<void>('conversations_save', { order, changed });
}

/** Sets the stored history aside, so the next save cannot overwrite bytes
 *  that could not be used. */
export function conversationsSetAside(): Promise<void> {
	return invoke<void>('conversations_set_aside');
}

/** Writes a backup (chats, checkpoints, memory, rules, skill sources and
 *  the given settings document) to the file the user picked. */
export function backupWrite(
	path: string,
	settings: string
): Promise<{ files: number; conversations: number }> {
	return invoke('backup_write', { path, settings });
}

/** Reads a backup: files the config dir lacks are added there, the chats
 *  (one JSON array) and the settings document come back to be added. */
export function backupRead(path: string): Promise<{
	settings: string | null;
	conversations: string;
	added: number;
	kept: number;
}> {
	return invoke('backup_read', { path });
}

/** The code-editor path of a chat's memory doc: its project's, or its own
 *  outside a project (created empty on demand; the runner injects it into
 *  chat turns' system section). */
export function memoryPath(conversationId: string, workspace: string | null): Promise<string> {
	return invoke<string>('memory_path', { conversationId, workspace });
}

/** Folds the given chats' own memory docs into the project's doc and says
 *  whether the project has one (the project rail). */
export function memoryProjectMerge(workspace: string, conversationIds: string[]): Promise<boolean> {
	return invoke<boolean>('memory_project_merge', { workspace, conversationIds });
}

/** Whether a conversation's memory doc exists (the delete cleanup offer). */
export function memoryDocExists(conversationId: string): Promise<boolean> {
	return invoke<boolean>('memory_doc_exists', { conversationId });
}

/** Removes a conversation's memory doc (idempotent; delete cleanup offer). */
export function memoryDelete(conversationId: string): Promise<void> {
	return invoke<void>('memory_delete', { conversationId });
}

/** Late attach / mount: the current task tree. */
export function agentTasksSnapshot(): Promise<AgentTask[]> {
	return invoke<AgentTask[]>('agent_tasks_snapshot');
}

/** Abort one cancellable task from the follow view. */
export function agentStopTask(id: string): Promise<void> {
	return invoke<void>('agent_stop_task', { id });
}

/** The built-in specialist review workflows (Phase 3c). */
export function workflowList(): Promise<WorkflowInfo[]> {
	return invoke<WorkflowInfo[]>('workflow_list');
}

/** Starts one review run: a normal turn on the picked provider whose only
 *  tool is `report_finding`; findings land in the task live. */
export function workflowStart(args: {
	channel: string;
	workflowId: string;
	targetKind: 'diff' | 'file';
	targetPath: string | null;
	workspaceRoot: string | null;
	config: ProviderConfig;
	conversation: string | null;
}): Promise<void> {
	return invoke<void>('workflow_start', {
		channel: args.channel,
		workflowId: args.workflowId,
		targetKind: args.targetKind,
		targetPath: args.targetPath,
		workspaceRoot: args.workspaceRoot,
		config: args.config,
		conversation: args.conversation
	});
}

/** Watches the opened workspace recursively; filesystem changes arrive as
 *  `workspace://changed` events (the ui store debounces them into a tree
 *  reload). Watching again replaces the previous watch. */
export function watchWorkspace(path: string): Promise<void> {
	return invoke<void>('watch_workspace', { path });
}

/** Current slot usage + governor cap for a provider (status strip). */
export function chatStatus(config: ProviderConfig): Promise<ChatStatus> {
	return invoke<ChatStatus>('chat_status', { config });
}

/** Connection test: lists the models a provider's backend offers. */
export function providerModels(config: ProviderConfig): Promise<string[]> {
	return invoke<string[]>('provider_models_with_key', { config });
}

// ---------------------------------------------------------------------------
// Context awareness (Phase 1 close-out): window resolution + local probe
// ---------------------------------------------------------------------------

/** Resolves the context window for a turn: the record's override (or a
 *  cached probe value) first, then the heuristic table for official
 *  endpoints. Pure — no network — so it is safe on every provider/model
 *  change. Null = unknown (no auto-compaction trigger). */
export function resolveContextWindow(
	config: ProviderConfig,
	model: string
): Promise<number | null> {
	return invoke<number | null>('resolve_context_window', { config, model });
}

/** Probes a local OpenAI-compatible server (llama.cpp `/props`, Ollama
 *  `/api/show`) for its context window and slot capacity. Best-effort: nulls
 *  mean the endpoint did not expose them. Carries no API key. */
export function probeServer(config: ProviderConfig): Promise<ProbeInfo> {
	return invoke<ProbeInfo>('probe_server', { config });
}

/** Measures the live slot occupancy of a local llama.cpp server (`/slots`):
 *  how much of the shared KV pool busy or retained sequences already hold.
 *  Best-effort like the other probes: carries no API key, and a failure
 *  arrives as `recognized: false` rather than a rejection. */
export function probeSlotUsage(config: ProviderConfig): Promise<SlotUsage> {
	return invoke<SlotUsage>('probe_slot_usage', { config });
}

// ---------------------------------------------------------------------------
// Phase 1e: rules (global / project / provider instructions)
// ---------------------------------------------------------------------------

/** Per-scope enable flags (mirrors Rust `RulesEnabled`; all default on). */
export interface RulesEnabled {
	global: boolean;
	project: boolean;
	provider: boolean;
}

/** What `chat_stream` assembles for one turn (mirrors Rust `ChatRulesRequest`). */
export interface ChatRulesRequest {
	/** Opened workspace root; null when no folder is open. */
	project_root: string | null;
	enabled: RulesEnabled;
}

/** The three rule scopes, in delivery order (mirrors Rust `RuleScope`). */
export type RuleScope = 'global' | 'project' | 'provider';

/** Per-scope status for the strip chips (mirrors Rust `RuleScopeReport`). */
export interface RuleScopeReport {
	scope: RuleScope;
	/** Source file path for disk-backed scopes; null for provider scope. */
	path: string | null;
	/** Characters of rule text this scope contributes (0 when off/absent). */
	chars: number;
	/** True when the source exceeded the size cap and was cut. */
	truncated: boolean;
	/** Set when the scope is enabled but its source could not be read
	 *  (corrupt bytes, permissions, symlink): the scope contributes nothing
	 *  and the UI must show the failure, never skip it silently. */
	error: string | null;
	enabled: boolean;
}

/** Assembled rules for one turn (mirrors Rust `RulesReport`). */
export interface RulesReport {
	scopes: RuleScopeReport[];
	/** The exact text the provider bus injects; empty when nothing is active. */
	text: string;
	/** True when any scope was truncated (the UI warns explicitly). */
	truncated: boolean;
	/** True when this report performed the one-time move of the old
	 *  config-dir global rules file to ~/.agents/AGENTS.md. */
	global_migrated: boolean;
}

/** The global rules file path — resolvable independently of any report, so
 *  the "open global rules file" action never dead-ends. */
export function rulesGlobalPath(): Promise<string> {
	return invoke<string>('rules_global_path');
}

/** Creates the global rules file empty if it does not exist yet, and returns
 *  its path. One round trip replaces a get-then-create dance that could not
 *  distinguish "absent" from "exists and empty". */
export function rulesGlobalEnsure(): Promise<string> {
	return invoke<string>('rules_global_ensure');
}

/** Assembled rules report for the strip chips; reads the same sources the
 *  next turn will, so the chips never disagree with what the model receives. */
export function rulesReport(
	projectRoot: string | null,
	providerInstructions: string | null,
	enabled: RulesEnabled
): Promise<RulesReport> {
	return invoke<RulesReport>('rules_report', {
		projectRoot,
		providerInstructions,
		enabled
	});
}

// ---------------------------------------------------------------------------
// Phase 1b: local AI tools discovery (commands/tools.rs)
// ---------------------------------------------------------------------------

/** One discovered local AI server (mirrors Rust `DiscoveredTool`). */
export interface DiscoveredTool {
	/** Normalized server root — the dedupe key across scans. */
	base_url: string;
	/** Machine-readable id: `ollama` | `llamacpp` | `lmstudio` | `openai` |
	 *  `comfyui` | `a1111` | `imagination`. The view maps it to a name. */
	tool: string;
	/** `text` = chat models (can become a provider via "Use"); `image` =
	 *  generation tool (capability for the skills/agent layer). */
	capability: 'text' | 'image';
	/** Served model ids, capped by the scanner. ComfyUI lists its diffusion
	 *  models and checkpoints; other generation tools none. */
	models: string[];
	/** One-line server info (version, context window, device); null = none. */
	detail: string | null;
	/** The server answered but wants authentication (Imagination Studio's
	 *  access key). Discovery never sends a key itself. */
	auth_required: boolean;
}

/** One scan run (mirrors Rust `ScanReport`). */
export interface ScanReport {
	tools: DiscoveredTool[];
	/** Epoch milliseconds when the scan completed. */
	scanned_at: number;
	/** Candidate endpoints probed — a scan that found nothing is
	 *  distinguishable from one that never ran. */
	probed: number;
}

/** Scans the localhost default ports and the given user-registered bases for
 *  local AI servers. Best-effort per endpoint; only client-init failure is
 *  fatal. Probes carry no credentials and follow no redirects. */
export function scanTools(extraBases: string[]): Promise<ScanReport> {
	return invoke<ScanReport>('scan_tools', { extraBases });
}

/** Scans ONE user-supplied host (name, IP, `host:port` or a pasted URL) for
 *  AI tools: the well-known tool ports on that host are fingerprinted with
 *  the same probes as the localhost scan. Results are listed for the user to
 *  register — nothing is persisted by the scan itself. */
export function scanHost(host: string): Promise<ScanReport> {
	return invoke<ScanReport>('scan_host', { host });
}

/** One field of a ComfyUI workflow the model may set. */
export interface ComfyParam {
	key: string;
	label: string;
	kind: 'text' | 'int' | 'float' | 'bool' | 'choice';
	default: unknown;
	min: number | null;
	max: number | null;
	choices: string[];
}

/** ComfyUI's official templates that run on one server (commands/comfy_workflows.rs). */
export interface ComfyCatalog {
	base: string;
	comfyVersion: string;
	templatesVersion: string;
	scannedAt: number;
	checked: number;
	workflows: {
		name: string;
		title: string;
		description: string;
		media: string;
		params: ComfyParam[];
		files: { key: string; label: string; kind: string }[];
	}[];
	/** Checked templates that do not run on this server, and why. */
	skipped?: {
		name: string;
		title: string;
		media: string;
		reason: 'models' | 'unsupported' | 'fixed' | 'unreadable';
		detail: string;
	}[];
	off: string[];
}

export function comfyWorkflowsGet(base: string): Promise<ComfyCatalog | null> {
	return invoke<ComfyCatalog | null>('comfy_workflows_get', { base });
}

/** Matches the server's template list against the model files it holds. */
export function comfyWorkflowsScan(base: string): Promise<ComfyCatalog> {
	return invoke<ComfyCatalog>('comfy_workflows_scan', { base });
}

export function comfyWorkflowSwitch(base: string, name: string, on: boolean): Promise<ComfyCatalog> {
	return invoke<ComfyCatalog>('comfy_workflow_switch', { base, name, on });
}

// ---------------------------------------------------------------------------
// Phase 1c: skills library (commands/skills.rs)
// ---------------------------------------------------------------------------

export type SkillSourceKind = 'dir' | 'file';

/** One discovered skill (mirrors Rust `SkillEntry`) — metadata only; the
 *  body is fetched on demand via `skillsRead` for the preview pane. */
export interface SkillEntry {
	/** Canonical file path — the identity key for enable/disable. */
	path: string;
	name: string;
	/** The `/name` form of the name — what the chat picker inserts. */
	slug: string;
	description: string;
	group: string;
	tags: string[];
	enabled: boolean;
	/** Registered source this skill was discovered under. */
	source: string;
}

/** One source row of the library (mirrors Rust `SkillSourceInfo`). */
export interface SkillSourceInfo {
	path: string;
	kind: SkillSourceKind;
	/** Skills discovered under this source. */
	skill_count: number;
	/** The registered path no longer resolves — offer removal. */
	stale: boolean;
}

/** A reference document of a skill directory (mirrors Rust `SkillRef`) —
 *  not a library entry; loadable in chat via `/name`, inheriting the owning
 *  skill's enabled state. */
export interface SkillRef {
	/** Lower-cased file name without extension. */
	name: string;
	/** The `/name` form of the name — what the chat picker inserts. */
	slug: string;
	path: string;
	/** Canonical path of the owning skill's SKILL.md. */
	skill: string;
	enabled: boolean;
}

/** One scan run (mirrors Rust `SkillsReport`). */
export interface SkillsReport {
	skills: SkillEntry[];
	refs: SkillRef[];
	sources: SkillSourceInfo[];
	/** Best-effort scan problems; non-fatal, the report carries what was
	 *  found regardless. */
	issues: string[];
	/** Epoch milliseconds when the scan completed. */
	scanned_at: number;
}

/** A skill body for the preview pane (mirrors Rust `SkillBody`). */
export interface SkillBody {
	/** Frontmatter stripped; empty for a file that is all frontmatter. */
	body: string;
	/** True when the file exceeded the per-skill cap and was cut. */
	truncated: boolean;
}

/** One enable/disable change of a batch toggle. */
export interface SkillEnableChange {
	path: string;
	enabled: boolean;
}

/** Scans all registered sources and syncs the registry (skills whose files
 *  were deleted are pruned from the disable list). */
export function skillsScan(): Promise<SkillsReport> {
	return invoke<SkillsReport>('skills_scan');
}

/** Registers a source (a directory to walk, or a single Markdown file) and
 *  rescans; duplicate registrations are ignored. */
export function skillsAddSource(path: string, kind: SkillSourceKind): Promise<SkillsReport> {
	return invoke<SkillsReport>('skills_add_source', { path, kind });
}

/** Unregisters a source and rescans. */
export function skillsRemoveSource(path: string): Promise<SkillsReport> {
	return invoke<SkillsReport>('skills_remove_source', { path });
}

/** Applies enable/disable changes (a batch — a group toggle is one call)
 *  and rescans, so the returned report reflects the new state. */
export function skillsSetEnabled(changes: SkillEnableChange[]): Promise<SkillsReport> {
	return invoke<SkillsReport>('skills_set_enabled', { changes });
}

/** Reads one skill's body (frontmatter stripped, capped) for the preview.
 *  The path must be a Markdown file inside a registered skills source —
 *  Rust rejects anything else, so a preview call can never surface an
 *  arbitrary file. */
export function skillsRead(path: string): Promise<SkillBody> {
	return invoke<SkillBody>('skills_read', { path });
}

/** Opens a URL in the user's default browser. Rust applies the same guard a
 *  web_fetch gets (http/https only, no embedded credentials, no blocked
 *  address ranges), so a chip click can never hand a dangerous scheme or a
 *  localhost/metadata target to the desktop environment. */
export function openExternalUrl(url: string): Promise<void> {
	return invoke<void>('open_external_url', { url });
}

/** One git-changed path, relative to the repo root (2a). `status` is one of
 *  modified | added | deleted | renamed | untracked | conflicted. */
export interface GitStatusEntry {
	path: string;
	status: string;
	/** True when the index differs from HEAD for this path (staged for the
	 *  next commit) — the source-control pane splits stage/unstage on it. */
	staged: boolean;
	/** True when the worktree differs from the index (also untracked and
	 *  conflicted): a file staged and edited again carries both flags. */
	unstaged: boolean;
}

/** Worst status inside a directory, repo-root-relative ("" = root). */
export interface GitDirRollup {
	dir: string;
	status: string;
}

export interface GitStatus {
	is_repo: boolean;
	branch: string | null;
	head_short: string | null;
	has_upstream: boolean;
	ahead: number;
	behind: number;
	submodules: boolean;
	/** A merge is open: finished by a commit, or taken back. */
	merging: boolean;
	/** Absolute repo workdir; entry/rollup paths are relative to it. Null
	 *  for non-repos. */
	repo_root: string | null;
	entries: GitStatusEntry[];
	dir_rollup: GitDirRollup[];
	truncated: boolean;
}

/** Git status for the workspace folder (2a, read-only): repo detection +
 *  per-file changes + dir rollup + ahead/behind against the LOCAL upstream
 *  ref (no network). */
export function gitStatus(path: string): Promise<GitStatus> {
	return invoke<GitStatus>('git_status', { path });
}

// -- GitHub (Phase 2b) -------------------------------------------------------

/** Presence-only auth state: the token itself never crosses IPC. */
export interface GithubAuthStatus {
	token_present: boolean;
	/** The `gh` CLI is on PATH — offers one-click credential import. */
	gh_present: boolean;
}

/** The verified account behind a stored token (login + display name). */
export interface GithubUser {
	login: string;
	name: string | null;
}

export interface GithubRepo {
	name: string;
	full_name: string;
	private: boolean;
	clone_url: string;
	ssh_url: string;
	default_branch: string | null;
	updated_at: string | null;
	pushed_at: string | null;
}

export function githubAuthStatus(): Promise<GithubAuthStatus> {
	return invoke<GithubAuthStatus>('github_auth_status');
}

/** Stores a pasted PAT and verifies it against /user; the login comes back,
 *  the token does not. */
export function githubSaveToken(baseUrl: string, token: string): Promise<GithubUser> {
	return invoke<GithubUser>('github_save_token', { baseUrl, token });
}

/** One-click import of the `gh` CLI credential — read, stored and verified
 *  inside Rust; the token never crosses IPC. */
export function ghImportToken(baseUrl: string): Promise<GithubUser> {
	return invoke<GithubUser>('gh_import_token', { baseUrl });
}

export function githubDisconnect(): Promise<void> {
	return invoke<void>('github_disconnect');
}

export function githubListRepos(baseUrl: string): Promise<GithubRepo[]> {
	return invoke<GithubRepo[]>('github_list_repos', { baseUrl });
}

/** Clones `url` into `target` (absolute, must not exist yet). */
export function gitClone(baseUrl: string, url: string, target: string): Promise<string> {
	return invoke<string>('git_clone', { baseUrl, url, target });
}

/** Creates a repository with the stored token; the name follows the slug charset. */
export function githubRepoCreate(
	baseUrl: string,
	name: string,
	privateRepo: boolean,
): Promise<GithubRepo> {
	return invoke('github_repo_create', { baseUrl, name, private: privateRepo });
}

// -- GitHub REST: PRs, issues, comments (Phase 2e) ----------------------------

/** Stable failure codes the REST commands reject with. The UI maps them to a
 *  reconnect prompt (`auth`), a "not available" state (`rate`) or a plain
 *  error — never retries in a loop. */
export interface GithubApiFailure {
	code: 'input' | 'auth' | 'rate' | 'http' | 'network';
	message: string;
}

/** Normalizes whatever `invoke` rejected with into a GithubApiFailure. */
export function asGithubFailure(err: unknown): GithubApiFailure {
	if (
		typeof err === 'object' &&
		err !== null &&
		'code' in err &&
		'message' in err &&
		typeof (err as GithubApiFailure).code === 'string'
	) {
		return err as GithubApiFailure;
	}
	return { code: 'network', message: String(err) };
}

export interface GithubPull {
	number: number;
	title: string;
	state: string;
	author: string;
	head: string;
	base: string;
	html_url: string;
	/** Display-capped PR body, shown when the row is opened. */
	body: string;
	created_at: string;
}

export interface GithubIssue {
	number: number;
	title: string;
	state: string;
	author: string;
	comments: number;
	/** Display-capped issue body, shown when the row is opened. */
	body: string;
}

export interface GithubComment {
	id: number;
	author: string;
	created_at: string;
	body: string;
}

export interface GithubRateLimit {
	limit: number;
	remaining: number;
	/** Unix seconds when the core quota resets. */
	reset: number;
}

export function githubPrList(
	baseUrl: string,
	owner: string,
	repo: string
): Promise<GithubPull[]> {
	return invoke<GithubPull[]>('github_pr_list', { baseUrl, owner, repo });
}

/** Remote branch names — a PR head/base must be one of these (GitHub rejects
 *  anything else with "head invalid"). */
export function githubBranchList(
	baseUrl: string,
	owner: string,
	repo: string
): Promise<string[]> {
	return invoke<string[]>('github_branch_list', { baseUrl, owner, repo });
}

export function githubPrCreate(
	baseUrl: string,
	owner: string,
	repo: string,
	title: string,
	body: string,
	head: string,
	baseBranch: string
): Promise<GithubPull> {
	return invoke<GithubPull>('github_pr_create', {
		baseUrl,
		owner,
		repo,
		title,
		body,
		head,
		baseBranch
	});
}

export function githubIssueList(
	baseUrl: string,
	owner: string,
	repo: string
): Promise<GithubIssue[]> {
	return invoke<GithubIssue[]>('github_issue_list', { baseUrl, owner, repo });
}

export function githubIssueComment(
	baseUrl: string,
	owner: string,
	repo: string,
	number: number,
	body: string
): Promise<GithubComment> {
	return invoke<GithubComment>('github_issue_comment', {
		baseUrl,
		owner,
		repo,
		number,
		body
	});
}

/** The comment list of one issue; the row detail shows it next to the body. */
export function githubIssueComments(
	baseUrl: string,
	owner: string,
	repo: string,
	number: number
): Promise<GithubComment[]> {
	return invoke<GithubComment[]>('github_issue_comments', {
		baseUrl,
		owner,
		repo,
		number
	});
}

export function githubCommitComments(
	baseUrl: string,
	owner: string,
	repo: string,
	sha: string
): Promise<GithubComment[]> {
	return invoke<GithubComment[]>('github_commit_comments', {
		baseUrl,
		owner,
		repo,
		sha
	});
}

/** Posts a review comment on one commit; the detail pane refetches the
 *  list afterwards so the new comment shows up immediately. */
export function githubCommitComment(
	baseUrl: string,
	owner: string,
	repo: string,
	sha: string,
	body: string
): Promise<GithubComment> {
	return invoke<GithubComment>('github_commit_comment', {
		baseUrl,
		owner,
		repo,
		sha,
		body
	});
}

export function githubRateLimit(baseUrl: string): Promise<GithubRateLimit> {
	return invoke<GithubRateLimit>('github_rate_limit', { baseUrl });
}

export interface GithubRepoInfo {
	default_branch: string;
	/** `owner/repo` this repository was forked from. */
	parent: string | null;
	parent_default_branch: string;
}

export function githubRepoInfo(
	baseUrl: string,
	owner: string,
	repo: string
): Promise<GithubRepoInfo> {
	return invoke<GithubRepoInfo>('github_repo_info', { baseUrl, owner, repo });
}

export interface GithubRemote {
	/** `owner/repo` */
	slug: string;
	/** The current branch tracks this remote. */
	tracked: boolean;
}

/** The workspace repo's remotes on the configured GitHub host. */
export function githubRepoRemotes(path: string, baseUrl: string): Promise<GithubRemote[]> {
	return invoke<GithubRemote[]>('github_repo_remotes', { path, baseUrl });
}

/** `owner/repo` of the open workspace repo's origin remote; null when the
 *  origin is not a GitHub-style path. */
export function githubRepoOrigin(path: string, baseUrl?: string): Promise<string | null> {
	// With `baseUrl` an origin on another host (GitLab, Bitbucket) is null too.
	return invoke<string | null>('github_repo_origin', { path, baseUrl });
}

// -- Source control (Phase 2c) -----------------------------------------------

/** Worktree-vs-HEAD diff for one file; past the backend cap the remainder is
 *  dropped and `truncated` says so. Binary files carry no text. */
export interface GitDiff {
	file: string;
	text: string;
	truncated: boolean;
	binary: boolean;
}

export interface GitBranchInfo {
	name: string;
	is_head: boolean;
}

export interface GitBranches {
	current: string | null;
	branches: GitBranchInfo[];
}

/** Pull outcome: up-to-date | merged | conflicts — the conflicts list is only
 *  populated in the last case. */
export interface GitPullResult {
	outcome: string;
	conflicts: string[];
}

export function gitDiff(path: string, file: string): Promise<GitDiff> {
	return invoke<GitDiff>('git_diff', { path, file });
}

export function gitStage(path: string, files: string[]): Promise<void> {
	return invoke<void>('git_stage', { path, files });
}

/** Drops the unstaged changes of the files: tracked ones return to the
 *  index state, untracked ones go to the system trash. */
export function gitDiscard(path: string, files: string[]): Promise<void> {
	return invoke<void>('git_discard', { path, files });
}

export function gitUnstage(path: string, files: string[]): Promise<void> {
	return invoke<void>('git_unstage', { path, files });
}

/** Commits the staged index with the user's git identity; resolves to the
 *  short sha. */
export function gitCommit(path: string, message: string): Promise<string> {
	return invoke<string>('git_commit', { path, message });
}

export function gitBranches(path: string): Promise<GitBranches> {
	return invoke<GitBranches>('git_branches', { path });
}

/** Switches the branch; refuses with the conflicting paths listed when local
 *  changes would be overwritten. */
export function gitCheckout(path: string, branch: string): Promise<void> {
	return invoke<void>('git_checkout', { path, branch });
}

/** Takes an open merge back: files and index as before the pull. */
export function gitMergeAbort(path: string): Promise<void> {
	return invoke<void>('git_merge_abort', { path });
}

/** Pull = fetch + merge (never rebase). */
export function gitPull(path: string, baseUrl: string): Promise<GitPullResult> {
	return invoke<GitPullResult>('git_pull', { path, baseUrl });
}

/** Pushes the current branch; never forced. Resolves to the branch name. */
export function gitPush(path: string, baseUrl: string): Promise<string> {
	return invoke<string>('git_push', { path, baseUrl });
}

// -- Phase 2d: commit history -------------------------------------------------

export interface GitCommitInfo {
	oid: string;
	summary: string;
	body: string;
	author: string;
	email: string;
	/** Unix seconds of the commit date. */
	time: number;
	/** First parent = the line the commit continues; the rest are merged in. */
	parents: string[];
	/** Local branch names, tag names and the HEAD marker on this commit. */
	refs: string[];
	/** A remote-tracking ref reaches this commit — GitHub-side state (review
	 *  comments) only exists once the commit is pushed. */
	pushed: boolean;
}

export interface GitLogPage {
	commits: GitCommitInfo[];
	has_more: boolean;
}

export interface GitCommitFile {
	path: string;
	status: string;
}

export interface GitCommitFiles {
	files: GitCommitFile[];
	truncated: boolean;
}

export interface GitTagInfo {
	name: string;
	/** The commit the tag resolves to (annotated tags peeled). */
	oid: string;
}

/** One page of topological history, newest first; `skip` pages deeper. */
export function gitLog(path: string, skip: number): Promise<GitLogPage> {
	return invoke<GitLogPage>('git_log', { path, skip });
}

/** Files a commit changed against its first parent (root: against empty). */
export function gitCommitFiles(path: string, oid: string): Promise<GitCommitFiles> {
	return invoke<GitCommitFiles>('git_commit_files', { path, oid });
}

export function gitTagList(path: string): Promise<GitTagInfo[]> {
	return invoke<GitTagInfo[]>('git_tag_list', { path });
}