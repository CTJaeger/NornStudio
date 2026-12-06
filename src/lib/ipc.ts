/**
 * Typed bridge to the Rust IPC commands (src-tauri/src/commands/).
 *
 * Every command has exactly one typed wrapper here; views never call
 * `invoke` directly, so command signatures stay in one auditable place.
 */
import { invoke } from '@tauri-apps/api/core';

/** One entry of a directory listing (mirrors Rust `DirEntry`). */
export interface DirEntry {
	name: string;
	path: string;
	is_dir: boolean;
	is_symlink: boolean;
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

/** Lists one directory level; rejects invalid paths and >1000-entry dirs. */
export function listDir(path: string): Promise<DirListing> {
	return invoke<DirListing>('list_dir', { path });
}

/** Reads a text file (max 5 MiB, UTF-8); binary/oversized files are rejected. */
export function readTextFile(path: string): Promise<string> {
	return invoke<string>('read_text_file', { path });
}

/**
 * Reads an image/binary file as raw bytes. Tauri returns `ipc::Response`
 * payloads as an ArrayBuffer, avoiding a JSON array of millions of numbers.
 */
export function readImageFile(path: string): Promise<ArrayBuffer> {
	return invoke<ArrayBuffer>('read_image_file', { path });
}

/** Writes text back (atomic temp+rename); same size cap as reading. */
export function writeTextFile(path: string, content: string): Promise<void> {
	return invoke<void>('write_text_file', { path, content });
}

/** App name + version, straight from the crate manifest. */
export function appInfo(): Promise<AppInfo> {
	return invoke<AppInfo>('app_info');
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
}

/** One chat turn sent to a provider. */
export interface ChatMessage {
	role: 'user' | 'assistant' | 'system';
	content: string;
}

/** Token usage reported by a backend, when available. */
export interface Usage {
	input_tokens: number | null;
	output_tokens: number | null;
}

/** Streamed chat event (mirrors Rust `ChatEvent`, tagged by `type`). */
export type ChatEvent =
	| { type: 'delta'; text: string }
	| { type: 'done'; usage: Usage | null }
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

/** Whether a secret is stored for a provider (presence only, never the value). */
export function keyPresent(providerId: string): Promise<boolean> {
	return invoke<boolean>('key_present', { providerId });
}

/** Connects a Claude subscription: runs `claude setup-token` in Rust and
 *  stores the token in the keyring/vault; the token never reaches the UI. */
export function connectSubscription(providerId: string): Promise<void> {
	return invoke<void>('subscription_connect', { providerId });
}

/** Starts a streaming chat turn; events arrive on `chat://<channel>`. */
export function chatStream(
	channel: string,
	config: ProviderConfig,
	messages: ChatMessage[]
): Promise<void> {
	return invoke<void>('chat_stream', { channel, config, messages });
}

/** Aborts the running stream for a channel; partial text stays as final. */
export function chatCancel(channel: string): Promise<void> {
	return invoke<void>('chat_cancel', { channel });
}

/** Current slot usage + governor cap for a provider (status strip). */
export function chatStatus(config: ProviderConfig): Promise<ChatStatus> {
	return invoke<ChatStatus>('chat_status', { config });
}

/** Connection test: lists the models a provider's backend offers. */
export function providerModels(config: ProviderConfig): Promise<string[]> {
	return invoke<string[]>('provider_models_with_key', { config });
}