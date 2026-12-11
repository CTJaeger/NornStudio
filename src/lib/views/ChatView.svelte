<script lang="ts">
/**
 * Chat view (Phase 1): multi-provider streaming chat.
 *
 * - Provider registry with connection tests and key entry (ProviderManager)
 * - Streaming answers rendered as sanitized markdown (local image paths
 *   become thumbnail chips opened in the built-in viewer)
 * - Status strip below the composer: model, slot usage vs. the 75% governor
 *   cap, context estimate vs. the resolved window, the auto-compaction
 *   toggle and its threshold warning (Phase 1 close-out, 2026-12-06)
 */
import { onMount } from 'svelte';
import { t } from '../i18n';
import {
	chat,
	providerModelsList,
	SKILL_TOKEN_TAIL,
	insertSkillToken,
	type MsgSeg,
	type StreamSeg
} from '../stores/chat.svelte';
import { tools } from '../stores/tools.svelte';
import { rules } from '../stores/rules.svelte';
import { settings } from '../stores/settings.svelte';
import { ui } from '../stores/ui.svelte';
import { agents } from '../stores/agents.svelte';
import { renderMarkdown, extractLocalImages, extractCitations } from '../markdown';
import {
	rulesGlobalEnsure,
	skillsScan,
	openExternalUrl,
	readImageFile,
	clipboardReadImage,
	memoryPath,
	type Attachment,
	type CheckpointInfo,
	type RulesEnabled
} from '../ipc';
import { attachmentFromBytes, mimeFromName, visionSupported } from '../attachments';
import { open } from '@tauri-apps/plugin-dialog';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import ProviderManager from './ProviderManager.svelte';
import ImageThumb from '../components/ImageThumb.svelte';
import Icon from '../components/Icon.svelte';
import { providerIcon } from '../icons';

/** Strato avatar for a message: the person icon for users; assistants get
 *  the icon of the provider that produced THIS answer (stamped at send
 *  time) — not the conversation's current provider, so switching providers
 *  mid-chat does not repaint older bubbles. The
 *  provider's tool flavor picks a dedicated icon (llama.cpp head, Ollama)
 *  when it has one; the protocol kind is the fallback. */
/** The path a file tool targets — the one-line log entry in the bubble. */
function toolTarget(args: string): string {
	try {
		const v = JSON.parse(args) as Record<string, unknown>;
		// search logs the pattern: the one line that says what was looked for
		// (checked before `path`, which on a scoped search is just the scope).
		if (typeof v.pattern === 'string') return v.pattern;
		if (typeof v.path === 'string') return v.path;
		// run_command logs the argv inline: the user sees what was asked for.
		if (Array.isArray(v.argv)) return (v.argv as unknown[]).map(String).join(' ');
		return '';
	} catch {
		return '';
	}
}

/** Wall-clock label for a prose block in the flat transcript (the reference
 *  look puts one right-aligned time per paragraph, not per tool row). */
function timeLabel(at?: number): string {
	if (!at) return '';
	return new Date(at).toLocaleTimeString([], {
		hour: '2-digit',
		minute: '2-digit'
	});
}

/** The settled transcript split: flat lines (everything but the trailing
 *  prose block) plus the bubble's final report. `tail: null` means the turn
 *  ended on process activity — no bubble. Returns null when the message has
 *  no persisted segments (legacy / tool-less turns render as one bubble). */
function splitMsgSegs(segs: MsgSeg[] | undefined): { flat: MsgSeg[]; tail: string | null } | null {
	if (!segs?.length) return null;
	let tail: string | null = null;
	for (let i = segs.length - 1; i >= 0; i--) {
		const s = segs[i];
		if (s.kind === 'p') {
			tail = s.text;
			break;
		}
		break; // ended on a tool row or a user line: no bubble
	}
	return { flat: tail === null ? segs : segs.slice(0, -1), tail };
}

/** The live transcript split, same rule: the trailing prose block (while it
 *  streams) is the bubble's final report; everything before it is flat. */
function splitStreamSegs(segs: StreamSeg[]): { flat: StreamSeg[]; tail: string | null } {
	const last = segs[segs.length - 1];
	const tail = last && last.kind === 'prose' ? last.text : null;
	return { flat: tail === null ? segs : segs.slice(0, -1), tail };
}

function avatarName(msg: { role: string; provider?: string }): string {
	if (msg.role === 'user') return 'user';
	const id = msg.provider ?? chat.active?.providerId;
	const p = chat.providers.find((x) => x.id === id);
	if (!p) return 'model';
	// Un-stamped providers (created before the flavor stamp existed) still
	// get their dedicated icon: the tools store knows the flavor of every
	// discovered/registered tool by URL, without waiting for a scan.
	const flavor = p.tool_flavor ?? tools.flavorForProviderId(p.id);
	return providerIcon({ kind: p.kind, tool_flavor: flavor });
}

// The app bar keeps a never-freeze signal while agent tasks run (Phase 3b):
// one activity entry for the whole tree, cleared when the last one ends.
$effect(() => {
	if (agents.live.length === 0) {
		ui.setActivity('agents', null);
	} else if (agents.waiting.length > 0) {
		ui.setActivity('agents', t('agents.appBarWaiting'));
	} else {
		ui.setActivity('agents', t('agents.appBar'));
	}
});

let showProviders = $state(false);
let input = $state('');

/** Checkpoints popover (Phase 3e): the active conversation's rewind points.
 *  Restore asks a second click to confirm — it rewrites the open history,
 *  even though the store snapshots first. */
let showCheckpoints = $state(false);
/** Tab being drag-reordered (4c); plain state, the drag handlers only. */
let dragTabId: string | null = null;
let checkpoints = $state<CheckpointInfo[]>([]);
let confirmRestoreId = $state<string | null>(null);

let cpSeq = 0;
async function refreshCheckpoints(): Promise<void> {
	const id = chat.active?.id;
	if (!id) {
		checkpoints = [];
		return;
	}
	// Conversation swaps can interleave IPC replies; only the newest request
	// may write the list, or another conversation's rows would show.
	const seq = ++cpSeq;
	const list = await chat.checkpointsFor(id);
	if (seq === cpSeq) checkpoints = list;
}

function toggleCheckpoints(): void {
	showCheckpoints = !showCheckpoints;
	confirmRestoreId = null;
	if (showCheckpoints) void refreshCheckpoints();
}

async function snapshotNow(): Promise<void> {
	const conv = chat.active;
	if (!conv) return;
	await chat.snapshot(conv, false);
	void refreshCheckpoints();
}

async function restoreCheckpointRow(id: string): Promise<void> {
	if (confirmRestoreId !== id) {
		confirmRestoreId = id;
		return;
	}
	confirmRestoreId = null;
	const convId = chat.active?.id;
	if (!convId) return;
	if (await chat.restoreCheckpoint(convId, id)) void refreshCheckpoints();
}

async function deleteCheckpointRow(id: string): Promise<void> {
	const convId = chat.active?.id;
	if (!convId) return;
	if (await chat.deleteCheckpoint(convId, id)) void refreshCheckpoints();
}

/** Opens the conversation's memory doc in the code editor; the doc is a real
 *  file in the config dir, so the normal open/save flow applies. */
async function openMemory(): Promise<void> {
	const id = chat.active?.id;
	if (!id) return;
	try {
		const path = await memoryPath(id);
		await ui.openFile(path);
	} catch (err) {
		chat.error = `${t('chat.memoryFailed')}: ${String(err)}`;
	}
}

$effect(() => {
	// A conversation switch invalidates an open popover's list.
	void chat.activeId;
	showCheckpoints = false;
	confirmRestoreId = null;
});
/** Textarea element for the auto-grow effect below. */
let taEl = $state<HTMLTextAreaElement | null>(null);

/* The composer grows with the typed content up to 10 lines, then scrolls
   internally. Runs on `input` — which also covers programmatic clears
   (send); the cap is measured from the computed line box + padding. */
$effect(() => {
	const el = taEl;
	if (el === null) return;
	input;
	el.style.height = 'auto';
	const cs = getComputedStyle(el);
	const line = parseFloat(cs.lineHeight) || 19.5;
	const padY = parseFloat(cs.paddingTop) + parseFloat(cs.paddingBottom);
	const max = 10 * line + padY;
	el.style.height = `${Math.min(el.scrollHeight, max)}px`;
});
// -- /name skill picker ------------------------------------------------------
// The picker offers every loadable skill document (enabled skills plus their
// reference docs); typing a trailing "/token" opens it, selecting inserts the
// token into the composer, and send() extracts the tokens for Rust (which
// resolves them against the registry — unknown names resolve to nothing).
let skillOptions = $state<{ name: string; description: string }[]>([]);
let skillPopupOpen = $state(false);
let skillPopupIndex = $state(0);
let skillQuery = $state('');
/** Guards against a slow scan landing after the picker already moved on. */
let skillToken = 0;
/** Throttle: a burst of picker opens must not fire one full walk per open. */
let lastSkillRefresh = 0;

function refreshSkillOptions(force = false): void {
	const now = Date.now();
	if (!force && now - lastSkillRefresh < 30_000) return;
	lastSkillRefresh = now;
	const token = ++skillToken;
	void skillsScan()
		.then((report) => {
			if (token !== skillToken) return;
			// The token form (slug), not the display name: what the picker
			// offers must be exactly what a /token can resolve to. Two
			// documents can slug alike ("Email Assistant" vs "email-assistant")
			// — the first one wins, so the keyed list stays unique.
			const opts: { name: string; description: string }[] = [];
			const seen = new Set<string>();
			for (const s of report.skills) {
				if (s.enabled && s.slug && !seen.has(s.slug)) {
					seen.add(s.slug);
					opts.push({ name: s.slug, description: s.description });
				}
			}
			for (const r of report.refs) {
				if (r.enabled && r.slug && !seen.has(r.slug)) {
					seen.add(r.slug);
					opts.push({ name: r.slug, description: '' });
				}
			}
			opts.sort((a, b) => a.name.localeCompare(b.name));
			skillOptions = opts;
			// send() intersects extracted tokens with this set, so pasted
			// paths never become invocations.
			chat.syncSkillSlugs(report);
		})
		// A failed scan leaves the picker empty — the turn still sends any
		// tokens the user typed; Rust resolves (or skips) them.
		.catch(() => undefined);
}

const skillMatches = $derived(
	skillQuery === ''
		? skillOptions
		: skillOptions.filter((o) => o.name.toLowerCase().startsWith(skillQuery))
);

/** Follows the trailing `/token` of the composer text: open the picker while
 *  one is being typed, close it the moment the token disappears. */
$effect(() => {
	const m = input.match(SKILL_TOKEN_TAIL);
	if (!m) {
		skillPopupOpen = false;
		return;
	}
	skillQuery = m[2].toLowerCase();
	if (!skillPopupOpen) {
		skillPopupIndex = 0;
		skillPopupOpen = true;
		refreshSkillOptions();
	}
});

// A narrowing query (or a refreshed option list) can shrink the match list
// below the highlighted index — clamp so Enter never applies an invisible
// row.
$effect(() => {
	if (skillPopupIndex >= skillMatches.length) skillPopupIndex = 0;
});

