/**
 * Tools store (Phase 1b): local AI tools discovery state — the latest scan
 * report, the user-registered endpoints, and last-seen stamps.
 *
 * Scanning itself lives in Rust (commands/tools.rs): localhost default ports
 * plus exactly the registered bases below, short timeouts, no credentials,
 * no redirects. The store keeps the registration list and the last-seen map
 * in localStorage (metadata only — a tool's API key travels through the
 * provider keyring flow when the tool is used as a provider, never here).
 *
 * "Use" turns a discovered TEXT tool into a provider record on the chat
 * store (openai_compat, base URL pointed at the tool), so local models
 * become selectable in chat immediately; generation tools stay capabilities
 * for the skills/agent layer (Phase 3).
 */
import { browser } from '$app/env';
import {
	scanHost as scanHostCommand,
	scanTools,
	probeServer,
	type DiscoveredTool
} from '../ipc';
import { chat } from './chat.svelte';
import { saveLocal } from './storage';
import { ui } from './ui.svelte';
import { t } from '../i18n';

const REGISTERED_KEY = 'ai-studio.tools.registered';
const LAST_SEEN_KEY = 'ai-studio.tools.lastseen';
const LAST_SCAN_KEY = 'ai-studio.tools.lastscan';
/** Upper bound on the registration list (mirrors the Rust scan cap). */
const MAX_REGISTERED = 32;
/** Upper bound on persisted last-seen stamps (oldest dropped on overflow). */
const MAX_LAST_SEEN = 64;

/** API flavor a user declares when registering an endpoint; `auto` lets the
 *  scanner's fingerprint decide. */
export type ToolFlavor =
	| 'auto'
	| 'ollama'
	| 'openai'
	| 'lmstudio'
	| 'llamacpp'
	| 'comfyui'
	| 'a1111'
	| 'imagination';

const FLAVORS: readonly ToolFlavor[] = [
	'auto',
	'ollama',
	'openai',
	'lmstudio',
	'llamacpp',
	'comfyui',
	'a1111',
	'imagination'
];

/** A user-registered endpoint, probed on every scan. */
export interface RegisteredTool {
	id: string;
	name: string;
	baseUrl: string;
	flavor: ToolFlavor;
}

/** Loads the registration list, validating every field (stale/foreign data
 *  is dropped per-entry instead of crashing — same posture as the chat and
 *  rules stores). */
function loadRegistered(): RegisteredTool[] {
	if (!browser) return [];
	try {
		const raw = localStorage.getItem(REGISTERED_KEY);
		if (!raw) return [];
		const parsed: unknown = JSON.parse(raw);
		if (!Array.isArray(parsed)) return [];
		const out: RegisteredTool[] = [];
		for (const entry of parsed.slice(0, MAX_REGISTERED)) {
			if (
				typeof entry === 'object' &&
				entry !== null &&
				typeof (entry as RegisteredTool).id === 'string' &&
				typeof (entry as RegisteredTool).name === 'string' &&
				typeof (entry as RegisteredTool).baseUrl === 'string'
			) {
				const e = entry as RegisteredTool;
				// Same http(s)+no-whitespace posture as registerTool: a
				// foreign or hand-edited entry that could never scan must not
				// load as a permanent "Not found" row.
				if (!/^https?:\/\/\S+$/i.test(e.baseUrl)) continue;
				out.push({
					id: e.id,
					name: e.name,
					baseUrl: e.baseUrl,
					flavor: FLAVORS.includes(e.flavor) ? e.flavor : 'auto'
				});
			}
		}
		return out;
	} catch {
		return [];
	}
}

/** Loads the timestamp of the last scan, so the AI & Models card can tell
 *  the truth across launches instead of "never scanned" after a restart. */
function loadLastScan(): number | null {
	if (!browser) return null;
	try {
		const raw = localStorage.getItem(LAST_SCAN_KEY);
		const n = raw === null ? NaN : Number(raw);
		return Number.isFinite(n) && n > 0 ? n : null;
	} catch {
		return null;
	}
}