function applySkill(name: string): void {
	input = insertSkillToken(input, name);
	skillPopupOpen = false;
	taEl?.focus();
}

let messagesEl = $state<HTMLElement | null>(null);
/** Rules menu (Phase 1e) open state — lives in the status strip, not Settings. */
let showRulesMenu = $state(false);

/** Citation chips (Phase 1d): click opens the URL in the default browser
 *  through the Rust guard (http/https only, no blocked ranges). The chip shows
 *  the host; the full URL is the tooltip. Opening is best-effort — a refusal
 *  surfaces in the status bar rather than navigating the webview. */
function openCitation(url: string): void {
	openExternalUrl(url).catch((err: unknown) => {
		ui.setStatus(`link: ${String(err)}`);
	});
}

/** Short label for a citation chip: the URL's host keeps chips scannable. */
function citationHost(url: string): string {
	try {
		return new URL(url).host;
	} catch {
		return url;
	}
}
/** The rules chip + menu wrapper: outside-click dismissal compares against
 *  it (the menu needs a way to close besides re-clicking the chip). */
let rulesWrap: HTMLElement | undefined = $state();

/** The skill picker + textarea wrapper: outside-click dismissal compares
 *  against it, like the rules menu does against its chip. */
let pickerWrap: HTMLElement | undefined = $state();

/** Closes the rules menu and the skill picker on a click outside them, or on
 *  Escape. */
function onWindowClick(e: MouseEvent): void {
	const target = e.target instanceof Node ? e.target : null;
	if (showRulesMenu && !(target && rulesWrap?.contains(target))) showRulesMenu = false;
	if (skillPopupOpen && !(target && pickerWrap?.contains(target))) skillPopupOpen = false;
}

function onWindowKeydown(e: KeyboardEvent): void {
	if (e.key === 'Escape') showRulesMenu = false;
}

/** Typed scope list for the menu's checkbox rows (template arrays widen to
 *  string[], which would break the RulesEnabled index). */
const RULE_SCOPES: (keyof RulesEnabled)[] = ['global', 'project', 'provider'];

onMount(() => {
	chat.init();
	// Preload the picker's slug set so hand-typed /name tokens resolve from
	// the first turn; the open-transition refresh stays throttled.
	refreshSkillOptions(true);
	// Rules-menu dismissal: a click outside the chip/menu or
	// Escape closes it. Window listeners rather than <svelte:window> — the
	// menu lives inside the status strip, where svelte:window is not allowed.
	window.addEventListener('click', onWindowClick);
	window.addEventListener('keydown', onWindowKeydown);
	// Drag-and-drop file attachments (Phase 1g).
	void setupDragDrop();
	return () => {
		window.removeEventListener('click', onWindowClick);
		window.removeEventListener('keydown', onWindowKeydown);
		// Flag FIRST: a drag-drop `listen()` still in flight sees it and
		// unregisters itself rather than leaking after teardown.
		dragDropTornDown = true;
		unlistenDrop?.();
		unlistenDragEnter?.();
		unlistenDragLeave?.();
	};
});

// A conversation opens at its END; while its stream runs — or while the
// reader already sits at the bottom — the view stays pinned there. Scrolling
// up to read older messages releases the pin (scrolling up during someone
// else's stream never moves another conversation's list).
let pinnedConvId: string | null = null;
/** A conversation switch waits for the first real scroll: the list may not
 *  be rendered or laid out yet in the run that notices the switch. */
let pendingScroll = false;
/** Ticks once a second while an approval card is pending: the card's
 *  countdown derives from this, not from a per-card timer. */
let nowMs = $state(Date.now());
$effect(() => {
	const approval = chat.activeStream?.approval;
	if (approval === undefined) return;
	const id = setInterval(() => (nowMs = Date.now()), 1000);
	return () => clearInterval(id);
});
/** Per settled-message expansion of the compact tool line (keyed by message
 *  index): finished turns keep the live-line look, the full log stays one
 *  click away (user report 2026-12-10: the log re-appeared expanded inside
 *  the answer bubble after the turn ended). */
let logExpanded = $state<Record<number, boolean>>({});
/** Per-running-turn state of the collapsible tool log (the hide feature):
 *  keyed by the stream channel so sibling tabs never share an open log. */
let liveToolOpen = $state<Record<string, boolean>>({});
/** "Other…" line of the decision question card; a NEW question starts with
 *  the line closed and empty. */
let questionOther = $state(false);
let questionText = $state('');
let seenQuestionId: string | null = null;
$effect(() => {
	const id = chat.activeStream?.question?.id ?? null;
	if (id !== seenQuestionId) {
		seenQuestionId = id;
		questionOther = false;
		questionText = '';
	}
});
function submitQuestionOther(): void {
	const text = questionText.trim();
	if (!text) return;
	questionText = '';
	questionOther = false;
	chat.answerQuestion(text);
}
/** True while the reader sits at the bottom of the message list: the pin
 *  only follows new content while this holds. Scrolling up to read older
 *  messages releases it and NO amount of streaming yanks the view back
 *  (user ask 2026-12-10: reading former topics during a running task). */
let atBottom = $state(true);
function onMessagesScroll(): void {
	const el = messagesEl;
	if (!el) return;
	atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
}
/** Back to the bottom after reading history; re-arms the pin. */
function jumpToLatest(): void {
	const el = messagesEl;
	if (!el) return;
	el.scrollTop = el.scrollHeight;
	atBottom = true;
}
$effect(() => {
	const conv = chat.active;
	const id = conv?.id ?? null;
	const messageCount = conv?.messages.length ?? 0;
	const streamLen = chat.activeStream?.text.length ?? 0;
	// The approval card grows the bubble WITHOUT touching text length or the
	// message count: without this dependency the pin effect never re-runs when
	// the card appears, and the parked turn's Run/Deny buttons stay below the
	// fold (user report 2026-12-08).
	const approvalId = chat.activeStream?.approval?.id ?? null;
	// Tool activity grows the column WITHOUT touching text length or the
	// message count: without these dependencies the pin never re-runs during
	// a pure tool phase, and the live line stays below the fold (user report
	// 2026-12-10). The last call's status flips (… → ✓/✕) track too.
	const tools = chat.activeStream?.tools ?? [];
	const toolCount = tools.length;
	const lastTool = tools[toolCount - 1];
	const lastStatus = lastTool === undefined ? null : `${lastTool.ok}|${lastTool.unrun === true}`;
	if (id !== pinnedConvId) {
		pinnedConvId = id;
		pendingScroll = id !== null;
	}
	if (!id || !messagesEl) return;
	// The pin follows ONLY while the reader is at the bottom (or a
	// conversation switch owes the first scroll): a running stream must not
	// drag a reader who scrolled up back down.
	if ((pendingScroll && messageCount > 0) || atBottom) {
		pendingScroll = false;
		const el = messagesEl;
		el.scrollTop = el.scrollHeight;
		// Second pass once layout settles: async thumbnails and fonts can
		// grow the list right after the first scroll.
		requestAnimationFrame(() => {
			if (messagesEl === el) el.scrollTop = el.scrollHeight;
		});
	}
	void messageCount;
	void streamLen;
	void approvalId;
	void toolCount;
	void lastStatus;
});

/** Inputs of the last refresh. The refresh effect below transitively tracks
 *  the whole `chat.activeProvider` getter chain, so unrelated churn (a
 *  conversation switch) re-runs it even when the rules inputs did not
 *  change; the key guard skips the redundant IPC + disk re-read in that
 *  case. A genuine input change always produces a new key. */
let lastRefreshKey: string | null = null;

/** Refreshes the rules report for the strip chips. Instructions are only
 *  forwarded while the provider scope is on: Rust discards them otherwise,
 *  and an uncapped instructions field must not ride across the IPC bridge on
 *  every refresh. */
function refreshRules(): void {
	const instructions = rules.enabled.provider
		? (chat.activeProvider?.instructions ?? null)
		: null;
	const key = JSON.stringify([ui.workspacePath, instructions, rules.enabled]);
	if (key === lastRefreshKey) return;
	lastRefreshKey = key;
	void rules.refresh(ui.workspacePath, instructions);
}

$effect(() => {
	// Dependencies: workspace root, active provider, its instructions, toggles.
	ui.workspacePath;
	chat.activeProvider?.instructions;
	rules.enabled;
	refreshRules();
});

/** Opens the global rules file in the built-in editor; creates it empty on
 *  first use. The path comes from Rust directly (not the report), so a
 *  corrupt/oversized file or a failed report never dead-ends the action
 * ; failures surface in the status message — including the
 *  file path — instead of silently doing nothing.
 *
 *  Known boundary: a *binary*-corrupt rules file cannot be opened in a text
 *  editor at all; the status message names the path so the user can remove
 *  or fix it (e.g. by opening the config folder in the Explorer). */
async function openGlobalRules(): Promise<void> {
	showRulesMenu = false;
	try {
		// Rust creates the file empty on first use and returns the path —
		// no get-then-create dance that could not tell "absent" from "exists
		// and empty", and no redundant write that could block the open.
		const path = await rulesGlobalEnsure();
		await ui.openFile(path);
	} catch (err) {
		ui.setStatus(String(err));
	}
}

// Queued messages typed in the conversation just switched to go out once
// nothing is in flight (flushQueue matches by conversation and idle state).
$effect(() => {
	const id = chat.active?.id;
	if (id) chat.flushQueue();
});

function send(): void {
	const text = input;
	const atts = pending;
	// A send while a turn runs is NOT dropped: the store queues it (badge +
	// provisional bubble) and flushes it when the turn ends. The old UI guard
	// blocked those sends and the composer hid the send button behind Stop,
	// so the queue could never fill (user report 2026-12-10). An
	// attachment-only turn (no text) is valid (Phase 1g).
	if (!text.trim() && atts.length === 0) return;
	input = '';
	pending = [];
	// Own send always lands at the bottom, even if history was being read.
	pendingScroll = true;
	void chat.send(text, atts);
}

// -- Phase 1g attachments: clipboard screenshots & file upload --------------

/** Pending attachments in the composer (images / PDFs / text files), cleared
 *  on send. Images arrive already downscaled to a quota-safe JPEG. */
let pending = $state<Attachment[]>([]);

/** Whether the active provider + model accepts images (Phase 1g gating): the
 *  record's vision_override, else the mirrored vision table. */
const imagesAllowed = $derived(
	chat.activeProvider !== undefined &&
		visionSupported(
			chat.activeProvider.kind,
			chat.activeModel ?? chat.activeProvider.model,
			chat.activeProvider.vision_override
		)
);

/** Human size for a chip label. */
function attachmentLabel(a: Attachment): string {
	return a.size >= 1024 * 1024
		? `${(a.size / (1024 * 1024)).toFixed(1)} MiB`
		: `${Math.max(1, Math.round(a.size / 1024))} KiB`;
}

/** Single entry point for accepted attachments: an image on a model without
 *  vision is skipped WITH a reason (never silent), files ride regardless. */
function addAttachments(atts: Attachment[]): void {
	let accepted = atts;
	if (!imagesAllowed) {
		const images = atts.filter((a) => a.kind === 'image');
		if (images.length) ui.setStatus(t('chat.visionUnsupported'));
		accepted = atts.filter((a) => a.kind !== 'image');
	}
	if (!accepted.length) return;
	pending = [...pending, ...accepted];
}

/** Reads each path and builds an attachment; collects refusals so the user
 *  hears WHY a file was not added (Phase 1g). */
async function loadAttachmentPaths(paths: string[]): Promise<void> {
	const ok: Attachment[] = [];
	const failed: string[] = [];
	for (const path of paths) {
		try {
			const name = path.split('/').pop() || path;
			const mime = mimeFromName(name);
			if (!mime) {
				failed.push(`${name}: unsupported type`);
				continue;
			}
			const buf = await readImageFile(path);
			ok.push(await attachmentFromBytes(new Uint8Array(buf), name, mime));
		} catch (err) {
			failed.push(String(err));
		}
	}
	if (ok.length) addAttachments(ok);
	if (failed.length) ui.setStatus(failed.join('; '));
}

/** Attach button: native multi-select file dialog. */
async function pickFiles(): Promise<void> {
	const picked = await open({
		directory: false,
		multiple: true,
		title: t('chat.attachFiles')
	});
	if (!picked) return;
	await loadAttachmentPaths(Array.isArray(picked) ? picked : [picked]);
}

/** Screenshot button: the system clipboard's image (the webview cannot read
 *  the clipboard image selection on its own — Rust grabs it). */
async function pickClipboardImage(): Promise<void> {
	try {
		const buf = await clipboardReadImage();
		// Rust already downscaled the capture to <=1024 px and JPEG-encoded it
		// (off the main thread); attachmentFromBytes enforces the cap and
		// normalises the payload from here.
		addAttachments([await attachmentFromBytes(new Uint8Array(buf), 'screenshot.jpg', 'image/jpeg')]);
	} catch (err) {
		ui.setStatus(String(err));
	}
}

function removePending(index: number): void {
	pending = pending.filter((_, i) => i !== index);
}

/** Paste: an image in the clipboard rides as an attachment. WebKitGTK exposes
 *  pasted images as files; when it does not, a text-free clipboard is probed
 *  natively. A text paste is left untouched (Phase 1g). */
async function onPaste(e: ClipboardEvent): Promise<void> {
	const dt = e.clipboardData;
	if (!dt) return;
	const files = Array.from(dt.files).filter((f) => f.type.startsWith('image/'));
	if (files.length) {
		e.preventDefault();
		const atts: Attachment[] = [];
		for (const f of files) {
			try {
				const bytes = new Uint8Array(await f.arrayBuffer());
				atts.push(await attachmentFromBytes(bytes, f.name || 'pasted.png', f.type));
			} catch (err) {
				ui.setStatus(String(err));
			}
		}
		if (atts.length) addAttachments(atts);
		return;
	}
	// The webview surfaced SOMETHING other than image files (text, HTML, …):
	// this is a real paste — let it proceed untouched. Probing the native
	// clipboard here would mis-attach a stale screenshot still sitting on it
	// from an earlier capture (e.g. copying a table as text/html right after a
	// capture). Only a clipboard the webview surfaced NOTHING for gets probed.
	if (dt.types.length > 0) return;
	try {
		const buf = await clipboardReadImage();
		addAttachments([await attachmentFromBytes(new Uint8Array(buf), 'screenshot.jpg', 'image/jpeg')]);
	} catch {
		// No image on the clipboard: an empty paste — nothing to attach.
	}
}

// Drag & drop: Tauri emits the dropped file paths at the window level. The
// listener is registered with the view and torn down on unmount (Phase 1g).
let unlistenDrop: UnlistenFn | null = null;
let unlistenDragEnter: UnlistenFn | null = null;
let unlistenDragLeave: UnlistenFn | null = null;
let dragOver = $state(false);
/** Set by the unmount cleanup: a `listen()` still in flight when the view goes
 *  away unregisters itself instead of leaking a listener whose closures touch
 *  a dead component (fast view switch near startup). */
let dragDropTornDown = false;

async function setupDragDrop(): Promise<void> {
	const reg = async (p: Promise<UnlistenFn>): Promise<UnlistenFn> => {
		const u = await p;
		if (dragDropTornDown) u();
		return u;
	};
	unlistenDrop = await reg(
		listen<{ paths: string[] }>('tauri://drag-drop', (e) => {
			dragOver = false;
			if (e.payload.paths?.length) void loadAttachmentPaths(e.payload.paths);
		})
	);
	if (dragDropTornDown) return;
	unlistenDragEnter = await reg(
		listen('tauri://drag-enter', () => {
			dragOver = true;
		})
	);
	if (dragDropTornDown) return;
	unlistenDragLeave = await reg(
		listen('tauri://drag-leave', () => {
			dragOver = false;
		})
	);
}

function onKeydown(e: KeyboardEvent): void {
	// The picker owns the navigation keys while it is open; Enter/Tab insert
	// the highlighted skill instead of sending the turn.
	if (skillPopupOpen) {
		if (e.key === 'Escape') {
			skillPopupOpen = false;
			return;
		}
		if (skillMatches.length > 0) {
			if (e.key === 'ArrowDown') {
				e.preventDefault();
				skillPopupIndex = (skillPopupIndex + 1) % skillMatches.length;
				return;
			}
			if (e.key === 'ArrowUp') {
				e.preventDefault();
				skillPopupIndex = (skillPopupIndex - 1 + skillMatches.length) % skillMatches.length;
				return;
			}
			if ((e.key === 'Enter' || e.key === 'Tab') && !e.shiftKey && !e.isComposing) {
				e.preventDefault();
				applySkill(skillMatches[Math.min(skillPopupIndex, skillMatches.length - 1)].name);
				return;
			}
		}
	}
	if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
		e.preventDefault();
		send();
	}
}

function newChat(): void {
	const provider = chat.activeProvider ?? chat.providers[0];
	if (!provider) {
		showProviders = true;
		return;
	}
	chat.newConversation(provider);
}
</script>