/** Loads the last-seen map (baseUrl → epoch ms), keeping only the newest
 *  MAX_LAST_SEEN entries. */
function loadLastSeen(): Record<string, number> {
	if (!browser) return {};
	try {
		const raw = localStorage.getItem(LAST_SEEN_KEY);
		if (!raw) return {};
		const parsed: unknown = JSON.parse(raw);
		if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) return {};
		const entries = Object.entries(parsed as Record<string, unknown>)
			.filter(
				(entry): entry is [string, number] =>
					typeof entry[1] === 'number' && Number.isFinite(entry[1]) && entry[1] > 0
			)
			.sort((a, b) => b[1] - a[1])
			.slice(0, MAX_LAST_SEEN);
		return Object.fromEntries(entries);
	} catch {
		return {};
	}
}

/** The declared flavor for a discovered tool id — the scanner's ids are a
 *  subset of the flavors; anything unexpected registers as `auto`. */
export function flavorForTool(toolId: string): ToolFlavor {
	return FLAVORS.includes(toolId as ToolFlavor) ? (toolId as ToolFlavor) : 'auto';
}

/** Display name for a tool id — proper nouns stay literal, the generic
 *  label goes through i18n. */
export function toolDisplayName(toolId: string): string {
	switch (toolId) {
		case 'openai':
			return t('tools.tool.openai');
		case 'ollama':
			return 'Ollama';
		case 'llamacpp':
			return 'llama.cpp';
		case 'lmstudio':
			return 'LM Studio';
		case 'comfyui':
			return 'ComfyUI';
		case 'a1111':
			return 'Stable Diffusion WebUI';
		case 'imagination':
			return 'Imagination Studio';
		default:
			return toolId;
	}
}

/** Record ids use the same scheme as the chat store's conversation/provider
 *  ids (`crypto.randomUUID` works in this webview — the chat store already
 *  depends on it). */
function newToolId(): string {
	return crypto.randomUUID();
}

class ToolsStore {
	/** Latest scan result (empty until the first scan). */
	tools = $state<DiscoveredTool[]>([]);
	/** User-registered endpoints, persisted. */
	registered = $state<RegisteredTool[]>(loadRegistered());
	/** baseUrl → epoch ms of the last scan that found it, persisted. */
	lastSeen = $state<Record<string, number>>(loadLastSeen());
	/** True while a scan runs (drives the Rescan button + activity status). */
	scanning = $state(false);
	lastScanAt = $state<number | null>(loadLastScan());
	lastProbed = $state<number | null>(null);
	/** Results of the last host scan (session-only — registering a tool is
	 *  what makes it persistent). */
	hostResults = $state<DiscoveredTool[]>([]);
	/** The host the current `hostResults` belong to (null = never scanned). */
	hostScannedFor = $state<string | null>(null);
	/** True while a host scan runs (drives the host-scan button). */
	scanningHost = $state(false);
	/** A scan requested while one was running — re-run after it finishes so
	 *  a registration during an in-flight scan is never silently dropped. */
	private scanPending = false;

	/** Runs one scan: localhost defaults + the registered bases. Re-entrant
	 *  calls set the pending flag instead of being lost. */
	async scan(): Promise<void> {
		if (this.scanning) {
			this.scanPending = true;
			return;
		}
		this.scanning = true;
		ui.setActivity('tools', t('tools.scanning'));
		try {
			const report = await scanTools(this.registered.map((r) => r.baseUrl));
			this.tools = report.tools;
			this.lastScanAt = report.scanned_at;
			this.persistLastScan();
			this.lastProbed = report.probed;
			this.syncProviderFlavors(report.tools);
			// Refresh the last-seen stamp for everything found (reassigned,
			// not mutated — the runes reactivity contract).
			const next = { ...this.lastSeen };
			let changed = false;
			for (const tool of report.tools) {
				if (next[tool.base_url] !== report.scanned_at) {
					next[tool.base_url] = report.scanned_at;
					changed = true;
				}
			}
			if (changed) {
				// Cap during the session, not just on reload: auto-rescan
				// plus churned registrations must not grow the map without
				// bound.
				this.lastSeen = Object.fromEntries(
					Object.entries(next)
						.sort((a, b) => b[1] - a[1])
						.slice(0, MAX_LAST_SEEN)
				);
				this.persistLastSeen();
			}
		} catch (err) {
			ui.setStatus(String(err));
		} finally {
			this.scanning = false;
			ui.setActivity('tools', null);
			if (this.scanPending) {
				this.scanPending = false;
				void this.scan();
			}
		}
	}

	/** Scans one user-supplied host (name, IP, `host:port` or a pasted URL)
	 *  for AI tools — the "tools on another machine" case. The Rust command
	 *  validates the input and probes the well-known tool ports; failures
	 *  surface as a status message and the previous results stay untouched. */
	async scanHost(raw: string): Promise<void> {
		const trimmed = raw.trim();
		if (trimmed.length === 0 || this.scanningHost) return;
		this.scanningHost = true;
		try {
			const report = await scanHostCommand(trimmed);
			this.hostResults = report.tools;
			this.hostScannedFor = trimmed;
			this.syncProviderFlavors(report.tools);
		} catch (err) {
			ui.setStatus(String(err));
		} finally {
			this.scanningHost = false;
		}
	}

	/** Registered endpoints the latest scan did NOT find — the offline rows
	 *  (a tool that was seen before shows its last-seen stamp). */
	get offlineRegistered(): RegisteredTool[] {
		const found = new Set(this.tools.map((tool) => tool.base_url));
		return this.registered.filter((r) => !found.has(r.baseUrl));
	}

	/** True when a discovered base is already in the registration list — the
	 *  row's Register button hides for it (both sides are canonicalized the
	 *  same way, so a case-insensitive compare is enough). */
	isRegistered(baseUrl: string): boolean {
		const lower = baseUrl.toLowerCase();
		return this.registered.some((r) => r.baseUrl.toLowerCase() === lower);
	}

	/** True when the tool is already wired as a chat provider — the row's
	 *  "Use" button then shows its inert in-chat state instead of offering
	 *  "Use" again: a tool that is ready must not look like it still needs
	 *  doing. */
	isInChat(tool: DiscoveredTool): boolean {
		const id = providerIdFor(tool.base_url);
		return chat.providers.some((p) => p.id === id);
	}

	/** Stamps the scanner's flavor onto providers that already exist for a
	 *  found tool's URL. Providers created before the flavor stamp existed
	 *  (every openai_compat provider showed the generic chip icon) pick up
	 *  their dedicated icon at the next scan without the user re-clicking
	 *  "Use" — which the inert in-chat state no longer offers. Touches
	 *  existing records only; registers nothing. */
	private syncProviderFlavors(tools: DiscoveredTool[]): void {
		for (const tool of tools) {
			const id = providerIdFor(tool.base_url);
			const p = chat.providers.find((x) => x.id === id);
			if (p && p.tool_flavor !== tool.tool) chat.patchProvider(id, { tool_flavor: tool.tool });
		}
	}

	/** Scanner flavor for a provider id, for icon lookups that must not wait
	 *  for a scan: discovered tools first (this session's fingerprints), then
	 *  the persisted registration list (the Register button stores the
	 *  discovered flavor). Null when nothing matches — the caller falls back
	 *  to the protocol-kind icon. */
	flavorForProviderId(providerId: string): string | null {
		for (const tool of this.tools) {
			if (providerIdFor(tool.base_url) === providerId) return tool.tool;
		}
		for (const tool of this.hostResults) {
			if (providerIdFor(tool.base_url) === providerId) return tool.tool;
		}
		for (const reg of this.registered) {
			if (reg.flavor === 'auto') continue;
			if (providerIdFor(reg.baseUrl) === providerId) return reg.flavor;
		}
		return null;
	}