<div class="chat">
	<header class="bar">
		<!-- History switcher: only once there is something to switch between
		     (a lone/absent conversation made this look like a broken, empty
		     provider dropdown — user screenshot 2026-12-06). The provider
		     picker lives in the status strip below. -->
		{#if chat.chatTabs.length > 0}
			<!-- Chat tabs (4b/4c): one tab per open conversation; clicking switches
			     the conversation. The dot marks the tab that streams, the amber dot
			     one holding a parked approval; tabs drag-reorder, middle-click closes. -->
			<div class="chat-tabs" role="tablist" aria-label={t('chat.conversations')}>
				{#each chat.chatTabs as id (id)}
					{@const conv = chat.conversations.find((c) => c.id === id)}
					{#if conv}
						{@const streamingHere = chat.streams[id] !== undefined}
						{@const approval = chat.streams[id]?.approval}
						<div
							class="chat-tab"
							class:active={chat.activeId === id}
							role="tab"
							tabindex="-1"
							aria-selected={chat.activeId === id}
							draggable="true"
							ondragstart={() => (dragTabId = id)}
							ondragover={(e) => e.preventDefault()}
							ondrop={(e) => {
								e.preventDefault();
								if (dragTabId !== null) chat.reorderChatTabs(dragTabId, id);
								dragTabId = null;
							}}
							ondragend={() => (dragTabId = null)}
							onauxclick={(e) => {
								// Middle-click closes, like the editor tabs.
								if (e.button === 1) chat.closeChatTab(id);
							}}
						>
							{#if approval !== undefined}
								<!-- A parked approval in a background tab: the card only
								     renders on the active one, so the amber dot says look
								     here. Checked BEFORE the streaming dot: a parked turn
								     keeps its stream alive, so the blue dot would win. -->
								<span class="tab-approval" aria-hidden="true"></span>
							{:else if streamingHere}
								<span class="tab-stream" aria-hidden="true"></span>
							{/if}
							<div
								role="button"
								tabindex="0"
								class="tab-label"
								title={
									(conv.title || t('chat.newChat')) +
									(!streamingHere && chat.runningCount > 0
										? ` — ${t('chat.tabStreamingElsewhere')}`
										: '')
								}
								onclick={() => chat.selectConversation(id)}
								onkeydown={(e) => {
									if (e.key === 'Enter' || e.key === ' ') chat.selectConversation(id);
								}}
							>
								{conv.title || t('chat.newChat')}
							</div>
							<button
								type="button"
								class="tab-close"
								title={t('chat.tabClose')}
								onclick={() => chat.closeChatTab(id)}
							>
								×
							</button>
						</div>
					{/if}
				{/each}
			</div>
		{/if}
		<span class="spacer"></span>
		<button onclick={newChat}>{t('chat.newChat')}</button>
		{#if chat.active}
			<button onclick={openMemory}>{t('chat.memory')}</button>
			<button class={showCheckpoints ? 'on' : ''} onclick={toggleCheckpoints}>
				{t('chat.checkpoints')}
			</button>
		{/if}
		<button onclick={() => (showProviders = true)}>{t('chat.manage')}</button>
	</header>

	{#if showCheckpoints && chat.active}
		<div class="cp-pop">
			<div class="cp-head">
				<span class="cp-title">{t('chat.checkpoints')}</span>
				<button onclick={snapshotNow}>{t('chat.snapshotNow')}</button>
			</div>
			{#if checkpoints.length === 0}
				<p class="cp-empty">{t('chat.noCheckpoints')}</p>
			{/if}
			{#each checkpoints as cp (cp.id)}
				<div class="cp-row">
					<span class="cp-when">
						{new Date(cp.at_ms).toLocaleString()}
					</span>
					<span class="cp-chip" data-auto={cp.auto}>
						{cp.auto ? t('chat.autoCp') : t('chat.manualCp')}
					</span>
					<span class="cp-count">{cp.message_count} {t('chat.cpMsgs')}</span>
					<span class="cp-actions">
						<button
							class={confirmRestoreId === cp.id ? 'danger' : ''}
							disabled={chat.activeStream !== null}
							onclick={() => restoreCheckpointRow(cp.id)}
						>
							{confirmRestoreId === cp.id ? t('chat.restoreConfirm') : t('chat.restore')}
						</button>
						<button onclick={() => deleteCheckpointRow(cp.id)}>{t('chat.deleteCp')}</button>
					</span>
				</div>
			{/each}
		</div>
	{/if}

	{#if chat.providers.length === 0}
		<div class="empty">
			<p>{t('chat.empty')}</p>
			<button class="primary" onclick={() => (showProviders = true)}>{t('chat.addProvider')}</button>
		</div>
	{:else}
		<div class="messages-wrap">
			<div class="messages" bind:this={messagesEl} onscroll={onMessagesScroll}>
				{#each chat.active?.messages ?? [] as msg, i (i)}
					{@const stream = chat.activeStream}
					{@const streamingSlot = stream !== null && i === stream.assistantIndex && !msg.content && !msg.failed}
					<!-- Local image references become thumbnail chips on EVERY
					     message, not just model replies: pasting a path into your
					     own message is how images enter a conversation. User text
					     still renders plain. -->
					{@const images = extractLocalImages(msg.content)}
					<!-- Citation chips (Phase 1d): http(s) URLs an answer names,
					     rendered under it. Only settled messages cite — a streaming
					     slot has no final text yet. -->
					{@const citations = msg.role === 'assistant' ? extractCitations(msg.content) : []}
					{@const segsView = msg.role === 'assistant' ? splitMsgSegs(msg.segs) : null}
					{#if !streamingSlot && !msg.midTurn}
					<div
						class="msg"
						class:user={msg.role === 'user'}
						class:assistant={msg.role === 'assistant'}
						class:compacted={msg.compacted}
						class:superseded={msg.superseded}
					>
						<div class="role">
					<Icon name={msg.compacted ? 'model' : avatarName(msg)} size={18} />
					<!-- Auto-compaction artifact: a model-written summary that
					     replaced older messages. -->
					{#if msg.compacted}
						<span class="who" title={t('chat.compactedHint')}>{t('chat.compactedLabel')}</span>
					<!-- Which model produced this answer; older messages without a
					     stamp show none. -->
					{:else if msg.role === 'assistant' && msg.model}
						<span class="who" title={msg.model}>{msg.model}</span>
					{/if}
					<!-- Superseded messages keep their bubble with a small marker:
					     readable, but out of the model context. -->
					{#if msg.superseded}
						<span class="who" title={t('chat.supersededHint')}>{t('chat.supersededLabel')}</span>
					{/if}
				</div>
						<!-- Transcript turns (user ask 2026-12-10): the flat process
						     lines (narration with a right-aligned time, tool rows,
						     mid-turn user lines) sit OUTSIDE the bubble; the
						     trailing prose block is the bubble's final report. -->
					{#if segsView}
						<div class="stream-col">
							{#if msg.tools?.some((tool) => tool.unrun)}
								<p class="stopped-note">
									{t('chat.stoppedNote')}
									<span class="stopped-reason">{msg.tools.find((tool) => tool.unrun)?.detail}</span>
									{t('chat.stoppedHint')}
								</p>
							{/if}
							{#each segsView.flat as seg, si}
								{@const firstToolPos = segsView.flat.findIndex((s) => s.kind === 't')}
								{#if seg.kind === 'p'}
									<p class="seg-prose">
										<span class="seg-at">{timeLabel(seg.at)}</span>
										{@html renderMarkdown(seg.text)}
									</p>
								{:else if seg.kind === 'u'}
									<div class="seg-user">
										<span class="plain">{seg.text}</span>
									</div>
								{:else if si === firstToolPos}
									<!-- The hide feature (user ask 2026-12-10): the running commands
									     collapse to one human-readable line; the full log opens on
									     click — outside the bubble, monospace like the command log. -->
									<div
										class="tool-live"
										role="button"
										tabindex="0"
										title={logExpanded[i] ? t('chat.toolLogHide') : t('chat.toolLogShow')}
										onclick={() => (logExpanded[i] = !logExpanded[i])}
										onkeydown={(e) => {
											if (e.key === 'Enter' || e.key === ' ') {
												e.preventDefault();
												logExpanded[i] = !logExpanded[i];
											}
										}}
									>
									{#if msg.tools?.length}
										{@const lastTool = msg.tools[(msg.tools).length - 1]}
										<span class="tool-name">{lastTool.name}</span>
										<span class="tool-arg">{toolTarget(lastTool.arguments)}</span>
										{#if lastTool.unrun}
											<span class="tool-unrun" title={lastTool.detail}>{t('chat.toolUnrun')}</span>
										{:else if lastTool.ok === true}
											<span class="tool-ok">✓</span>
										{:else if lastTool.ok === false}
											<span class="tool-fail" title={lastTool.detail}>✕</span>
										{:else}
											<span class="tool-run">…</span>
										{/if}
										<span class="tool-count">{msg.tools.length}</span>
									{/if}
									</div>
									{#if logExpanded[i]}
										<div class="tool-log">
											{#each msg.tools as tool (tool)}
												<div class="tool-line">
													<span class="tool-name">{tool.name}</span>
													<span class="tool-arg">{toolTarget(tool.arguments)}</span>
													{#if tool.unrun}
														<span class="tool-unrun" title={tool.detail}>{t('chat.toolUnrun')}</span>
													{:else if tool.ok === true}
														<span class="tool-ok">✓</span>
													{:else if tool.ok === false}
														<span class="tool-fail" title={tool.detail}>✕</span>
													{:else}
														<span class="tool-run">…</span>
													{/if}
												</div>
											{/each}
										</div>
									{/if}
								{/if}
							{/each}
							{#if segsView.tail !== null || msg.failed || images.length || citations.length}
								<div class="body">
									{#if segsView.tail !== null}
										{@html renderMarkdown(segsView.tail)}
									{/if}
									{#if images.length}
										<div class="thumbs">
											{#each images as img}
												<ImageThumb path={img.path} label={img.label} />
											{/each}
										</div>
									{/if}
									{#if citations.length}
										<div class="sources">
											<span class="sources-label">{t('chat.sources')}</span>
											{#each citations as url (url)}
												<button
													class="source-chip"
													title={url}
													onclick={() => openCitation(url)}
												>
													{citationHost(url)}
												</button>
											{/each}
										</div>
									{/if}
									{#if msg.failed}
										<p class="failed">
											{msg.failed === 'cancelled' ? t('chat.cancelled') : `${t('chat.failed')}: ${msg.failed}`}
										</p>
									{/if}
								</div>
							{/if}
						</div>
					{:else}
					<div class="body">
							<!-- Sent attachments (Phase 1g): image thumbnails and
							     file chips. Payload-less placeholders (reloaded from
							     disk, data stripped) still name themselves. -->
							{#if msg.attachments?.length}
								<div class="attach-row sent">
									<!-- Keyed by name+index: two same-named attachments
									     (two screenshots are both `screenshot.jpg`) would
									     collide on the name alone and throw each_key_duplicate. -->
									{#each msg.attachments as a, i (a.name + '-' + i)}
										<span class="attach-chip" title={a.name}>
											{#if a.kind === 'image' && (a.thumb || a.data)}
												<img class="attach-thumb" src="data:{a.mime};base64,{a.thumb ?? a.data}" alt={a.name} />
											{/if}
											<span class="attach-name">{a.name}</span>
											<span class="attach-size">{attachmentLabel(a)}</span>
										</span>
									{/each}
								</div>
							{/if}
							{#if msg.tools?.some((tool) => tool.unrun)}
								<p class="stopped-note">
									{t('chat.stoppedNote')}
									<span class="stopped-reason">{msg.tools.find((tool) => tool.unrun)?.detail}</span>
									{t('chat.stoppedHint')}
								</p>
							{/if}
							{#if msg.tools?.length}
								{@const settled = msg.tools[msg.tools.length - 1]}
								<!-- Settled turns keep the live-line look: one row with
								     the last call and a count, full log on click. -->
								<div
									class="tool-live"
									role="button"
									tabindex="0"
									title={logExpanded[i] ? t('chat.toolLogHide') : t('chat.toolLogShow')}
									onclick={() => (logExpanded[i] = !logExpanded[i])}
									onkeydown={(e) => {
										if (e.key === 'Enter' || e.key === ' ') {
											e.preventDefault();
											logExpanded[i] = !logExpanded[i];
										}
									}}
								>
									<span class="tool-name">{settled.name}</span>
									<span class="tool-arg">{toolTarget(settled.arguments)}</span>
									{#if settled.unrun}
										<span class="tool-unrun" title={settled.detail}>{t('chat.toolUnrun')}</span>
									{:else if settled.ok === true}
										<span class="tool-ok">✓</span>
									{:else if settled.ok === false}
										<span class="tool-fail" title={settled.detail}>✕</span>
									{:else}
										<span class="tool-run">…</span>
									{/if}
									<span class="tool-count">{msg.tools.length}</span>
								</div>
								{#if logExpanded[i]}
									<div class="tool-log">
										{#each msg.tools as tool (tool)}
											<div class="tool-line">
												<span class="tool-name">{tool.name}</span>
												<span class="tool-arg">{toolTarget(tool.arguments)}</span>
												{#if tool.unrun}
													<span class="tool-unrun" title={tool.detail}>{t('chat.toolUnrun')}</span>
												{:else if tool.ok === true}
													<span class="tool-ok">✓</span>
												{:else if tool.ok === false}
													<span class="tool-fail" title={tool.detail}>✕</span>
												{:else}
													<span class="tool-run">…</span>
												{/if}
											</div>
										{/each}
									</div>
								{/if}
							{/if}
							{#if msg.role === 'assistant' || msg.compacted}
								{@const html = renderMarkdown(msg.content)}
								{@html html}
							{:else}
								<span class="plain">{msg.content}</span>
							{/if}
							{#if images.length}
								<div class="thumbs">
									{#each images as img}
										<ImageThumb path={img.path} label={img.label} />
									{/each}
								</div>
							{/if}
							{#if citations.length}
								<div class="sources">
									<span class="sources-label">{t('chat.sources')}</span>
									{#each citations as url (url)}
										<button
											class="source-chip"
											title={url}
											onclick={() => openCitation(url)}
										>
											{citationHost(url)}
										</button>
									{/each}
								</div>
							{/if}
							{#if msg.failed}
								<p class="failed">
									{msg.failed === 'cancelled' ? t('chat.cancelled') : `${t('chat.failed')}: ${msg.failed}`}
								</p>
							{/if}
						</div>
						{/if}
					</div>
					{/if}
				{:else}
					<div class="empty">
						<p>{t('chat.empty')}</p>
					</div>
				{/each}

				<!-- The streaming bubble belongs to ITS conversation only: while a
				     (compaction) turn runs in the background, another chat's view
				     must not show its text. 4c: several conversations stream at
				     once, so the bubble renders the active one's stream. -->
				{#if chat.activeStream !== null}
					{@const stream = chat.activeStream}
					{@const live = splitStreamSegs(stream.segments)}
					<div class="msg assistant">
						<div class="role"><Icon name={avatarName({ role: 'assistant', provider: stream.providerId })} size={18} /></div>
						<div class="stream-col">
							<!-- Auto-compaction runs as a real model turn; it must be
							     visible while it streams. -->
								{#if stream.mode === 'compact'}
									<p class="compacting">{t('chat.status.compacting')}</p>
								{/if}
								{#if stream.tools.some((tool) => tool.unrun)}
									<p class="stopped-note">
										{t('chat.stoppedNote')}
										<span class="stopped-reason">{stream.tools.find((tool) => tool.unrun)?.detail}</span>
										{t('chat.stoppedHint')}
									</p>
								{/if}
								{#if stream.autoContinueSecs}
									<p class="stopped-note">{t('chat.autoContinueNote')}</p>
								{/if}
								{#if stream.approval}
									{@const approval = stream.approval}
									{@const remaining = Math.max(
										0,
										approval.timeoutSecs - Math.floor((nowMs - approval.requestedAt) / 1000)
									)}
									<!-- Approval (Phase 1f / 3a): the turn is parked in
									     Rust until one of these buttons answers. The command
									     card shows the EXACT argv + cwd — what is approved is
									     literally what runs; the write card (Phase 3a) shows
									     the target path inside the workspace. -->
									<div class="approval-card">
										<p class="approval-title">
											{t(
												stream.approval.class === 'write'
													? 'chat.approvalTitleWrite'
													: 'chat.approvalTitle'
											)}
										</p>
										{#if stream.approval.class === 'write'}
											<div class="approval-argv">
												<span class="approval-arg">{stream.approval.target}</span>
											</div>
										{:else}
											<!-- One quoted line per argument: boundaries stay
										     visible even when an argument contains spaces,
										     so the card cannot read as a different command. -->
											<div class="approval-argv">
												{#each stream.approval.argv as arg}
													<span class="approval-arg">"{arg}"</span>
												{/each}
											</div>
										{/if}
										<p class="approval-cwd">{stream.approval.cwd}</p>
										<p class="approval-countdown">
											{#if remaining > 0}
												{t('chat.approvalCountdown').replace('{n}', String(remaining))}
											{:else}
												{t('chat.approvalTimedOut')}
											{/if}
										</p>
										<div class="approval-actions">
											<button
												class="approval-run"
												onclick={() => chat.resolveApproval('allow')}
												>{t(
													stream.approval.class === 'write'
														? 'chat.approvalWrite'
														: 'chat.approvalRun'
												)}</button
											>
											<button onclick={() => chat.resolveApproval('always')}>
												{t('chat.approvalAlways')}
											</button>
											<button
												class="approval-deny"
												onclick={() => chat.resolveApproval('deny')}>{t('chat.approvalDeny')}</button
											>
										</div>
									</div>
								{/if}
								{#if stream.question}
									{@const question = stream.question}
									{@const qRemaining = Math.max(
										0,
										question.timeoutSecs - Math.floor((nowMs - question.requestedAt) / 1000)
									)}
									<!-- Decision question (ask_user): the turn is parked in
									     Rust until one of these answers; the options are
									     buttons and "Other…" opens a free-text line. -->
									<div class="question-card">
										<div class="question-head">
											<span class="question-title">{question.title ?? t('chat.questionTitle')}</span>
											<span class="approval-countdown">
												{#if qRemaining > 0}
													{t('chat.approvalCountdown').replace('{n}', String(qRemaining))}
												{:else}
													{t('chat.questionTimedOut')}
												{/if}
											</span>
										</div>
										<p class="question-text">{question.question}</p>
										<div class="question-options">
											{#each question.options as option}
												<!-- role=button div, NOT <button>: a flex
												     <button> mis-measures wrapped flex children
												     in the webview and the rows overlap
												     (user report 2026-12-10) — same trap as
												     the live tool line. -->
												<div
													class="question-option"
													role="button"
													tabindex="0"
													onclick={() => chat.answerQuestion(option.label)}
													onkeydown={(e) => {
														if (e.key === 'Enter' || e.key === ' ') {
															e.preventDefault();
															chat.answerQuestion(option.label);
														}
													}}
												>
													<span class="question-radio" aria-hidden="true"></span>
													<span class="question-option-body">
														<span class="question-option-label">{option.label}</span>
														{#if option.description}
															<span class="question-option-desc">{option.description}</span>
														{/if}
													</span>
												</div>
											{/each}
											{#if questionOther}
												<div class="question-other">
													<span class="question-radio" aria-hidden="true"></span>
													<input
														bind:value={questionText}
														placeholder={t('chat.questionOtherPlaceholder')}
														onkeydown={(e) => {
															if (e.key === 'Enter') submitQuestionOther();
														}}
													/>
													<button
														onclick={submitQuestionOther}
														disabled={questionText.trim() === ''}>{t('chat.questionSend')}</button
													>
												</div>
											{:else}
												<div
													class="question-option question-other-row"
													role="button"
													tabindex="0"
													onclick={() => (questionOther = true)}
													onkeydown={(e) => {
														if (e.key === 'Enter' || e.key === ' ') {
															e.preventDefault();
															questionOther = true;
														}
													}}
												>
													<span class="question-radio" aria-hidden="true"></span>
													<span class="question-option-body">
														<span class="question-option-label">{t('chat.questionOther')}</span>
													</span>
												</div>
											{/if}
										</div>
										<p class="question-hint">{t('chat.questionHint')}</p>
									</div>
								{/if}
								<!-- Transcript layout (user ask 2026-12-10): the flat
								     process lines sit OUTSIDE the bubble; the trailing
								     prose block is the bubble's final report and grows
								     into it while it streams. -->
								{#each live.flat as seg, si}
									{@const firstToolPos = live.flat.findIndex((s) => s.kind === 'tool')}
									{#if seg.kind === 'prose'}
										<p class="seg-prose">
											<span class="seg-at">{timeLabel(seg.at)}</span>
											{@html renderMarkdown(seg.text)}
										</p>
									{:else if seg.kind === 'user'}
										<div class="seg-user">
											<span class="plain">{seg.text}</span>
										</div>
									{:else if si === firstToolPos}
										<!-- The hide feature (user ask 2026-12-10): the running commands
										     collapse to one human-readable line; the full log opens on
										     click — outside the bubble, monospace like the command log. -->
										<div
											class="tool-live"
											role="button"
											tabindex="0"
											title={liveToolOpen[stream.channel] ? t('chat.toolLogHide') : t('chat.toolLogShow')}
											onclick={() => (liveToolOpen[stream.channel] = !liveToolOpen[stream.channel])}
											onkeydown={(e) => {
												if (e.key === 'Enter' || e.key === ' ') {
													e.preventDefault();
													liveToolOpen[stream.channel] = !liveToolOpen[stream.channel];
												}
											}}
										>
										{#if stream.tools?.length}
											{@const lastTool = stream.tools[(stream.tools).length - 1]}
											<span class="tool-name">{lastTool.name}</span>
											<span class="tool-arg">{toolTarget(lastTool.arguments)}</span>
											{#if lastTool.unrun}
												<span class="tool-unrun" title={lastTool.detail}>{t('chat.toolUnrun')}</span>
											{:else if lastTool.ok === true}
												<span class="tool-ok">✓</span>
											{:else if lastTool.ok === false}
												<span class="tool-fail" title={lastTool.detail}>✕</span>
											{:else}
												<span class="tool-run">…</span>
											{/if}
											<span class="tool-count">{stream.tools.length}</span>
										{/if}
										</div>
										{#if liveToolOpen[stream.channel]}
											<div class="tool-log">
												{#each stream.tools as tool (tool)}
													<div class="tool-line">
														<span class="tool-name">{tool.name}</span>
														<span class="tool-arg">{toolTarget(tool.arguments)}</span>
														{#if tool.unrun}
															<span class="tool-unrun" title={tool.detail}>{t('chat.toolUnrun')}</span>
														{:else if tool.ok === true}
															<span class="tool-ok">✓</span>
														{:else if tool.ok === false}
															<span class="tool-fail" title={tool.detail}>✕</span>
														{:else}
															<span class="tool-run">…</span>
														{/if}
													</div>
												{/each}
											</div>
										{/if}
									{/if}
								{/each}
								{#if live.tail !== null}
									<div class="body">
										{@html renderMarkdown(live.tail)}
										<p class="seg-prose"><span class="cursor">▍</span></p>
									</div>
								{:else if stream.segments.length === 0}
									<p class="seg-prose"><span class="cursor">▍</span></p>
								{/if}
						</div>
					</div>
				{/if}

				<!-- Messages typed while a turn runs (user ask 2026-12-10): they
				     queue in the store and show here as flat lines in the
				     transcript; the running turn drains them inline at its next
				     round boundary, and the flush sends whatever is left when
				     the turn ends. -->
				{#each chat.queuedForActive as q, qi (qi)}
					<div class="seg-user queued-line">
						<span class="plain">{q.text}</span>
						<span class="queued-chip">{t('chat.queuedLabel')}</span>
					</div>
				{/each}
			</div>
		{#if chat.activeStream !== null && !atBottom}
			<button class="jump-latest" onclick={jumpToLatest} title={t('chat.jumpLatest')}>
				↓ {t('chat.jumpLatest')}
			</button>
		{/if}
		</div>

		<footer class="composer" class:dragover={dragOver}>
			<!-- Pending attachment chips (Phase 1g): images render their
			     downscaled thumbnail, files a name chip. Cleared on send. -->
			{#if pending.length}
				<div class="attach-row">
					{#each pending as a, i (a.name + '-' + i)}
						<span class="attach-chip" title={a.name}>
							{#if a.kind === 'image' && (a.thumb || a.data)}
								<img class="attach-thumb" src="data:{a.mime};base64,{a.thumb ?? a.data}" alt={a.name} />
							{/if}
							<span class="attach-name">{a.name}</span>
							<span class="attach-size">{attachmentLabel(a)}</span>
							<button
								type="button"
								class="attach-remove"
								onclick={() => removePending(i)}
								title={t('chat.attachRemove')}
								aria-label={t('chat.attachRemove')}
							>
								×
							</button>
						</span>
					{/each}
				</div>
			{/if}
			<div class="composer-input" bind:this={pickerWrap}>
				<textarea
					rows="2"
					placeholder={t('chat.placeholder')}
					bind:value={input}
					onkeydown={onKeydown}
					onpaste={onPaste}
					aria-label={t('chat.placeholder')}
					bind:this={taEl}
				></textarea>
				{#if skillPopupOpen}
					<div class="skill-picker" role="listbox" aria-label={t('chat.skillPicker')}>
						{#if skillMatches.length === 0}
							<div class="skill-picker-none">{t('chat.skillNoMatch')}</div>
						{:else}
							{#each skillMatches as opt, i (opt.name)}
								<button
									type="button"
									role="option"
									aria-selected={i === skillPopupIndex}
									class:active={i === skillPopupIndex}
									onmousedown={(e) => {
										// mousedown, not click: the textarea's blur
										// must not eat the selection.
										e.preventDefault();
										applySkill(opt.name);
									}}
								>
									<span class="skill-picker-name">/{opt.name}</span>
									{#if opt.description}
										<span class="skill-picker-desc">{opt.description}</span>
									{/if}
								</button>
							{/each}
						{/if}
					</div>
				{/if}
			</div>
			<!-- Control row INSIDE the box: rules / provider / model /
			     auto-compact on the left, send or stop round on the right. -->
			<div class="composer-bar">
				<!-- Attachment inputs (Phase 1g): file picker and clipboard
				     screenshot. The screenshot button stays enabled even without
				     vision support — picking is harmless; sending is gated. -->
				<button
					type="button"
					class="icon round bare"
					onclick={() => void pickFiles()}
					title={t('chat.attachFiles')}
					aria-label={t('chat.attachFiles')}
				>
					<Icon name="file-plus" size={15} />
				</button>
				<button
					type="button"
					class="icon round bare"
					onclick={() => void pickClipboardImage()}
					title={t('chat.attachScreenshot')}
					aria-label={t('chat.attachScreenshot')}
				>
					<Icon name="image" size={15} />
				</button>
				<!-- Rules chip: which scopes feed the system section. The menu
				     holds the only per-scope controls — rules are always loaded
				     and stay out of Settings. Toggling a scope flips
				     `rules.enabled`, which re-runs the refresh $effect above,
				     so no manual refresh is needed here. -->
				{#if chat.activeProvider}
					<div class="rules-wrap" bind:this={rulesWrap}>
						<button
							class="rules-chip"
							class:warn={rules.anyTruncated || rules.reportFailed || rules.failedScopes.length > 0}
							onclick={() => (showRulesMenu = !showRulesMenu)}
							title={rules.reportFailed
								? t('chat.rules.stale')
								: rules.failedScopes.length > 0
									? t('chat.rules.scopeError')
									: t('chat.rules.title')}
						>
							{t('chat.rules')}
							{#if rules.activeScopes.length}
								: {rules.activeScopes.map((s) => t(`chat.rules.scope.${s.scope}`)).join(' · ')}
							{/if}
							{#if rules.anyTruncated || rules.failedScopes.length > 0}⚠{/if}
						</button>
						{#if showRulesMenu}
							<div class="rules-menu" role="menu">
								{#each RULE_SCOPES as scope (scope)}
									{@const scopeError = rules.errorFor(scope)}
									<label class="rules-toggle">
										<input
											type="checkbox"
											checked={rules.enabled[scope]}
											onchange={(e) => rules.setScope(scope, e.currentTarget.checked)}
										/>
										<span>{t(`chat.rules.scope.${scope}`)}</span>
									</label>
									{#if scopeError}
										<!-- A failed source must be visible: the scope is
										     enabled but contributes nothing; silently skipping
										     would hide a broken rules file. -->
										<p class="rules-warn">⚠ {t('chat.rules.scopeError')}: {scopeError}</p>
									{/if}
								{/each}
								{#if rules.anyTruncated}
									<p class="rules-warn">⚠ {t('chat.rules.truncated')}</p>
								{/if}
								<div class="rules-actions">
									<button onclick={() => void openGlobalRules()}>{t('chat.rules.openGlobal')}</button>
									{#if rules.enabled.global || rules.enabled.project || rules.enabled.provider}
										<button onclick={() => rules.disableAll()}>{t('chat.rules.disableAll')}</button>
									{:else}
										<button onclick={() => rules.enableAll()}>{t('chat.rules.enableAll')}</button>
									{/if}
								</div>
							</div>
						{/if}
					</div>
				{/if}
				<!-- Provider picker, styled as part of the bar. -->
				{#if chat.providers.length}
					<span class="select-wrap status-select">
						<select
							aria-label={t('chat.provider')}
							value={chat.activeProvider?.id ?? ''}
							onchange={(e) => {
								const v = (e.currentTarget as HTMLSelectElement).value;
								if (v) chat.setActiveProvider(v);
							}}
						>
							{#each chat.providers as p (p.id)}
								<option value={p.id}>{p.name}</option>
							{/each}
						</select>
					</span>
					<!-- Model switch for providers that serve several; hidden while
					     the provider offers only its one model. -->
					{#if chat.activeProvider}
						<span class="select-wrap status-select">
							<select
								aria-label={t('chat.model')}
								value={chat.activeModel ?? ''}
								onchange={(e) => {
									const v = (e.currentTarget as HTMLSelectElement).value;
									if (v) chat.setActiveModel(v);
								}}
							>
								{#each providerModelsList(chat.activeProvider) as m (m)}
									<option value={m}>{m}</option>
								{/each}
							</select>
						</span>
					{/if}
				{/if}
				<!-- Auto-compaction opt-out: chat state, not app settings — same
				     reason rules are not in Settings. The threshold warnings
				     stay in the status strip, next to the numbers they describe.
				     Shown from the first open: with no conversation yet the
				     toggle sets the default new chats seed from (store). -->
				<label class="auto-compact" title={t('chat.status.autoCompactHint')}>
					<input
						type="checkbox"
						checked={chat.autoCompactOn}
						onchange={(e) => chat.setAutoCompact(e.currentTarget.checked)}
					/>
					{t('chat.status.autoCompact')}
				</label>
				<!-- Web tools (Phase 1d): per-conversation toggle, default on.
				     Hidden when the global Settings opt-out is active — the
				     conversation toggle can only narrow, never re-enable. -->
				{#if settings.webTools}
					<label class="auto-compact" title={t('chat.webToolsHint')}>
						<input
							type="checkbox"
							checked={chat.webToolsOn}
							onchange={(e) => chat.setWebTools(e.currentTarget.checked)}
						/>
						{t('chat.webTools')}
					</label>
				{/if}
				<!-- Command tools (Phase 1f): per-conversation toggle, default on.
				     The global Settings opt-out still wins; every command waits
				     for the approval card regardless of this toggle. Shown with
				     OR without a workspace (cwd falls back to the home dir). -->
				{#if settings.commandTools}
					<label class="auto-compact" title={t('chat.commandToolsHint')}>
						<input
							type="checkbox"
							checked={chat.execToolsOn}
							onchange={(e) => chat.setExecTools(e.currentTarget.checked)}
						/>
						{t('chat.commandTools')}
					</label>
					<!-- Approval mode: per-conversation opt-in that skips the
					     command and write approval cards. Only meaningful with
					     command tools on, so it hides with them. -->
					<label class="auto-compact" title={t('chat.autoApproveHint')}>
						<input
							type="checkbox"
							checked={chat.autoApproveOn}
							onchange={(e) => chat.setAutoApprove(e.currentTarget.checked)}
						/>
						{t('chat.autoApprove')}
					</label>
				{/if}
				<span class="spacer"></span>
				{#if chat.queuedCount > 0}
					<!-- Messages sent while a turn runs: they go out in order once
					     it ends (Stop discards them). -->
					<span class="queued-badge" title={t('chat.queuedTitle')}>
						{chat.queuedCount}
					</span>
				{/if}
				<!-- Stop covers BOTH send phases (busy = the pre-stream claim plus
				     the running stream): a hung status IPC would otherwise leave
				     the composer with no cancel affordance. Send stays visible
				     while busy: those sends queue and flush at turn end. -->
				{#if chat.busy}
					<button
						class="danger icon round"
						onclick={() => void chat.stop()}
						title={t('chat.stop')}
						aria-label={t('chat.stop')}
					>
						<Icon name="stop" size={13} />
					</button>
				{/if}
				<!-- Icon-only send (the Strato set has a send glyph); the label
				     stays for screen readers and the tooltip. -->
				<button
					class="icon round bare"
					onclick={send}
					disabled={!input.trim() && pending.length === 0}
					title={chat.busy ? t('chat.queueSend') : t('chat.send')}
					aria-label={t('chat.send')}
				>
					<Icon name="send" size={16} />
				</button>
			</div>
		</footer>

		<!-- Status strip below the chat: model,
		     slots + governor cap, context estimate / compaction hint. -->
		<div class="status">
			<!-- Model identification lives in the provider/model dropdowns
			     below; the model select lists the active provider's models, local
			     ones included. -->
			{#if chat.status}
				<span>
					{t('chat.status.slots')}: {chat.status.inflight}
					{#if chat.status.slots_total !== null}
						/ {chat.status.slots_total}
					{/if}
				</span>
				{#if chat.status.governor_cap !== null}
					<span>{t('chat.status.governor')}: {chat.status.governor_cap}</span>
				{/if}
			{/if}
			<span>
				{t('chat.status.tokens')}: {chat.estimatedTokens.toLocaleString()}
				<!-- Window + percentage next to the estimate: the point of
				     context awareness is seeing the fill level BEFORE the
				     provider starts refusing. Null window = nothing reliable known;
				     no guess is shown. -->
				{#if chat.contextWindow !== null}
					/ {chat.contextWindow.toLocaleString()}
					({Math.round((chat.estimatedTokens / chat.contextWindow) * 100)}%)
				{:else if chat.activeProvider}
					<!-- Unknown window must be visible: without one there is no
					     auto-compaction at all. Set an override on the provider
					     record or probe the server. -->
					<span class="compact" title={t('chat.status.windowUnknownHint')}>
						⚠ {t('chat.status.windowUnknown')}
					</span>
				{/if}
				{#if chat.active?.usage}
					({t('chat.usage')}: {chat.active.usage.input_tokens ?? '?'}↓ / {chat.active.usage.output_tokens ?? '?'}↑)
				{/if}
			</span>
			<!-- Threshold warnings stay in the strip, next to the numbers they
			     describe — the toggle itself sits in the composer bar. -->
			{#if chat.active}
				{#if chat.compactThresholdReached}
					<!-- Auto-compaction off: the threshold warning stands (it
					     explains what the toggle would do). Auto on: only
					     promise the compaction when it will actually run —
					     the re-fire guard can suppress it. -->
					{#if chat.active.autoCompact === false}
						<span class="compact">⚠ {t('chat.status.compact')}</span>
					{:else if chat.compactPending}
						<span class="compact">⚠ {t('chat.status.compactAuto')}</span>
					{/if}
				{/if}
			{/if}
			<!-- Follow-view entry (Phase 3b): live agent tasks; waiting
			     beats running in the label. Click opens the detail tree. -->
			{#if agents.live.length > 0}
				<button
					class="agent-segment"
					class:waiting={agents.waiting.length > 0}
					title={t('agents.openHint')}
					onclick={() => (ui.mainView = 'core.agents')}
				>
					{#if agents.waiting.length > 0}
						{agents.waiting.length} {t('agents.waiting')}
					{:else}
						{agents.live.length} {t('agents.running')} — {agents.live[0].label}
					{/if}
				</button>
			{/if}
			<span class="spacer"></span>
			{#if chat.error}<span class="error">{chat.error}</span>{/if}
		</div>
	{/if}
</div>

{#if showProviders}
	<ProviderManager onclose={() => (showProviders = false)} />
{/if}

<style>
	.chat {
		display: flex;
		flex-direction: column;
		height: 100%;
		min-height: 0;
		/* Anchors the checkpoints popover. */
		position: relative;
	}
	.bar {
		display: flex;
		align-items: center;
		gap: 8px;
		padding: 8px 12px;
		border-bottom: 1px solid var(--border);
		background: var(--bg-panel);
	}
	/* The conversation <select>'s label rule died with the select: the chat
	   tab bar (4b) replaced it and carries its own labels. */
	/* Checkpoints popover (Phase 3e): anchored under the toolbar, over the
	   message list; scrolls once the bounded snapshot list outgrows it. */
	.cp-pop {
		position: absolute;
		top: 44px;
		right: 12px;
		z-index: 30;
		width: 440px;
		max-width: calc(100% - 24px);
		max-height: 340px;
		overflow-y: auto;
		display: flex;
		flex-direction: column;
		gap: 6px;
		padding: 10px;
		border: 1px solid var(--border);
		border-radius: 8px;
		background: var(--bg-panel);
		box-shadow: 0 8px 24px rgb(0 0 0 / 0.35);
	}
	.cp-head {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 8px;
	}
	.cp-title {
		font-size: 12px;
		font-weight: 600;
		color: var(--fg-muted);
	}
	.cp-empty {
		font-size: 12px;
		color: var(--fg-muted);
		margin: 4px 0;
	}
	.cp-row {
		display: flex;
		align-items: center;
		gap: 8px;
		padding: 6px 8px;
		border: 1px solid var(--border);
		border-radius: 6px;
		font-size: 12px;
	}
	.cp-when {
		flex: 1;
		min-width: 0;
		white-space: nowrap;
		overflow: hidden;
		text-overflow: ellipsis;
	}
	.cp-chip {
		font-size: 10px;
		padding: 1px 6px;
		border-radius: 999px;
		border: 1px solid var(--border);
		color: var(--fg-muted);
		white-space: nowrap;
	}
	.cp-chip[data-auto='true'] {
		color: var(--accent);
		border-color: var(--accent);
	}
	.cp-count {
		color: var(--fg-muted);
		white-space: nowrap;
	}
	.cp-actions {
		display: flex;
		gap: 6px;
	}
	.cp-actions button {
		font-size: 11px;
		padding: 2px 8px;
	}
	.cp-actions button.danger {
		color: var(--fg-error);
		border-color: var(--fg-error);
	}
	.bar button.on {
		border-color: var(--accent);
		color: var(--accent);
	}
	button {
		background: var(--bg-hover);
		color: var(--fg);
		border: 1px solid var(--border);
		border-radius: 6px;
		padding: 5px 10px;
		font-size: 12px;
		cursor: pointer;
		white-space: nowrap;
	}
	button.primary {
		background: var(--accent);
		border-color: var(--accent);
		color: #fff;
	}
	button.danger {
		color: var(--fg-error);
	}
	button:disabled {
		opacity: 0.5;
		cursor: default;
	}
	/* Icon-only buttons (send): square touch target around the glyph. */
	button.icon {
		display: inline-flex;
		align-items: center;
		justify-content: center;
		padding: 9px;
	}
	/* Round send/stop at the bar's right end. */
	button.round {
		border-radius: 999px;
		width: 30px;
		height: 30px;
		padding: 0;
		flex-shrink: 0;
	}
	/* Ghost icon button: the glyph alone, no box. Accent tint keeps it reading
	   as the action; a hover tint marks the hit area. */
	button.bare {
		background: transparent;
		border-color: transparent;
		color: var(--accent);
	}
	button.bare:hover:not(:disabled) {
		background: var(--bg-hover);
	}
	.spacer {
		flex: 1;
	}
	/* The conversation reads as a centered column at ~95% of the page width;
	   the horizontal padding IS the centering — bubbles stay left/right
	   aligned inside it. The composer box and status strip sit in a narrower
	   80% column (separate elements, separate insets). */
	/* Positions the jump-to-latest button over the scrolling list without
	   touching the flex chain (.chat → wrap → .messages). */
	.messages-wrap {
		position: relative;
		flex: 1;
		min-height: 0;
		display: flex;
	}
	.messages {
		flex: 1;
		overflow-y: auto;
		padding: 12px max(12px, 2.5%);
		display: flex;
		flex-direction: column;
		gap: 10px;
		min-height: 0;
	}
	.jump-latest {
		position: absolute;
		right: 18px;
		bottom: 12px;
		padding: 5px 12px;
		border: 1px solid var(--border);
		border-radius: 999px;
		background: var(--bg-hover);
		color: var(--fg);
		font-size: 12px;
		cursor: pointer;
		box-shadow: 0 2px 8px rgba(0, 0, 0, 0.35);
	}
	.jump-latest:hover {
		border-color: var(--accent);
	}
	.msg {
		display: flex;
		gap: 8px;
		max-width: 85%;
	}
	.msg.user {
		align-self: flex-end;
		flex-direction: row-reverse;
	}
	.msg .role {
		font-size: 16px;
		line-height: 1.4;
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 2px;
	}
	.msg .role .who {
		font-size: 9px;
		line-height: 1.2;
		color: var(--fg-muted);
		max-width: 72px;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.msg .body {
		background: var(--bg-panel);
		border: 1px solid var(--border);
		border-radius: 10px;
		padding: 8px 12px;
		font-size: 13px;
		line-height: 1.5;
		overflow-wrap: anywhere;
		min-width: 0;
	}
	.msg.user .body {
		background: var(--accent-soft, var(--bg-hover));
	}
	.plain {
		white-space: pre-wrap;
	}
	.body :global(pre),
	.seg-prose :global(pre) {
		background: var(--bg-main);
		border: 1px solid var(--border);
		border-radius: 6px;
		padding: 8px;
		overflow-x: auto;
		font-size: 12px;
	}
	.body :global(code),
	.seg-prose :global(code) {
		font-family: monospace;
		font-size: 12px;
	}
	.thumbs {
		display: flex;
		gap: 8px;
		flex-wrap: wrap;
		margin-top: 8px;
	}
	/* Citation chips (Phase 1d): the URLs an answer names, under the bubble.
	   Buttons, not links — no webview navigation, click copies the URL. */
	.sources {
		display: flex;
		gap: 6px;
		flex-wrap: wrap;
		align-items: center;
		margin-top: 8px;
	}
	.sources-label {
		font-size: 11px;
		color: var(--fg-muted);
	}
	.source-chip {
		font: inherit;
		font-size: 11px;
		padding: 2px 8px;
		border-radius: 10px;
		border: 1px solid var(--border);
		background: var(--bg-elevated, transparent);
		color: var(--fg-muted);
		cursor: pointer;
	}
	.source-chip:hover {
		color: var(--fg);
		border-color: var(--accent);
	}
	.tool-log {
		display: flex;
		flex-direction: column;
		gap: 3px;
		margin: 2px 0 6px;
		font-family: monospace;
		font-size: 11px;
		color: var(--fg-muted);
	}
	/* Live tool column (user ask 2026-12-10): the plain-text live line sits
	   OUTSIDE the bubble; .stream-col keeps line, expanded log and bubble in
	   one narrow column. */
	.stream-col {
		display: flex;
		flex-direction: column;
		gap: 4px;
		min-width: 0;
		flex: 1;
	}
	.tool-live {
		display: flex;
		gap: 6px;
		align-items: baseline;
		font-family: monospace;
		font-size: 11px;
		color: var(--fg-muted);
		cursor: pointer;
	}
	.tool-live:hover {
		color: var(--fg);
	}
	.tool-count {
		opacity: 0.7;
	}
	/* Decision question card (ask_user): options as buttons, "Other…" opens
	   a free-text line; the countdown reuses the approval card's. */
	/* Decision card (ask_user): dialog-style layout — header row with the
	   topic and the countdown, the question, radio option rows with an
	   optional description line, free-text row, hint footer. */
	.question-card {
		display: flex;
		flex-direction: column;
		gap: 10px;
		margin: 6px 0;
		padding: 10px 12px;
		border: 1px solid var(--border);
		border-radius: 10px;
		background: var(--bg-hover);
	}
	.question-head {
		display: flex;
		align-items: baseline;
		justify-content: space-between;
		gap: 8px;
		padding-bottom: 6px;
		border-bottom: 1px solid var(--border);
	}
	.question-title {
		font-size: 13px;
		font-weight: 600;
	}
	.question-text {
		margin: 0;
		font-size: 13px;
	}
	.question-options {
		display: flex;
		flex-direction: column;
		gap: 2px;
	}
	.question-option {
		display: flex;
		gap: 8px;
		align-items: flex-start;
		width: 100%;
		padding: 6px 8px;
		border: none;
		border-radius: 6px;
		background: transparent;
		color: var(--fg);
		text-align: left;
		font: inherit;
		cursor: pointer;
	}
	.question-option:hover {
		background: var(--accent-soft, var(--bg-hover));
	}
	.question-radio {
		flex: 0 0 auto;
		width: 12px;
		height: 12px;
		margin-top: 3px;
		border: 1px solid var(--border);
		border-radius: 50%;
	}
	.question-option:hover .question-radio {
		border-color: var(--accent);
	}
	.question-option-body {
		display: flex;
		flex-direction: column;
		gap: 2px;
		min-width: 0;
	}
	/* Block spans: inline spans inside the flex body could flow onto one
	   line in the webview and overlap the next row. */
	.question-option-label {
		display: block;
		font-size: 13px;
		font-weight: 600;
	}
	.question-option-desc {
		display: block;
		font-size: 12px;
		color: var(--fg-muted);
	}
	.question-other {
		display: flex;
		gap: 6px;
		align-items: center;
		padding: 4px 8px;
	}
	.question-other input {
		flex: 1;
	}
	.question-hint {
		margin: 0;
		font-size: 11px;
		color: var(--fg-muted);
	}
	/* Queued mid-turn messages: provisional bubbles with a chip until the
	   flush sends them. */
	.queued-chip {
		margin-left: 8px;
		padding: 1px 6px;
		border: 1px solid var(--border);
		border-radius: 999px;
		font-size: 10px;
		color: var(--fg-muted);
		white-space: nowrap;
	}
	.tool-line {
		display: flex;
		gap: 6px;
		align-items: baseline;
	}
	/* Live bubble segments: prose blocks get air between them so a running
	   turn reads in order instead of as one paragraph. */
	.seg-prose {
		margin: 0 0 0.7em;
	}
	/* Flat feedback lines carry the bubble's typography (user report
	   2026-12-11): outside the bubble they would fall back to the 16 px
	   default and read as a different, default font. */
	.seg-prose,
	.seg-user {
		font-size: 13px;
		line-height: 1.5;
		overflow-wrap: anywhere;
	}
	.seg-prose:last-of-type {
		margin-bottom: 0;
	}
	/* Right-aligned arrival time of a prose block in the flat transcript —
	   one time per paragraph, not per tool row (the reference look). */
	.seg-at {
		float: right;
		opacity: 0.65;
		font-variant-numeric: tabular-nums;
		font-size: 11px;
		margin-left: 8px;
	}
	/* Mid-turn user lines: flat transcript lines, not bubbles. */
	.seg-user {
		display: flex;
		gap: 6px;
		align-items: baseline;
		font-size: 12px;
		color: var(--fg-muted);
	}
	.seg-user .plain {
		color: var(--fg);
	}
	.queued-line {
		margin: 2px 0;
	}
	.tool-name {
		color: var(--fg);
	}
	.tool-arg {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.tool-ok {
		color: var(--fg-success);
	}
	.tool-fail {
		color: var(--fg-error);
	}
	/* A call the tool loop never ran (round limit): muted, never the red of
	   a real failure — the stopped-note above carries the reason. */
	.tool-unrun {
		color: var(--fg-muted);
		font-size: 11px;
		white-space: nowrap;
	}
	.stopped-note {
		margin: 6px 0;
		font-size: 12px;
		color: #e8b34b;
	}
	.stopped-reason {
		color: var(--fg-muted);
	}
	/* Command approval card (Phase 1f): prominent, monospace argv, the
	   buttons are the only way the parked turn resumes. */
	.approval-card {
		border: 1px solid var(--border);
		border-radius: 8px;
		padding: 10px 12px;
		margin: 6px 0;
		display: flex;
		flex-direction: column;
		gap: 6px;
		background: var(--bg-elevated, var(--bg));
	}
	.approval-title {
		margin: 0;
		font-size: 12px;
		font-weight: 600;
	}
	.approval-argv {
		font-family: monospace;
		font-size: 12px;
		background: var(--bg-code, rgba(0, 0, 0, 0.25));
		border-radius: 4px;
		padding: 6px 8px;
		display: flex;
		flex-direction: column;
		gap: 2px;
	}
	.approval-arg {
		white-space: pre-wrap;
		overflow-wrap: anywhere;
	}
	.approval-cwd {
		margin: 0;
		font-size: 11px;
		color: var(--fg-muted);
		font-family: monospace;
		overflow-wrap: anywhere;
	}
	/* Countdown so a parked card is visibly waiting on the user: the backend
	   denies silently after timeout_secs; the card says so out loud. */
	.approval-countdown {
		margin: 0;
		font-size: 11px;
		color: #e8b34b;
		font-family: monospace;
	}
	.approval-actions {
		display: flex;
		gap: 8px;
	}
	.approval-actions button {
		font-size: 12px;
		padding: 4px 12px;
		border-radius: 6px;
	}
	.approval-run {
		font-weight: 600;
	}
	.approval-deny {
		color: var(--fg-error);
	}
	.failed {
		color: var(--fg-error);
		font-size: 12px;
		margin: 6px 0 0;
	}
	.cursor {
		animation: blink 1s step-start infinite;
	}
	@keyframes blink {
		50% {
			opacity: 0;
		}
	}
	.empty {
		margin: auto;
		text-align: center;
		color: var(--fg-muted);
		font-size: 13px;
		display: flex;
		flex-direction: column;
		gap: 10px;
		align-items: center;
	}
	/* One rounded box around input AND controls: textarea on top, control row
	   beneath it inside the same border; the round send/stop sits at its right
	   end. No divider to the flow above — the border is the only edge. Same
	   centered column inset as messages and status. */
	.composer {
		display: flex;
		flex-direction: column;
		border: 1px solid var(--border);
		border-radius: 12px;
		background: var(--bg-main);
		/* The input box is narrower than the flow (80% vs the conversation's
		   95%) — a centered reading column for typing, wide as the transcript
		   around it. */
		margin-inline: max(12px, 10%);
		margin-bottom: 2px;
	}
	/* Anchors the /name picker above the input box. */
	.composer-input {
		position: relative;
	}
	/* Drag-and-drop highlight while files hover the composer (Phase 1g). */
	.composer.dragover {
		border-color: var(--accent);
		box-shadow: 0 0 0 1px var(--accent);
	}
	/* Attachment chips (Phase 1g): a wrapping row of small chips above the
	   textarea, reused for sent messages. */
	.attach-row {
		display: flex;
		flex-wrap: wrap;
		gap: 6px;
		padding: 8px 10px 0;
	}
	.attach-row.sent {
		padding: 0 0 6px;
	}
	.attach-chip {
		display: inline-flex;
		align-items: center;
		gap: 6px;
		max-width: 220px;
		padding: 3px 6px;
		border: 1px solid var(--border);
		border-radius: 8px;
		background: var(--bg-panel);
		font-size: 11px;
		color: var(--fg);
	}
	.attach-thumb {
		width: 28px;
		height: 28px;
		object-fit: cover;
		border-radius: 4px;
		flex: none;
	}
	.attach-name {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.attach-size {
		color: var(--fg-muted);
		flex: none;
	}
	.attach-remove {
		border: none;
		background: transparent;
		color: var(--fg-muted);
		cursor: pointer;
		font-size: 13px;
		line-height: 1;
		padding: 0 2px;
		flex: none;
	}
	.attach-remove:hover {
		color: var(--fg);
	}
	.skill-picker {
		position: absolute;
		bottom: calc(100% + 6px);
		left: 0;
		right: 0;
		z-index: 30;
		max-height: 260px;
		overflow-y: auto;
		background: var(--bg-panel);
		border: 1px solid var(--border);
		border-radius: 8px;
		padding: 6px;
		display: flex;
		flex-direction: column;
		gap: 2px;
		box-shadow: 0 6px 18px rgba(0, 0, 0, 0.25);
	}
	.skill-picker button {
		display: flex;
		flex-direction: column;
		gap: 2px;
		align-items: flex-start;
		padding: 6px 8px;
		border: none;
		border-radius: 6px;
		background: transparent;
		color: var(--fg);
		cursor: pointer;
		text-align: left;
	}
	.skill-picker button.active {
		background: var(--bg-hover);
	}
	.skill-picker-name {
		font-size: 12px;
		font-weight: 600;
		color: var(--accent);
	}
	.skill-picker-desc {
		font-size: 11px;
		color: var(--fg-muted);
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		max-width: 100%;
	}
	.skill-picker-none {
		font-size: 12px;
		color: var(--fg-muted);
		padding: 6px 8px;
	}
	.composer textarea {
		width: 100%;
		resize: none;
		background: transparent;
		color: var(--fg);
		border: none;
		outline: none;
		padding: 10px 12px 4px;
		font-size: 13px;
		font-family: inherit;
		/* Fixed line box so the auto-grow maths (10-line cap) is exact, and
		   scrolling once the cap is reached. */
		line-height: 1.5;
		overflow-y: auto;
		min-height: 53px;
	}
	.composer-bar {
		display: flex;
		align-items: center;
		gap: 8px;
		flex-wrap: wrap;
		padding: 2px 10px 9px;
	}
	.queued-badge {
		font-size: 11px;
		color: var(--fg-muted);
		border: 1px solid var(--border);
		border-radius: 999px;
		padding: 1px 8px;
	}
	/* Follow-view entry chip (Phase 3b): inline pill inside the strip; the
	   waiting state borrows the approval card's amber. */
	.agent-segment {
		padding: 1px 8px;
		border: 1px solid var(--accent, #6c93ff);
		border-radius: 999px;
		background: transparent;
		color: inherit;
		font: inherit;
		font-size: 11px;
		cursor: pointer;
	}
	.agent-segment.waiting {
		border-color: #e8b34b;
		color: #e8b34b;
	}
	.status {
		display: flex;
		gap: 14px;
		align-items: center;
		/* Telemetry row under the composer box: no panel background anymore
		   (the box is the visual anchor), aligned to the composer's column. */
		padding: 0 0 6px;
		margin-inline: max(12px, 10%);
		font-size: 11px;
		color: var(--fg-muted);
		flex-wrap: wrap;
	}
	/* Provider picker reads as part of the strip, not a form control: strip
	   font size and muted color, border only appears on hover/focus. */
	/* Chat tabs (4b): the bar replaces the conversation <select>. Block-ish
	   flex row of chips; the label ellipsizes inside a role=button div (the
	   webview collapses flex+overflow children inside real buttons). */
	.chat-tabs {
		display: flex;
		align-items: center;
		gap: 4px;
		min-width: 0;
		/* x-scroll instead of hidden: tabs beyond the bar width stay reachable */
		overflow-x: auto;
		overflow-y: hidden;
	}
	.chat-tab {
		display: flex;
		align-items: center;
		min-width: 0;
		max-width: 190px;
		border: 1px solid var(--border);
		border-radius: 8px;
		background: var(--bg-panel);
		flex-shrink: 1;
	}
	.chat-tab.active {
		border-color: var(--accent);
	}
	.tab-label {
		padding: 4px 8px;
		font-size: 12px;
		cursor: pointer;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.chat-tab.active .tab-label {
		color: var(--accent);
	}
	.tab-close {
		border: none;
		background: transparent;
		color: var(--fg-muted);
		cursor: pointer;
		padding: 0 6px 0 2px;
		font-size: 12px;
		line-height: 1;
		flex-shrink: 0;
	}
	.tab-close:hover {
		color: var(--fg);
	}
	.tab-stream {
		width: 6px;
		height: 6px;
		border-radius: 50%;
		background: var(--accent);
		margin-left: 7px;
		flex-shrink: 0;
	}
	/* Amber dot: a background tab holds a parked approval (same hue as the
	   Agents view's waiting_approval chip). */
	.tab-approval {
		width: 6px;
		height: 6px;
		border-radius: 50%;
		background: #e8b34b;
		margin-left: 7px;
		flex-shrink: 0;
	}
	.status-select select {
		height: 18px;
		padding: 0 16px 0 4px;
		font-size: 11px;
		background: transparent;
		border-color: transparent;
		color: var(--fg-muted);
		max-width: 240px;
		text-overflow: ellipsis;
	}
	.status-select::after {
		right: 5px;
	}
	.status-select:hover select,
	.status-select select:focus-visible {
		border-color: var(--border);
		background: var(--bg-main);
	}
	.compact {
		color: var(--fg-warning, #b26a00);
	}
	/* Auto-compaction bubble: a model-written summary standing in for older
	   messages. Centered and muted so it reads as apparatus, not conversation. */
	.msg.compacted {
		align-self: center;
		max-width: 70%;
		/* The summary bubble is stored as role 'user' (it stands in for the
		   conversation), so it would inherit .msg.user's row-reverse — the
		   icon and label would render on the wrong side of the centered
		   bubble. */
		flex-direction: row;
	}
	.msg.compacted .body {
		background: var(--bg-main);
		border-style: dashed;
		color: var(--fg-muted);
		font-size: 12px;
	}
	/* Superseded messages: replaced by the summary but kept fully visible.
	   Dimmed so the transcript reads as history the model no longer sees. */
	.msg.superseded {
		opacity: 0.55;
	}
	.auto-compact {
		display: flex;
		align-items: center;
		gap: 4px;
		cursor: pointer;
		white-space: nowrap;
		/* Same strip typography as the rest of the bar. */
		font-size: 11px;
		color: var(--fg-muted);
	}
	.auto-compact input {
		margin: 0;
	}
	.compacting {
		color: var(--fg-muted);
		font-size: 11px;
		margin: 0 0 4px;
	}
	.error {
		color: var(--fg-error);
	}
	/* Rules chip + menu (Phase 1e). The menu opens upward from the strip so
	   it never covers the composer. */
	.rules-wrap {
		position: relative;
	}
	.rules-chip {
		font-size: 11px;
		color: var(--fg-muted);
		background: transparent;
		border: 1px dashed var(--border);
		border-radius: 999px;
		padding: 1px 8px;
		cursor: pointer;
		max-width: 320px;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.rules-chip:hover {
		border-style: solid;
		color: var(--fg);
	}
	.rules-chip.warn {
		color: var(--fg-warning, #b26a00);
		border-color: var(--fg-warning, #b26a00);
	}
	.rules-menu {
		position: absolute;
		bottom: calc(100% + 6px);
		left: 0;
		z-index: 30;
		min-width: 240px;
		background: var(--bg-panel);
		border: 1px solid var(--border);
		border-radius: 8px;
		padding: 10px;
		display: flex;
		flex-direction: column;
		gap: 6px;
		box-shadow: 0 6px 18px rgba(0, 0, 0, 0.25);
	}
	.rules-toggle {
		display: flex;
		align-items: center;
		gap: 6px;
		font-size: 12px;
		cursor: pointer;
	}
	.rules-warn {
		font-size: 11px;
		color: var(--fg-warning, #b26a00);
		margin: 0;
	}
	.rules-actions {
		display: flex;
		flex-direction: column;
		gap: 4px;
		border-top: 1px solid var(--border);
		padding-top: 6px;
	}
	.rules-actions button {
		font-size: 11px;
		text-align: left;
	}
</style>