	/** Validates and registers an endpoint. Returns true on success (the
	 *  view clears its form); failures surface as a status message. A scan
	 *  runs immediately so the row appears (or stays "not found") at once. */
	registerTool(name: string, baseUrl: string, flavor: ToolFlavor): boolean {
		const trimmedName = name.trim();
		const trimmedUrl = baseUrl.trim();
		if (trimmedName.length === 0 || trimmedName.length > 64) {
			ui.setStatus(t('tools.invalidName'));
			return false;
		}
		// http(s) only, no whitespace anywhere — the Rust scanner re-validates
		// with the same posture; this is the fast user-facing check.
		if (!/^https?:\/\/\S+$/i.test(trimmedUrl) || trimmedUrl.length > 256) {
			ui.setStatus(t('tools.invalidUrl'));
			return false;
		}
		// Canonicalize exactly like the Rust scanner's normalize_base (both
		// engines implement the WHATWG URL standard): lowercased scheme/host,
		// default ports dropped, trailing slashes removed. Without this the
		// scan's normalized base_url never matches the registered entry —
		// the tool would show a stale "Not found" row next to its live one.
		let canonical: string;
		try {
			canonical = new URL(trimmedUrl).href.replace(/\/+$/, '');
		} catch {
			ui.setStatus(t('tools.invalidUrl'));
			return false;
		}
		if (this.registered.length >= MAX_REGISTERED) {
			ui.setStatus(t('tools.tooMany'));
			return false;
		}
		const dup = this.registered.some(
			(r) => r.baseUrl.toLowerCase() === canonical.toLowerCase()
		);
		if (dup) {
			ui.setStatus(t('tools.duplicate'));
			return false;
		}
		this.registered = [
			...this.registered,
			{ id: newToolId(), name: trimmedName, baseUrl: canonical, flavor }
		];
		this.persistRegistered();
		ui.setStatus(t('tools.registeredNow').replace('{name}', trimmedName), 'ok');
		void this.scan();
		return true;
	}

	removeTool(id: string): void {
		const tool = this.registered.find((r) => r.id === id);
		this.registered = this.registered.filter((r) => r.id !== id);
		this.persistRegistered();
		if (tool) ui.setStatus(t('tools.removed').replace('{name}', tool.name), 'ok');
	}

	/** Turns a discovered TEXT tool into a provider record: openai_compat,
	 *  base URL pointed at the tool, model list carried over so the chat
	 *  picker offers what the server serves. An existing record for the same
	 *  tool is updated in place (name, instructions, cached window survive);
	 *  its API key stays in the keyring under the same provider id. */
	async useTool(tool: DiscoveredTool): Promise<void> {
		// A text tool without models would persist a provider with an empty
		// model (blank picker entry, confusing send failures) — the view
		// disables the button; this guard is the backstop.
		if (tool.capability !== 'text' || tool.models.length === 0) return;
		const id = providerIdFor(tool.base_url);
		const existing = chat.providers.find((p) => p.id === id);
		// Keep the user's model pick while the server still serves it — a
		// re-use must not silently swap to whatever model the server lists
		// first.
		const model =
			existing && tool.models.includes(existing.model) ? existing.model : tool.models[0];
		const base = providerBase(tool);
		if (existing) {
			// Merge IN PLACE: addProvider() moves the record to the end of
			// the list, and that reorder could silently change the default
			// active provider (the chat store guards this with
			// patchProvider). The record's instructions, cached window and
			// probe-provenance flags survive untouched.
			chat.patchProvider(id, {
				model,
				base_url: base,
				extra_models: tool.models.slice(1),
				api_models: tool.models,
				tool_flavor: tool.tool
			});
		} else {
			chat.addProvider({
				id,
				name: toolDisplayName(tool.tool),
				kind: 'openai_compat',
				model,
				base_url: base,
				slots_total: null,
				extra_models: tool.models.slice(1),
				api_models: tool.models,
				tool_flavor: tool.tool
			});
		}
		// A local server exposes its context window / slot count via the
		// probe (llama.cpp /props, Ollama /api/show); cache them onto the
		// record right here, or the provider arrives window-unknown — compaction
		// stays ARMED against the conservative fallback floor and the status
		// strip warns the limit is a guess (the probe rules live in
		// chat.cacheProbe, shared with the test path).
		const rec = chat.providers.find((p) => p.id === id);
		if (rec && rec.kind === 'openai_compat') {
			const probe = await probeServer(rec).catch(() => null);
			if (probe && !probe.skipped) chat.cacheProbe(rec, probe);
		}
		const name = existing?.name ?? toolDisplayName(tool.tool);
		ui.setStatus(t('tools.useDone').replace('{name}', name), 'ok');
	}

	/** The endpoint list the chat store rides on every turn (Rust turns it
	 *  into a system-section note and the generate_image tool): the latest
	 *  scan results plus registered endpoints the scan missed, deduped by
	 *  base URL. Empty until the Tools page scans or a registration exists. */
	modelEndpoints(): { name: string; flavor: string; base_url: string }[] {
		const out: { name: string; flavor: string; base_url: string }[] = [];
		const seen = new Set<string>();
		for (const tool of this.tools) {
			if (seen.has(tool.base_url)) continue;
			seen.add(tool.base_url);
			out.push({
				name: toolDisplayName(tool.tool),
				flavor: tool.tool,
				base_url: tool.base_url
			});
		}
		for (const reg of this.registered) {
			if (seen.has(reg.baseUrl)) continue;
			seen.add(reg.baseUrl);
			out.push({ name: reg.name, flavor: reg.flavor, base_url: reg.baseUrl });
		}
		return out;
	}

	private persistRegistered(): void {
		if (browser) saveLocal(REGISTERED_KEY, JSON.stringify(this.registered));
	}

	private persistLastSeen(): void {
		if (browser) saveLocal(LAST_SEEN_KEY, JSON.stringify(this.lastSeen));
	}

	private persistLastScan(): void {
		if (browser && this.lastScanAt !== null) {
			saveLocal(LAST_SCAN_KEY, String(this.lastScanAt));
		}
	}
}

/** The OpenAI-compatible base for a tool: every openai_compat provider posts
 *  to `{base}/chat/completions`, and the wire standard — and every tool we
 *  fingerprint (OpenAI itself, Ollama, llama.cpp, LM Studio) — mounts the API
 *  under `/v1`, so a missing `/v1` is appended; a URL that already carries it
 *  (or a subpath mount like `http://proxy/api/v1`) is used exactly as typed. */
function providerBase(tool: DiscoveredTool): string {
	return tool.base_url.endsWith('/v1') ? tool.base_url : `${tool.base_url}/v1`;
}

/** djb2 hash — collision-breaker for the provider-id slug: two URLs differing
 *  only in punctuation must not collapse to one id and silently overwrite
 *  each other's provider record or keyring entry. */
function hashBaseUrl(baseUrl: string): string {
	let h = 5381;
	for (let i = 0; i < baseUrl.length; i++) {
		h = (h * 33 + baseUrl.charCodeAt(i)) >>> 0;
	}
	return h.toString(36);
}

/** Deterministic provider id for a tool: re-using a tool updates the same
 *  record instead of duplicating it, and the keyring entry (keyed by the
 *  provider id) survives. The hash suffix keeps different URLs on different
 *  ids. */
function providerIdFor(baseUrl: string): string {
	const slug = baseUrl
		.replace(/[^a-zA-Z0-9]+/g, '-')
		.replace(/^-+|-+$/g, '')
		.toLowerCase()
		.slice(0, 24);
	return `tool-${slug}-${hashBaseUrl(baseUrl)}`;
}

export const tools = new ToolsStore();