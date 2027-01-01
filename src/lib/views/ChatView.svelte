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
import { onMount, tick, untrack } from 'svelte';
import { t } from '../i18n';
import {
	chat,
	providerModelsList,
	SKILL_TOKEN_TAIL,
	insertSkillToken,
	type ChatMsg,
	type MsgSeg,
	type StreamSeg,
	type ToolActivity
} from '../stores/chat.svelte';
import { reach } from '../stores/reach.svelte';
import { pickable } from '../reachList';
import { rules } from '../stores/rules.svelte';
import { settings } from '../stores/settings.svelte';
import { advance } from '../smooth';
import { ui } from '../stores/ui.svelte';
import { agents } from '../stores/agents.svelte';
import { draftBody, draftPath, draftSize } from '../draft';
import type { PlanStep } from '../plan';
import { commandLine } from '../commandline';
import { stripSuggestion } from '../suggestion';
import { baseName, pathKey } from '../paths';
import { fileRefKind, projectImages, projectPages, resolveFileRef } from '../fileRefs';
import PageThumb from '../components/PageThumb.svelte';
import { preview } from '../stores/preview.svelte';
import { renderMarkdown, extractLocalImages, extractCitations } from '../markdown';
import { externalHref } from '../links';
import { restoreDraft, switchDraft, type ComposerDraft } from '../composer-drafts';
import {
	rulesGlobalEnsure,
	skillsScan,
	openExternalUrl,
	readImageFile,
	clipboardReadImage,
	memoryPath,
	type Attachment,
	type CheckpointInfo,
	type RulesEnabled,
	fsCreateFile,
	writeTextFile,
	commandConfineAvailable,
	commandConfineProject,
	commandConfineProjectSet
} from '../ipc';
import { composer } from '../stores/composer.svelte';
import { terminal } from '../stores/terminal.svelte';
import { RUN_MARK } from '../markdown';
import {
	AttachmentError,
	MAX_FILE_BYTES,
	attachmentFromBytes,
	mimeFromName,
	sniffMime,
	visionSupported
} from '../attachments';
import { open, save } from '@tauri-apps/plugin-dialog';
import { conversationMarkdown, exportFileName } from '../chatExport';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import ProviderManager from './ProviderManager.svelte';
import ImageThumb from '../components/ImageThumb.svelte';
import DiffText from '../components/DiffText.svelte';
import Icon from '../components/Icon.svelte';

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
		// command_output/stop_command poll a background command by id: log the
		// id so the line says WHAT was polled instead of rendering blank (the
		// 180-line blank "Command" streak, user report 2026-12-16).
		if (v.id !== undefined) return `#${String(v.id)}`;
		// generate_image: the model asked for, until the result names the
		// one that drew (imageModel).
		if (typeof v.model === 'string') return v.model;
		return '';
	} catch {
		return '';
	}
}

/** The model that drew a picture, as the result of generate_image names
 *  it — also where the call left the choice to the server. */
function imageModel(tool: ToolActivity): string | null {
	if (tool.name !== 'generate_image' || !tool.ok) return null;
	return /\bmodel ([^()]+)\)\s*$/.exec(tool.detail ?? '')?.[1].trim() ?? null;
}

$effect(() => {
	void chat.refreshWriteAccess(chat.activeWorkspace);
});

function failLabel(reason: string): string {
	if (reason === 'cancelled') return t('chat.cancelled');
	if (reason === 'interrupted') return t('chat.interrupted');
	if (reason === 'cut off') return t('chat.cutOff');
	if (reason === 'cut off in a tool call') return t('chat.cutOffCall');
	if (reason.includes('error sending request')) return t('chat.unreachable');
	return `${t('chat.failed')}: ${reason}`;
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

/** One entry of a turn's transcript: prose, a line the user typed into the
 *  turn, a question with its answer, or a run of tool calls in a row. */
type TranscriptItem =
	| { kind: 'prose'; text: string; at?: number }
	| { kind: 'user'; text: string }
	| { kind: 'question'; tool: ToolActivity }
	| { kind: 'tools'; tools: ToolActivity[] };

/** How much of the prose still being written shows (see smooth.ts), and
 *  which prose that is: conversation and segment position. */
let flowShown = $state(0);
let flowKey = $state('');
/** The same count with its fraction; outside the effect, so a re-run of it
 *  does not start the text over. */
let flowExact = 0;
/** The running prose's key and length; null while the turn writes none. */
function flowTarget(): { key: string; length: number } | null {
	const stream = chat.activeStream;
	const last = stream?.segments[stream.segments.length - 1];
	if (!stream || last?.kind !== 'prose') return null;
	return { key: `${stream.conversationId}:${stream.segments.length}`, length: last.text.length };
}
$effect(() => {
	if (chat.activeStream === null) return;
	// Nothing moves for a reader who asked the system for less motion.
	if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) {
		flowKey = '';
		return;
	}
	let frame = 0;
	let last = performance.now();
	const step = (now: number) => {
		frame = requestAnimationFrame(step);
		// About thirty updates a second: each one renders the text again.
		if (now - last < 30) return;
		const target = flowTarget();
		if (target === null) {
			last = now;
			return;
		}
		if (target.key !== flowKey) {
			flowKey = target.key;
			flowExact = 0;
		}
		flowExact = advance(flowExact, target.length, now - last);
		last = now;
		if (Math.floor(flowExact) !== flowShown) flowShown = Math.floor(flowExact);
	};
	frame = requestAnimationFrame(step);
	return () => cancelAnimationFrame(frame);
});
/** The segments of a running turn as they show: the prose still being
 *  written up to where the even flow has got. */
function flowSegs(segs: StreamSeg[]): StreamSeg[] {
	const target = flowTarget();
	const last = segs[segs.length - 1];
	if (target === null || last?.kind !== 'prose' || flowKey === '') return segs;
	const shown = target.key === flowKey ? flowShown : 0;
	return [...segs.slice(0, -1), { ...last, text: last.text.slice(0, shown) }];
}

/** Orders a turn's segments for display. Blank prose (the line breaks models
 *  put between two calls) is dropped, so it neither leaves gaps nor splits a
 *  run of calls. */
function transcriptItems(
	segs: readonly (MsgSeg | StreamSeg)[],
	tools: ToolActivity[]
): TranscriptItem[] {
	const items: TranscriptItem[] = [];
	let next = 0;
	for (const s of segs) {
		if (s.kind === 'p' || s.kind === 'prose') {
			const text = stripSuggestion(s.text);
			if (text.trim()) items.push({ kind: 'prose', text, at: s.at });
		} else if (s.kind === 'u' || s.kind === 'user') {
			items.push({ kind: 'user', text: s.text });
		} else {
			// Live segments hold their own copy of the call, which never sees
			// the result: the tools list is the one that is kept current.
			const tool = tools[s.kind === 't' ? s.index : next++];
			if (!tool) continue;
			const last = items[items.length - 1];
			if (tool.name === 'ask_user') items.push({ kind: 'question', tool });
			else if (last?.kind === 'tools') last.tools.push(tool);
			else items.push({ kind: 'tools', tools: [tool] });
		}
	}
	return items;
}

/** The card's "always" when it covers more than the line. */
const GRANT_LABELS: Record<string, string> = {
	read: 'chat.approvalAlwaysRead',
	send: 'chat.approvalAlwaysSend',
	ssh: 'chat.approvalAlwaysSsh',
	powershell: 'chat.approvalAlwaysPowershell',
	desktop: 'chat.approvalAlwaysDesktop'
};

/** What the user tells the model when the card is turned down. */
let denyWhy = $state('');
function deny(): void {
	chat.resolveApproval('deny', denyWhy);
	denyWhy = '';
}
// A NEW card starts without a reason: one typed for a card that was then
// allowed (or left behind in another chat) must not go to the model with
// the next refusal.
let seenApprovalId: string | null = null;
$effect(() => {
	const id = chat.activeStream?.approval?.id ?? null;
	if (id !== seenApprovalId) {
		seenApprovalId = id;
		denyWhy = '';
	}
});

/** A settled turn: the trailing prose is the bubble's report, the rest is
 *  flat. Null when the message has no segments (one bubble). */
function splitTranscript(msg: ChatMsg): { flat: TranscriptItem[]; tail: string | null } | null {
	if (!msg.segs?.length) return null;
	const items = transcriptItems(msg.segs, msg.tools ?? []);
	const last = items[items.length - 1];
	if (last?.kind !== 'prose') return { flat: items, tail: null };
	// A last message that held nothing but the proposed reply is no report:
	// without this it shows as an empty bubble.
	return { flat: items.slice(0, -1), tail: last.text.trim() === '' ? null : last.text };
}

/** The question an ask_user call put to the user. */
function askedQuestion(tool: ToolActivity): string {
	try {
		const v = JSON.parse(tool.arguments) as Record<string, unknown>;
		return typeof v.question === 'string' ? v.question : '';
	} catch {
		return '';
	}
}

function givenAnswer(tool: ToolActivity): string {
	if (tool.answer) return tool.answer;
	if (!tool.ok || tool.detail?.startsWith('the user did not answer')) {
		return t('chat.questionUnanswered');
	}
	return tool.detail ?? '';
}

type StepKind = 'write' | 'command' | 'search' | 'web' | 'other' | 'read';
function stepKind(name: string): StepKind {
	if (name === 'write_file' || name === 'edit_file' || name === 'save_attachment' || name === 'save_generated') return 'write';
	if (['run_command', 'command_output', 'stop_command'].includes(name)) return 'command';
	if (name.startsWith('preview_')) return 'web';
	if (name.startsWith('mcp__')) return 'other';
	if (name === 'search') return 'search';
	if (name.startsWith('web_')) return 'web';
	if (['memory_note', 'generate_image', 'run_comfy_workflow', 'report_finding'].includes(name))
		return 'other';
	return 'read';
}

/** "3 files written, 5 commands, 1 failed" */
function stepsLabel(list: ToolActivity[]): string {
	const counts = new Map<StepKind, number>();
	for (const tool of list) {
		const kind = stepKind(tool.name);
		counts.set(kind, (counts.get(kind) ?? 0) + 1);
	}
	const parts = [...counts].map(([kind, n]) =>
		t(n === 1 ? `chat.steps.${kind}.one` : `chat.steps.${kind}`).replace('{n}', String(n))
	);
	return parts.join(', ');
}

function failedSteps(list: ToolActivity[]): number {
	return list.filter((tool) => tool.ok === false && !tool.unrun).length;
}

function stepName(name: string): string {
	const kind = stepKind(name);
	return kind === 'other' ? name : t(`chat.step.${kind}`);
}

interface ChangedFile {
	path: string;
	fullPath: string;
	backup: number | null;
	added: number;
	removed: number;
	undone: boolean;
}

/** The files a turn wrote, each once. */
function changedFiles(msg: ChatMsg): ChangedFile[] {
	const files = new Map<string, ChangedFile>();
	for (const { change } of msg.tools ?? []) {
		if (!change) continue;
		const known = files.get(change.full_path);
		if (known) {
			known.added += change.added;
			known.removed += change.removed;
		} else {
			files.set(change.full_path, {
				path: change.path,
				fullPath: change.full_path,
				backup: change.backup,
				added: change.added,
				removed: change.removed,
				undone: change.undone === true
			});
		}
	}
	return [...files.values()];
}

/** The run button of a block of commands: the user runs what the model
 *  proposed, in the terminal; the result comes back to the message box. */
function onRunClick(e: MouseEvent): void {
	const button = (e.target as Element | null)?.closest<HTMLElement>('.code-run');
	if (!button || button.dataset.run !== RUN_MARK) return;
	const code = button.parentElement?.querySelector('code')?.textContent;
	if (!code?.trim()) return;
	if (!ui.workspacePath) {
		ui.setStatus(t('chat.runNoProject'));
		return;
	}
	terminal.run(code, button.dataset.shell ?? null, true);
}

/** The copy button of a code block; the blocks are rendered as plain HTML. */
function onCopyClick(e: MouseEvent): void {
	const button = (e.target as Element | null)?.closest('.code-copy');
	const code = button?.parentElement?.querySelector('code')?.textContent;
	if (!button || code == null) return;
	navigator.clipboard
		.writeText(code.replace(/\n$/, ''))
		.then(() => {
			button.textContent = t('chat.copied');
			setTimeout(() => (button.textContent = t('chat.copyCode')), 1500);
		})
		.catch((err: unknown) => ui.setStatus(String(err)));
}
/** A link inside a rendered message never navigates the window: every click
 *  on one is taken over (middle click included), and only an http(s) address
 *  opens — in the system browser, like the source chips. */
function onLinkClick(e: MouseEvent): void {
	const anchor = (e.target as Element | null)?.closest('a');
	if (!anchor) return;
	e.preventDefault();
	const url = externalHref(anchor.getAttribute('href'));
	if (url) openCitation(url);
}
/** The pictures shown under a message: the ones it names by a full path,
 *  and for an answer also the ones it names inside the project and the
 *  ones its turn wrote — a generated picture shows whether or not the
 *  answer spells out where it went. */
function shownImages(msg: ChatMsg): { label: string; path: string }[] {
	const images = extractLocalImages(msg.content);
	if (msg.role !== 'assistant') return images;
	const written = (msg.tools ?? [])
		.map((tool) => tool.change)
		.filter((change) => change && !change.undone && fileRefKind(change.full_path) === 'image')
		.map((change) => change!.full_path);
	const seen = new Set(images.map((img) => pathKey(img.path)));
	for (const path of [...projectImages(msg.content, ui.workspacePath), ...written]) {
		if (seen.has(pathKey(path))) continue;
		seen.add(pathKey(path));
		images.push({ label: baseName(path), path });
	}
	return images;
}
/** The pages shown as small pictures under an answer: the ones its turn
 *  wrote and the ones it names inside the project. A handful at most. */
const MAX_PAGE_THUMBS = 6;
function shownPages(msg: ChatMsg): { label: string; path: string }[] {
	if (msg.role !== 'assistant' || msg.failed) return [];
	const written = (msg.tools ?? [])
		.map((tool) => tool.change)
		.filter((change) => change && !change.undone && fileRefKind(change.full_path) === 'page')
		.map((change) => change!.full_path);
	const seen = new Set<string>();
	const pages: { label: string; path: string }[] = [];
	for (const path of [...projectPages(msg.content, ui.workspacePath), ...written]) {
		if (seen.has(pathKey(path))) continue;
		seen.add(pathKey(path));
		pages.push({ label: baseName(path), path });
	}
	return pages.slice(0, MAX_PAGE_THUMBS);
}
/** A file the answer names opens on a click: a page in the preview, a
 *  picture in the viewer, anything else in the editor. */
function onFileClick(e: MouseEvent): void {
	const code = (e.target as Element | null)?.closest('code[data-file]');
	const path = resolveFileRef(code?.getAttribute('data-file') ?? '', ui.workspacePath);
	if (!path) return;
	const kind = fileRefKind(path);
	if (kind === 'page') void preview.openUrl(path);
	else if (kind === 'image') void ui.openImage(path);
	else void ui.openFile(path);
}
function copyButtons(node: HTMLElement): { destroy(): void } {
	node.addEventListener('click', onFileClick);
	node.addEventListener('click', onCopyClick);
	node.addEventListener('click', onRunClick);
	node.addEventListener('click', onLinkClick);
	node.addEventListener('auxclick', onLinkClick);
	return {
		destroy: () => {
			node.removeEventListener('click', onFileClick);
			node.removeEventListener('click', onCopyClick);
			node.removeEventListener('click', onRunClick);
			node.removeEventListener('click', onLinkClick);
			node.removeEventListener('auxclick', onLinkClick);
		}
	};
}

/** Which runs of tool calls are unfolded. */
let openSteps = $state<Record<string, boolean>>({});

function onActivate(e: KeyboardEvent, action: () => void): void {
	if (e.key === 'Enter' || e.key === ' ') {
		e.preventDefault();
		action();
	}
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
/** The pending confirmation is for the rewind that takes files back too. */
let confirmRestoreFiles = $state(false);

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

async function restoreCheckpointRow(id: string, files = false): Promise<void> {
	if (confirmRestoreId !== id || confirmRestoreFiles !== files) {
		confirmRestoreId = id;
		confirmRestoreFiles = files;
		return;
	}
	confirmRestoreId = null;
	const convId = chat.active?.id;
	if (!convId) return;
	if (await chat.restoreCheckpoint(convId, id, files)) void refreshCheckpoints();
}

async function deleteCheckpointRow(id: string): Promise<void> {
	const convId = chat.active?.id;
	if (!convId) return;
	if (await chat.deleteCheckpoint(convId, id)) void refreshCheckpoints();
}

/** Opens the chat's memory doc — its project's, or its own outside a
 *  project — in the code editor; the doc is a real file in the config dir,
 *  so the normal open/save flow applies. */
async function openMemory(): Promise<void> {
	const id = chat.active?.id;
	if (!id) return;
	try {
		const path = await memoryPath(id, chat.activeWorkspace);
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
let showRightsMenu = $state(false);
let showMoreMenu = $state(false);
let showAttachMenu = $state(false);
let attachWrap: HTMLElement | undefined = $state();
let moreWrap: HTMLElement | undefined = $state();

/** Tab whose name is being edited, with the edited text. */
let renamingTab = $state<string | null>(null);
let tabName = $state('');
let tabNameEl = $state<HTMLInputElement | null>(null);
async function startTabRename(id: string, title: string): Promise<void> {
	renamingTab = id;
	tabName = title;
	await tick();
	tabNameEl?.focus();
	tabNameEl?.select();
}
function commitTabRename(): void {
	if (renamingTab !== null) chat.renameConversation(renamingTab, tabName);
	renamingTab = null;
}

/** One picker for provider and model: every provider with its models. */
const modelChoices = $derived(
	chat.providers.map((p) => {
		const models = [...providerModelsList(p)];
		const current = p.id === chat.activeProvider?.id ? chat.activeModel : undefined;
		if (current && !models.includes(current)) models.unshift(current);
		return { id: p.id, name: p.name, models: models.length ? models : [''] };
	})
);
function pickModel(value: string): void {
	const [providerId, model] = JSON.parse(value) as [string, string];
	if (providerId !== chat.activeProvider?.id) chat.setActiveProvider(providerId);
	if (model) chat.setActiveModel(model);
}

/** Running tasks besides the chats themselves, which show on their tabs. */
const otherAgents = $derived(agents.live.filter((a) => a.kind !== 'chat'));

const rulesTrouble = $derived(
	rules.anyTruncated || rules.reportFailed || rules.failedScopes.length > 0
);

const contextPercent = $derived(
	chat.contextWindow === null ? null : Math.round((chat.contextTokens / chat.contextWindow) * 100)
);
/** Why the context readout is marked; null while all is well. */
const contextWarning = $derived.by(() => {
	// NOTE: no branch for `contextWindow === null` — that state means "no
	// provider at all" (or the first refresh hasn't landed), where a hint to
	// override/test the provider record would name a provider that does not
	// exist. The fallback branch below is the real "window unknown" case.
	// Window resolved but only to the conservative floor: compaction is armed, so
	// this is a "limit is a guess" notice, not a blocker. Surfaced before the
	// near-limit notices so it is not masked once the history grows.
	if (chat.contextWindowIsFallback) return t('chat.status.windowUnknownHint');
	if (!chat.active || !chat.compactThresholdReached) return null;
	if (chat.active.autoCompact === false) return t('chat.status.compact');
	return chat.compactPending ? t('chat.status.compactAuto') : null;
});
const contextTitle = $derived.by(() => {
	const size = chat.contextWindow === null ? '' : ` / ${chat.contextWindow.toLocaleString()}`;
	const lines = [`${t('chat.status.tokens')}: ${chat.contextTokens.toLocaleString()}${size}`];
	const usage = chat.active?.usage;
	if (usage) {
		lines.push(`${t('chat.usage')}: ${usage.input_tokens ?? '?'}↓ / ${usage.output_tokens ?? '?'}↑`);
	}
	if (contextWarning) lines.push(contextWarning);
	return lines.join('\n');
});
const rightsOn = $derived(
	[
		chat.planModeOn && t('chat.planMode'),
		settings.webTools && chat.webToolsOn && t('chat.webTools'),
		chat.activeWorkspace && chat.writeAccess && t('chat.writeAccess'),
		settings.commandTools && chat.execToolsOn && t('chat.commandTools'),
		settings.commandTools && chat.activeWorkspace && chat.commandAccess && t('chat.commandAccess'),
		settings.commandTools && chat.autoApproveOn && t('chat.autoApprove')
	].filter((x): x is string => typeof x === 'string' && x !== '')
);

/** The active chat as a Markdown file, where the save dialog says. */
async function saveAsMarkdown(): Promise<void> {
	const conv = chat.active;
	if (!conv) return;
	const title = conv.title || t('chat.newChat');
	const path = await save({
		defaultPath: exportFileName(title),
		filters: [{ name: 'Markdown', extensions: ['md'] }]
	});
	if (typeof path !== 'string') return;
	const text = conversationMarkdown(title, conv.messages, {
		user: t('chat.export.user'),
		assistant: t('chat.export.assistant'),
		summary: t('chat.export.summary'),
		attachments: t('chat.export.attachments')
	});
	try {
		// A new file has to exist before it is written; one the dialog
		// already asked about is there.
		await fsCreateFile(path).catch(() => undefined);
		await writeTextFile(path, text, null);
		ui.setStatus(t('chat.export.saved'));
	} catch (err) {
		ui.setStatus(String(err));
	}
}

/** The user message being edited. Gone when the chat changes under it. */
let editing = $state<{ index: number; text: string } | null>(null);
$effect(() => {
	void chat.activeId;
	editing = null;
});

async function sendEdit(): Promise<void> {
	if (!editing) return;
	const { index, text } = editing;
	const later = chat.turnsAfter(index);
	if (later > 0 && !window.confirm(t('chat.editConfirm').replace('{n}', () => String(later)))) return;
	editing = null;
	await chat.editAndResend(index, text);
}

/** Whether this system can hold commands to reading. */
let confineAvailable = $state(false);
void commandConfineAvailable()
	.then((on) => (confineAvailable = on))
	.catch(() => undefined);

/** Whether confined commands can write in the open project folder: a mark
 *  on the folder itself, so it is asked, not remembered. */
let confineProject = $state(false);
let confineProjectBusy = $state(false);
$effect(() => {
	const root = ui.workspacePath;
	const shown = confineAvailable && chat.commandConfinedOn;
	confineProject = false;
	if (!root || !shown) return;
	void commandConfineProject(root)
		.then((on) => {
			if (ui.workspacePath === root) confineProject = on;
		})
		.catch(() => undefined);
});
async function setConfineProject(on: boolean): Promise<void> {
	const root = ui.workspacePath;
	if (!root || confineProjectBusy) return;
	if (on && !window.confirm(t('chat.confineProjectConfirm').replace('{path}', () => root))) return;
	confineProjectBusy = true;
	try {
		confineProject = await commandConfineProjectSet(root, on);
	} catch (err) {
		ui.setStatus(String(err));
	} finally {
		confineProjectBusy = false;
	}
}

/** Citation chips (Phase 1d): click opens the URL in the default browser
 *  through the Rust guard (http/https only, no blocked ranges). The chip shows
 *  the host; the full URL is the tooltip. Opening is best-effort — a refusal
 *  surfaces in the status bar rather than navigating the webview. */
function openCitation(url: string): void {
	openExternalUrl(url).catch((err: unknown) => {
		ui.setStatus(`${t('chat.linkFailed')}: ${String(err)}`);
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
let rightsWrap: HTMLElement | undefined = $state();

/** The skill picker + textarea wrapper: outside-click dismissal compares
 *  against it, like the rules menu does against its chip. */
let pickerWrap: HTMLElement | undefined = $state();

/** Closes the rules menu and the skill picker on a click outside them, or on
 *  Escape. */
function onWindowClick(e: MouseEvent): void {
	const target = e.target instanceof Node ? e.target : null;
	if (showRightsMenu && !(target && rightsWrap?.contains(target))) showRightsMenu = false;
	if (showAttachMenu && !(target && attachWrap?.contains(target))) showAttachMenu = false;
	if (showMoreMenu && !(target && moreWrap?.contains(target))) showMoreMenu = false;
	if (skillPopupOpen && !(target && pickerWrap?.contains(target))) skillPopupOpen = false;
}

function onWindowKeydown(e: KeyboardEvent): void {
	if (e.key === 'Escape') showRightsMenu = showMoreMenu = showAttachMenu = false;
}

/** Typed scope list for the menu's checkbox rows (template arrays widen to
 *  string[], which would break the RulesEnabled index). */
const RULE_SCOPES: (keyof RulesEnabled)[] = ['global', 'project', 'provider'];

onMount(() => {
	chat.init();
	reach.init();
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
		window.removeEventListener('dragover', onPageDragOver);
		window.removeEventListener('dragleave', onPageDragLeave);
		window.removeEventListener('drop', onPageDrop);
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
/** Ticks once a second while a turn runs: the live status line
 *  derives from this, not from per-element timers. */
let nowMs = $state(Date.now());
$effect(() => {
	if (chat.activeStream === null) return;
	nowMs = Date.now();
	const id = setInterval(() => (nowMs = Date.now()), 1000);
	return () => clearInterval(id);
});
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
/** The reader moved the list by hand: from then on only the very bottom
 *  pins again. Without it a fast stream pulled the view back down before a
 *  scroll got past the pin's margin — the list could not be moved at all
 *  while the model wrote. */
let released = false;
function onMessagesScroll(): void {
	const el = messagesEl;
	if (!el) return;
	atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < (released ? 4 : 80);
	if (atBottom) released = false;
}
function onMessagesWheel(e: WheelEvent): void {
	if (e.deltaY < 0) {
		released = true;
		atBottom = false;
	}
}
function onMessagesKey(e: KeyboardEvent): void {
	if (e.key === 'PageUp' || e.key === 'ArrowUp' || e.key === 'Home') {
		released = true;
		atBottom = false;
	}
}
/** A press on the list itself is the scrollbar: its drag decides alone. */
function onMessagesPress(e: PointerEvent): void {
	if (e.target === messagesEl) released = true;
}
/** Listens for the reader's own scrolling on the list (an action: the list
 *  is no control, so the handlers do not belong in its markup). */
function handScroll(el: HTMLElement) {
	el.addEventListener('wheel', onMessagesWheel, { passive: true });
	el.addEventListener('keydown', onMessagesKey);
	el.addEventListener('pointerdown', onMessagesPress);
	return {
		destroy() {
			el.removeEventListener('wheel', onMessagesWheel);
			el.removeEventListener('keydown', onMessagesKey);
			el.removeEventListener('pointerdown', onMessagesPress);
		}
	};
}
/** The picture opened large from its tile; null = none. */
let zoomed = $state<string | null>(null);
function onZoomKey(e: KeyboardEvent): void {
	if (e.key === 'Escape') zoomed = null;
}
$effect(() => {
	if (zoomed === null) return;
	window.addEventListener('keydown', onZoomKey);
	return () => window.removeEventListener('keydown', onZoomKey);
});
/** Seconds of backend silence before the status line says so. */
const SILENCE_SECS = 2;
function elapsedLabel(since: number): string {
	const secs = Math.max(0, Math.floor((nowMs - since) / 1000));
	return `${Math.floor(secs / 60)}:${String(secs % 60).padStart(2, '0')}`;
}
/** Status line of a draft: what the model is producing, and how much. */
function draftLabel(name: string | null, text: string): string {
	if (name === null) return t('chat.draft.think');
	if (name === 'run_command') return t('chat.draft.command');
	if (name === 'update_plan') return t('chat.draft.plan');
	if (name !== 'write_file' && name !== 'edit_file')
		return t('chat.draft.tool').replace('{target}', () => name);
	const path = draftPath(text);
	const label = path
		? t('chat.draft.write').replace('{target}', () => path)
		: t('chat.draft.writeUnknown');
	const kb = (draftSize(text) / 1024).toLocaleString([], {
		minimumFractionDigits: 1,
		maximumFractionDigits: 1
	});
	return `${label} … ${kb} KB`;
}
/** The live view under the status line; it follows new text until the
 *  reader scrolls up inside it. */
let draftOpen = $state(false);
let draftEl = $state<HTMLElement | null>(null);
let draftPinned = true;
function onDraftScroll(): void {
	if (draftEl) draftPinned = draftEl.scrollHeight - draftEl.scrollTop - draftEl.clientHeight < 24;
}
function toggleDraft(): void {
	draftOpen = !draftOpen;
	draftPinned = true;
}
$effect(() => {
	void chat.activeStream?.draft?.text;
	if (draftEl && draftPinned) draftEl.scrollTop = draftEl.scrollHeight;
});
/** The card the active conversation's turn is parked on, if any. */
let pendingCardEl = $state<HTMLElement | null>(null);
const cardPending = $derived(
	chat.activeStream?.approval !== undefined || chat.activeStream?.question !== undefined
);
let dockHeight = $state(0);
/** Room the waiting card takes at the list's end. */
const dockPad = $derived(cardPending ? dockHeight + 8 : 0);
/** Status-strip chip: jumps to the waiting card when it is in this
 *  conversation, otherwise opens the follow view. */
function openAgentStatus(): void {
	if (cardPending && pendingCardEl) {
		pendingCardEl.scrollIntoView({ block: 'center', behavior: 'smooth' });
	} else {
		ui.mainView = 'core.agents';
	}
}
/** Back to the bottom after reading history; re-arms the pin. */
function jumpToLatest(): void {
	const el = messagesEl;
	if (!el) return;
	el.scrollTop = el.scrollHeight;
	atBottom = true;
	released = false;
}
$effect(() => {
	const conv = chat.active;
	const id = conv?.id ?? null;
	const messageCount = conv?.messages.length ?? 0;
	const streamLen = chat.activeStream?.text.length ?? 0;
	// The even flow grows the list between two arrivals of text.
	const flowLen = flowShown;
	// The approval card grows the bubble WITHOUT touching text length or the
	// message count: without this dependency the pin effect never re-runs when
	// the card appears, and the parked turn's Run/Deny buttons stay below the
	// fold (user report 2026-12-08).
	const approvalId = chat.activeStream?.approval?.id ?? null;
	// Same for the decision question card.
	const questionId = chat.activeStream?.question?.id ?? null;
	const dock = dockPad;
	// And for the live status line with its opened view.
	const draftLen = chat.activeStream?.draft?.text.length ?? null;
	const draftShown = draftOpen;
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
	void flowLen;
	void approvalId;
	void questionId;
	void dock;
	void draftLen;
	void draftShown;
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
	showRightsMenu = false;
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
	void chat.send(text, atts).then((taken) => {
		// Not taken (no provider, stopped before anything was written): the
		// message is nowhere in the history, so it goes back into the box.
		if (taken) return;
		const back = restoreDraft({ input, pending }, { input: text, pending: atts });
		input = back.input;
		pending = back.pending;
	});
}

// -- Phase 1g attachments: clipboard screenshots & file upload --------------

/** Pending attachments in the composer (images / PDFs / text files), cleared
 *  on send. Images arrive already downscaled to a quota-safe JPEG. */
let pending = $state<Attachment[]>([]);

// What is typed but not sent belongs to its conversation: on a switch it
// stays behind and the other chat's own draft shows.
const drafts = new Map<string, ComposerDraft<Attachment>>();
let draftOf: string | null = chat.activeId;
$effect(() => {
	const id = chat.activeId;
	if (id === draftOf) return;
	const next = untrack(() => switchDraft(drafts, draftOf, id, { input, pending }));
	draftOf = id;
	input = next.input;
	pending = next.pending;
});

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

// What the side panels hand over: a command's output, a picked element, a
// picture of the preview.
$effect(() => {
	if (composer.inbox.length === 0) return;
	for (const item of composer.take()) {
		if (item.text) input = input.trim() ? `${input.trimEnd()}\n\n${item.text}` : item.text;
		if (item.attachments) addAttachments(item.attachments);
	}
});

function loadAttachmentPaths(paths: string[]): Promise<void> {
	return loadAttachments(
		paths.map((path) => ({ name: baseName(path), read: () => readImageFile(path) }))
	);
}

/** Why a file was refused, in the user's language. */
function attachError(err: unknown): string {
	if (!(err instanceof AttachmentError)) return String(err);
	return t(`attach.${err.reason}`).replace('{name}', err.file).replace('{limit}', err.limit);
}

/** Reads each file and builds an attachment; collects refusals so the user
 *  hears WHY a file was not added (Phase 1g). */
async function loadAttachments(
	files: { name: string; read: () => Promise<ArrayBuffer> }[]
): Promise<void> {
	const ok: Attachment[] = [];
	const failed: string[] = [];
	for (const { name, read } of files) {
		try {
			let bytes: Uint8Array;
			try {
				bytes = new Uint8Array(await read());
			} catch (err) {
				// The reader refuses files far past any limit before reading.
				if (String(err).includes('too large')) {
					throw new AttachmentError('tooLarge', name, `${MAX_FILE_BYTES >> 20} MiB`);
				}
				throw err;
			}
			const mime = mimeFromName(name) ?? sniffMime(bytes);
			ok.push(await attachmentFromBytes(bytes, name, mime));
		} catch (err) {
			failed.push(attachError(err));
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
		ui.setStatus(attachError(err));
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
				ui.setStatus(attachError(err));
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

/** On Windows the native file drop would swallow every drag inside the page
 *  (tree rows, tabs), so it is off there and files arrive as a page event. */
const PAGE_DROP = navigator.userAgent.includes('Windows');
const hasFiles = (e: DragEvent): boolean => e.dataTransfer?.types.includes('Files') ?? false;

function onPageDragOver(e: DragEvent): void {
	if (hasFiles(e)) dragOver = true;
}

function onPageDragLeave(e: DragEvent): void {
	// Without a target the pointer has left the window.
	if (e.relatedTarget === null) dragOver = false;
}

function onPageDrop(e: DragEvent): void {
	dragOver = false;
	const files = [...(e.dataTransfer?.files ?? [])];
	if (hasFiles(e) && files.length) {
		void loadAttachments(
			files.map((file) => ({ name: file.name, read: () => file.arrayBuffer() }))
		);
	}
}

async function setupDragDrop(): Promise<void> {
	if (PAGE_DROP) {
		window.addEventListener('dragover', onPageDragOver);
		window.addEventListener('dragleave', onPageDragLeave);
		window.addEventListener('drop', onPageDrop);
		return;
	}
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

/** The model's draft reply, while the composer is empty. */
const suggestion = $derived(input === '' && pending.length === 0 ? chat.suggestion : null);
function acceptSuggestion(): void {
	if (suggestion === null) return;
	input = suggestion;
	taEl?.focus();
}

function onKeydown(e: KeyboardEvent): void {
	if (e.key === 'Tab' && !e.shiftKey && !e.ctrlKey && suggestion !== null) {
		e.preventDefault();
		acceptSuggestion();
		return;
	}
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

/** With the session tree open the chat needs neither tabs nor the new-chat
 *  button: the tree picks and adds chats. Only the ⋯ menu stays, floating
 *  in the corner, so the chat gets the full height. */
const pickedLeft = $derived(ui.sidebarView === 'core.projects' || ui.sidebarView === 'core.sessions');

function newChat(): void {
	const provider = chat.activeProvider ?? chat.providers[0];
	if (!provider) {
		showProviders = true;
		return;
	}
	chat.newConversation(provider);
}
</script>

{#snippet toolRow(tool: ToolActivity)}
	<span class="tool-name" title={tool.name}>{stepName(tool.name)}</span>
	<span class="tool-arg">{imageModel(tool) ?? toolTarget(tool.arguments)}</span>
	{#if tool.unrun}
		<span class="tool-unrun" title={tool.detail}>{t('chat.toolUnrun')}</span>
	{:else if tool.ok === true}
		<span class="tool-ok">✓</span>
	{:else if tool.ok === false}
		<span class="tool-fail" title={tool.detail}>✕</span>
	{:else}
		<span class="spin" aria-hidden="true"></span>
	{/if}
{/snippet}

<!-- Tool calls in a row: one line, the single calls on click. -->
<!-- `live`: the turn is still running. The line then always carries the
     newest call, finished or not, so it changes its text in place instead of
     growing and shrinking with every call. -->
{#snippet steps(list: ToolActivity[], key: string, live = false)}
	{@const open = openSteps[key] === true}
	{@const last = list[list.length - 1]}
	{@const toggle = () => (openSteps[key] = !open)}
	<div
		class="tool-live"
		class:steady={live}
		role="button"
		tabindex="0"
		aria-expanded={open}
		title={t(open ? 'chat.toolLogHide' : 'chat.toolLogShow')}
		onclick={toggle}
		onkeydown={(e) => onActivate(e, toggle)}
	>
		{#if list.length === 1}
			{@render toolRow(last)}
		{:else}
			<span class="steps-label">{stepsLabel(list)}</span>
			{#if failedSteps(list)}
				<span class="tool-fail steps-failed">· {t('chat.steps.failed').replace('{n}', String(failedSteps(list)))}</span>
			{/if}
			{#if (live || (last.ok === undefined && !last.unrun)) && !open}
				{@render toolRow(last)}
			{/if}
		{/if}
		<span class="chevron" class:open aria-hidden="true">›</span>
	</div>
	{#if open}
		<div class="tool-log open">
			{#each list as tool, ti (ti)}
				<div class="tool-line">{@render toolRow(tool)}</div>
				{#if tool.ok === false && tool.detail}
					<div class="tool-detail">{tool.detail}</div>
				{/if}
			{/each}
		</div>
	{/if}
{/snippet}

<!-- The model's step list (update_plan). Every row has one fixed height
     and the three marks one size, so a step changing state moves nothing. -->
{#snippet planBox(list: PlanStep[])}
	<div class="plan-box" role="list">
		{#each list as step, si (si)}
			<div class="plan-row" role="listitem" class:running={step.state === 'running'} title={step.text}>
				{#if step.state === 'done'}
					<svg class="plan-mark" viewBox="0 0 14 14" aria-hidden="true">
						<circle cx="7" cy="7" r="7" fill="currentColor" />
						<path d="M4 7.2 6.2 9.4 10 5" fill="none" stroke="var(--bg-main)" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" />
					</svg>
				{:else}
					<span class="plan-mark {step.state}" aria-hidden="true"></span>
				{/if}
				<span class="plan-text">{step.text}</span>
			</div>
		{/each}
	</div>
{/snippet}

{#snippet transcript(items: TranscriptItem[], key: string, live = false)}
	{#each items as item, n (n)}
		{#if item.kind === 'prose'}
			<div class="seg-prose" title={timeLabel(item.at)}>{@html renderMarkdown(item.text)}</div>
		{:else if item.kind === 'user'}
			<div class="seg-user"><span class="plain">{item.text}</span></div>
		{:else if item.kind === 'tools'}
			{@render steps(item.tools, `${key}:${n}`, live)}
		{:else if item.tool.answer || item.tool.ok !== undefined}
			<div class="seg-qa">
				<p class="qa-question">{askedQuestion(item.tool)}</p>
				<p class="qa-answer">{givenAnswer(item.tool)}</p>
			</div>
		{/if}
	{/each}
{/snippet}

{#snippet changesLine(msg: ChatMsg)}
	{@const files = changedFiles(msg)}
	{#if files.length}
		{@const added = files.reduce((sum, f) => sum + f.added, 0)}
		{@const removed = files.reduce((sum, f) => sum + f.removed, 0)}
		<!-- The full list lives in the changes rail of the projects page: a
		     turn with hundreds of files must not push the answer's summary out
		     of sight, so the chat keeps one line that points there (user ask
		     2026-12-12). -->
		<button
			class="changes-line"
			title={t('changes.openHint')}
			onclick={() => (ui.sidebarView = 'core.projects')}
		>
			<span>{t('changes.filesChanged').replace('{n}', String(files.length))}</span>
			<span class="change-added">+{added}</span>
			<span class="change-removed">−{removed}</span>
		</button>
	{/if}
{/snippet}

{#snippet planRun(msg: ChatMsg, index: number)}
	{#if chat.planModeOn && msg.role === 'assistant' && !msg.failed && !chat.busy && index === (chat.active?.messages.length ?? 0) - 1}
		<p class="failed muted">
			<button class="resume" onclick={() => chat.runPlan()}>{t('chat.planRun')}</button>
		</p>
	{/if}
{/snippet}

<!-- The answers a question of the model has, when it named more than one:
     a click sends it. One answer alone stays the draft in the input. -->
{#snippet replies(msg: ChatMsg, index: number)}
	{#if msg.suggestions && index === (chat.active?.messages.length ?? 0) - 1 && !chat.busy}
		<div class="replies">
			{#each msg.suggestions as reply (reply)}
				<button type="button" onclick={() => void chat.send(reply)}>{reply}</button>
			{/each}
		</div>
	{/if}
{/snippet}

{#snippet failure(msg: ChatMsg, index: number)}
	{#if msg.failed && !msg.sentOver}
		<p
			class="failed"
			class:muted={['cancelled', 'interrupted', 'cut off', 'cut off in a tool call'].includes(msg.failed)}
			title={msg.failed}
		>
			<span>{failLabel(msg.failed)}</span>
			{#if index === (chat.active?.messages.length ?? 0) - 1 && !chat.busy}
				<!-- After a call cut off at the limit, a plain "continue" made
				     the model write the same oversized call again: that resume
				     asks for smaller steps (user report 2026-12-19). -->
				<button
					class="resume"
					onclick={() =>
						void chat.send(
							t(
								msg.failed === 'cut off in a tool call'
									? 'chat.resumeSplitPrompt'
									: 'chat.resumePrompt'
							)
						)}
				>
					{t('chat.resume')}
				</button>
			{/if}
		</p>
	{/if}
{/snippet}

<div class="chat" class:unframed={!settings.answerFrame}>
	<header class="bar" class:floating={pickedLeft}>
		<!-- History switcher: only once there is something to switch between
		     (a lone/absent conversation made this look like a broken, empty
		     provider dropdown — user screenshot 2026-12-06). The provider
		     picker lives in the status strip below. -->
		<!-- Picked from the session list on the left, a chat needs no tab. -->
		{#if chat.chatTabs.length > 0 && !pickedLeft}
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
							draggable={renamingTab !== id}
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
							{#if renamingTab === id}
								<input
									class="tab-name"
									bind:this={tabNameEl}
									bind:value={tabName}
									placeholder={t('sessions.name')}
									aria-label={t('sessions.name')}
									maxlength="80"
									onblur={commitTabRename}
									onkeydown={(e) => {
										if (e.key === 'Enter') commitTabRename();
										if (e.key === 'Escape') renamingTab = null;
									}}
								/>
							{:else}
							<div
								role="button"
								tabindex="0"
								class="tab-label"
								title={
									(conv.title || t('chat.newChat')) +
									(!streamingHere && chat.runningCount > 0
										? ` — ${t('chat.tabStreamingElsewhere')}`
										: '') +
									` — ${t('chat.tabRename')}`
								}
								ondblclick={() => void startTabRename(id, conv.title)}
								onclick={() => chat.selectConversation(id)}
								onkeydown={(e) => {
									if (e.key === 'Enter' || e.key === ' ') chat.selectConversation(id);
								}}
							>
								{conv.title || t('chat.newChat')}
							</div>
							{/if}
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
		{#if !pickedLeft}
			<button class="quiet" onclick={newChat} title={t('chat.newChat')} aria-label={t('chat.newChat')}
				>+</button
			>
			<span class="spacer"></span>
		{/if}
		<div class="rules-wrap" bind:this={moreWrap}>
			<button
				class="quiet"
				class:on={showCheckpoints}
				onclick={() => (showMoreMenu = !showMoreMenu)}
				title={t('chat.more')}
				aria-label={t('chat.more')}
				aria-expanded={showMoreMenu}>⋯</button
			>
			{#if showMoreMenu}
				<div class="rules-menu more" role="menu">
					{#if chat.active}
						<button
							class="menu-item"
							onclick={() => {
								showMoreMenu = false;
								void openMemory();
							}}>{t('chat.memory')}</button
						>
						<button
							class="menu-item"
							onclick={() => {
								showMoreMenu = false;
								toggleCheckpoints();
							}}>{t('chat.checkpoints')}</button
						>
						<button
							class="menu-item"
							onclick={() => {
								showMoreMenu = false;
								void saveAsMarkdown();
							}}>{t('chat.saveMarkdown')}</button
						>
					{/if}
					<button
						class="menu-item"
						onclick={() => {
							showMoreMenu = false;
							showProviders = true;
						}}>{t('chat.manage')}</button
					>
					<label class="rules-toggle menu-item" title={t('chat.status.autoCompactHint')}>
						<input
							type="checkbox"
							checked={chat.autoCompactOn}
							onchange={(e) => chat.setAutoCompact(e.currentTarget.checked)}
						/>
						{t('chat.status.autoCompact')}
					</label>
				</div>
			{/if}
		</div>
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
							class={confirmRestoreId === cp.id && !confirmRestoreFiles ? 'danger' : ''}
							disabled={chat.activeStream !== null}
							onclick={() => restoreCheckpointRow(cp.id)}
						>
							{confirmRestoreId === cp.id && !confirmRestoreFiles
								? t('chat.restoreConfirm')
								: t('chat.restore')}
						</button>
						<button
							class={confirmRestoreId === cp.id && confirmRestoreFiles ? 'danger' : ''}
							disabled={chat.activeStream !== null}
							title={t('chat.restoreFilesTitle')}
							onclick={() => restoreCheckpointRow(cp.id, true)}
						>
							{confirmRestoreId === cp.id && confirmRestoreFiles
								? t('chat.restoreConfirm')
								: t('chat.restoreFiles')}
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
			<div
				class="messages"
				class:reading={settings.chatReading}
				bind:this={messagesEl}
				use:copyButtons
				use:handScroll
				onscroll={onMessagesScroll}
				style:padding-bottom={dockPad ? `${dockPad + 12}px` : null}
			>
				{#each chat.active?.messages ?? [] as msg, i (i)}
					{@const stream = chat.activeStream}
					{@const streamingSlot = stream !== null && i === stream.assistantIndex && !msg.content && !msg.failed}
					<!-- Local image references become thumbnail chips on EVERY
					     message, not just model replies: pasting a path into your
					     own message is how images enter a conversation. User text
					     still renders plain. -->
					{@const images = shownImages(msg)}
					{@const pages = shownPages(msg)}
					<!-- Citation chips (Phase 1d): http(s) URLs an answer names,
					     rendered under it. Only settled messages cite — a streaming
					     slot has no final text yet. -->
					{@const citations = msg.role === 'assistant' ? extractCitations(msg.content) : []}
					{@const segsView = msg.role === 'assistant' ? splitTranscript(msg) : null}
					<!-- Stopped by "Send now" before it said or did anything:
					     nothing to show. -->
					{@const sentOverEmpty = msg.sentOver === true && !msg.content && !msg.tools?.length}
					{#if !streamingSlot && !msg.midTurn && !sentOverEmpty}
					<div
						class="msg"
						class:user={msg.role === 'user'}
						class:assistant={msg.role === 'assistant'}
						class:compacted={msg.compacted}
						class:superseded={msg.superseded}
						title={msg.role === 'assistant' && msg.model ? msg.model : undefined}
					>
						{#if msg.compacted || msg.superseded || msg.noTools}
							<div class="role">
								{#if msg.compacted}
									<span class="who" title={t('chat.compactedHint')}>{t('chat.compactedLabel')}</span>
								{/if}
								<!-- Readable, but out of the model context. -->
								{#if msg.superseded}
									<span class="who" title={t('chat.supersededHint')}>{t('chat.supersededLabel')}</span>
								{/if}
								<!-- Fabrication guard (2026-12-13): the turn ended with zero
								     tool calls while tools were available. -->
								{#if msg.noTools}
									<span class="no-tools" title={t('chat.noToolsHint')}>{t('chat.noToolsLabel')}</span>
								{/if}
							</div>
						{/if}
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
							{@render transcript(segsView.flat, `${chat.activeId}:${i}`)}
							{#if msg.plan?.length}
								{@render planBox(msg.plan)}
							{/if}
							{#if segsView.tail !== null || msg.failed || images.length || citations.length}
								<div class="body">
									{#if segsView.tail !== null}
										{@html renderMarkdown(segsView.tail)}
									{/if}
									{#if images.length || pages.length}
										<div class="thumbs">
											{#each pages as page (page.path)}
												<PageThumb path={page.path} label={page.label} />
											{/each}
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
									{@render failure(msg, i)}
									{@render planRun(msg, i)}
									{@render replies(msg, i)}
								</div>
							{/if}
							{@render changesLine(msg)}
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
												<button
													type="button"
													class="attach-open"
													onclick={() => (zoomed = `data:${a.mime};base64,${a.data ?? a.thumb}`)}
												>
													<img class="attach-thumb" src="data:{a.mime};base64,{a.thumb ?? a.data}" alt={a.name} />
												</button>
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
								{@render steps(msg.tools, `${chat.activeId}:${i}:all`)}
							{/if}
							{#if msg.plan?.length}
								{@render planBox(msg.plan)}
							{/if}
							{#if msg.role === 'assistant' || msg.compacted}
								{@const html = renderMarkdown(msg.content)}
								{@html html}
							{:else if editing?.index === i}
								<textarea
									class="edit-text"
									rows={Math.min(12, Math.max(2, editing.text.split('\n').length))}
									bind:value={editing.text}
									onkeydown={(e) => {
										if (e.key === 'Escape') editing = null;
									}}
								></textarea>
								<div class="edit-actions">
									<button type="button" onclick={() => (editing = null)}>{t('chat.editCancel')}</button>
									<button
										type="button"
										class="primary"
										disabled={!editing.text.trim()}
										onclick={() => void sendEdit()}>{t('chat.editSend')}</button
									>
								</div>
							{:else}
								<span class="plain">{msg.content}</span>
								{#if msg.role === 'user' && chat.canEdit(i)}
									<button
										type="button"
										class="edit-msg"
										onclick={() => (editing = { index: i, text: msg.content })}
										>{t('chat.edit')}</button
									>
								{/if}
							{/if}
							{#if images.length || pages.length}
								<div class="thumbs">
									{#each pages as page (page.path)}
										<PageThumb path={page.path} label={page.label} />
									{/each}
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
							{@render failure(msg, i)}
							{@render planRun(msg, i)}
							{@render replies(msg, i)}
						</div>
						{/if}
					</div>
					{/if}
				{:else}
					<div class="empty">
						<p>{t('chat.empty')}</p>
					</div>
				{/each}

				{#if chat.canRegenerate}
					<div class="regenerate">
						<button type="button" onclick={() => void chat.regenerate()}>
							<Icon name="refresh" size={12} />
							{t('chat.regenerate')}
						</button>
					</div>
				{/if}

				<!-- The streaming bubble belongs to ITS conversation only: while a
				     (compaction) turn runs in the background, another chat's view
				     must not show its text. 4c: several conversations stream at
				     once, so the bubble renders the active one's stream. -->
				{#if chat.activeStream !== null}
					{@const stream = chat.activeStream}
					<div class="msg assistant">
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
								<!-- Transcript layout (user ask 2026-12-10/11): process
								     lines AND narration sit OUTSIDE the bubble while
								     they appear; the bubble is only the settled final
								     report of the finished turn. -->
								{@render transcript(
									transcriptItems(flowSegs(stream.segments), stream.tools),
									`${stream.conversationId}:${stream.assistantIndex}`,
									true
								)}
								{#if stream.plan?.length}
									{@render planBox(stream.plan)}
								{/if}
								<!-- The live line lives in a slot that keeps its room
								     between rounds: appearing and vanishing must not move
								     the whole transcript (user report 2026-12-12). -->
								<div class="live-slot">
									{#if stream.draft}
										{@const draft = stream.draft}
										<button
											class="draft-line"
											title={t(draftOpen ? 'chat.draft.hide' : 'chat.draft.show')}
											aria-expanded={draftOpen}
											onclick={toggleDraft}
											><span class="spin" aria-hidden="true"></span>
											{draftLabel(draft.name, draft.text)} · {elapsedLabel(draft.startedAt)}
											<span class="chevron" class:open={draftOpen} aria-hidden="true">›</span></button
										>
										{#if draftOpen}
											<pre class="draft-view" bind:this={draftEl} onscroll={onDraftScroll}>{draft.name ===
												null
													? draft.text.slice(-20000)
													: draftBody(draft.text)}</pre>
										{/if}
									{:else if !cardPending && !stream.autoContinueSecs && !stream.tools.some((tool) => tool.ok === undefined) && nowMs - stream.lastEventAt > SILENCE_SECS * 1000}
										<!-- The same line as the draft's: spinner, label and
										     clock in place, so waiting turns into thinking
										     without a second look (user ask 2026-12-19). -->
										<p class="draft-wait">
											<span class="spin" aria-hidden="true"></span>
											{t('chat.draft.wait')} · {elapsedLabel(stream.lastEventAt)}
										</p>
									{:else if stream.segments.length === 0 || stream.segments[stream.segments.length - 1].kind === 'prose'}
										<p class="seg-prose"><span class="cursor">▍</span></p>
									{/if}
								</div>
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
						<!-- Only over a real turn: a compaction is not cut short
						     for a message. -->
						{#if chat.activeStream?.mode === 'turn'}
							<button
								type="button"
								class="queued-now"
								title={t('chat.sendNowHint')}
								onclick={() => void chat.sendNow(qi)}>{t('chat.sendNow')}</button
							>
						{/if}
					</div>
				{/each}
			</div>
		{#if chat.activeStream !== null && !atBottom}
			<button
				class="jump-latest"
				style:bottom="{dockPad + 12}px"
				onclick={jumpToLatest}
				title={t('chat.jumpLatest')}
			>
				↓ {t('chat.jumpLatest')}
			</button>
		{/if}
		<!-- Cards that wait for the user sit on top of the list's lower end,
		     right above the composer: visible wherever the reader scrolled. The
		     list gets the same room at its end, so nothing stays covered. -->
		{#if chat.activeStream !== null && cardPending}
			{@const stream = chat.activeStream}
			<div class="pending-dock" bind:clientHeight={dockHeight}>
					{#if stream.approval}
						<!-- Approval (Phase 1f / 3a): the turn is parked in
						     Rust until one of these buttons answers. The command
						     card shows the EXACT argv + cwd — what is approved is
						     literally what runs; the write card (Phase 3a) shows
						     the target path inside the workspace. -->
						<div class="approval-card" bind:this={pendingCardEl}>
							<p class="approval-title">
								{t(
									stream.approval.class === 'write'
										? 'chat.approvalTitleWrite'
										: stream.approval.class === 'browse'
											? 'chat.approvalTitleBrowse'
											: stream.approval.class === 'tool'
												? 'chat.approvalTitleTool'
												: 'chat.approvalTitle'
								)}
							</p>
							{#if stream.approval.class === 'browse'}
								<div class="approval-argv">
									<span class="approval-arg">{stream.approval.target}</span>
								</div>
							{:else if stream.approval.class === 'tool'}
								<div class="approval-argv">
									<span class="approval-arg">{stream.approval.target}</span>
								</div>
								{#if stream.approval.argv[0]}
									<pre class="approval-input">{stream.approval.argv[0]}</pre>
								{/if}
							{:else if stream.approval.class === 'write'}
								<div class="approval-argv">
									<span class="approval-arg">{stream.approval.target}</span>
								</div>
								{#if stream.approval.sensitive}
									<p class="approval-note">{t('chat.approvalSensitiveNote')}</p>
								{/if}
								{#if stream.approval.diff?.text}
									<DiffText diff={stream.approval.diff} />
								{/if}
							{:else}
								<!-- One quoted line per argument: boundaries stay
							     visible even when an argument contains spaces,
							     so the card cannot read as a different command. -->
								<div class="approval-argv">
									<span class="approval-arg">{commandLine(stream.approval.argv)}</span>
								</div>
							{/if}
							{#if stream.approval.class === 'write' || stream.approval.class === 'command'}
								<p class="approval-cwd">{stream.approval.cwd}</p>
							{/if}
							<div class="approval-actions">
								<button
									class="approval-run"
									onclick={() => chat.resolveApproval('allow')}
									>{t(
										stream.approval.class === 'write'
											? 'chat.approvalWrite'
											: stream.approval.class === 'browse'
												? 'chat.approvalBrowse'
												: 'chat.approvalRun'
									)}</button
								>
								{#if stream.approval.always}
									<button onclick={() => chat.resolveApproval('always')}>
										{#if stream.approval.grantKind}
											{t(GRANT_LABELS[stream.approval.grantKind] ?? 'chat.approvalAlways').replace(
												'{host}',
												stream.approval.grantTarget ?? ''
											)}
										{:else}
										{t(
											stream.approval.class === 'write'
												? 'chat.approvalAlwaysWrite'
												: stream.approval.class === 'tool'
													? 'chat.approvalAlwaysTool'
													: stream.approval.forFolder
													? 'chat.approvalAlwaysCommands'
													: 'chat.approvalAlways'
										)}
										{/if}
									</button>
								{/if}
								<button class="approval-deny" onclick={deny}>{t('chat.approvalDeny')}</button>
								<input
									class="approval-why"
									bind:value={denyWhy}
									placeholder={t('chat.approvalWhy')}
									aria-label={t('chat.approvalWhy')}
									maxlength="500"
									onkeydown={(e) => {
										if (e.key === 'Enter' && denyWhy.trim() !== '') deny();
									}}
								/>
							</div>
						</div>
					{/if}
					{#if stream.question}
						{@const question = stream.question}
						<!-- Decision question (ask_user): the turn is parked in
						     Rust until one of these answers; the options are
						     buttons and "Other…" opens a free-text line. -->
						<div class="question-card" bind:this={pendingCardEl}>
							<div class="question-head">
								<span class="question-title">{question.title ?? t('chat.questionTitle')}</span>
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
			</div>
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
								<button
									type="button"
									class="attach-open"
									onclick={() => (zoomed = `data:${a.mime};base64,${a.data ?? a.thumb}`)}
								>
									<img class="attach-thumb" src="data:{a.mime};base64,{a.thumb ?? a.data}" alt={a.name} />
								</button>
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
					placeholder={suggestion ?? t('chat.placeholderShort')}
					class:suggested={suggestion !== null}
					title={t('chat.placeholder')}
					bind:value={input}
					onkeydown={onKeydown}
					onpaste={onPaste}
					aria-label={t('chat.placeholder')}
					bind:this={taEl}
				></textarea>
				{#if suggestion !== null}
					<button
						type="button"
						class="accept"
						title={t('chat.acceptSuggestion')}
						aria-label={`${t('chat.acceptSuggestion')}: ${suggestion}`}
						onclick={acceptSuggestion}>Tab</button
					>
				{/if}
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
				<div class="rules-wrap" bind:this={attachWrap}>
					<button
						type="button"
						class="rules-chip plus"
						onclick={() => (showAttachMenu = !showAttachMenu)}
						title={t('chat.attach')}
						aria-label={t('chat.attach')}
						aria-expanded={showAttachMenu}>+</button
					>
					{#if showAttachMenu}
						<div class="rules-menu tight" role="menu">
							<button
								type="button"
								class="menu-item"
								onclick={() => {
									showAttachMenu = false;
									void pickFiles();
								}}>{t('chat.attachFiles')}</button
							>
							<button
								type="button"
								class="menu-item"
								onclick={() => {
									showAttachMenu = false;
									void pickClipboardImage();
								}}>{t('chat.attachScreenshot')}</button
							>
						</div>
					{/if}
				</div>
				<!-- What the model may do in this chat; the title names what is on. -->
				<div class="rules-wrap" bind:this={rightsWrap}>
					<button
						class="rules-chip"
						class:warn={(settings.commandTools && chat.autoApproveOn) || rulesTrouble}
						class:plan={chat.planModeOn}
						title={rightsOn.join(' · ')}
						onclick={() => (showRightsMenu = !showRightsMenu)}
					>
						{t('chat.rights')} <span class="caret" aria-hidden="true">▾</span>
					</button>
					{#if showRightsMenu}
						<div class="rules-menu" role="menu">
						<!-- Plan mode: the turn looks and asks, and answers with a
						     plan. Above the rest, because it narrows all of it. -->
						<label class="rules-toggle">
							<input
								type="checkbox"
								checked={chat.planModeOn}
								onchange={(e) => chat.setPlanMode(e.currentTarget.checked)}
							/>
							{t('chat.planMode')}
						</label>
						<!-- Web tools (Phase 1d): per-conversation toggle, default on.
						     Hidden when the global Settings opt-out is active — the
						     conversation toggle can only narrow, never re-enable. -->
						{#if settings.webTools}
							<label class="rules-toggle" title={t('chat.webToolsHint')}>
								<input
									type="checkbox"
									checked={chat.webToolsOn}
									onchange={(e) => chat.setWebTools(e.currentTarget.checked)}
								/>
								{t('chat.webTools')}
							</label>
						{/if}
						<!-- Folder write grant: set by the write card's "always" or here. -->
						{#if chat.activeWorkspace}
							<label
								class="rules-toggle"
								title={t('chat.writeAccessHint').replace('{dir}', chat.activeWorkspace)}
							>
								<input
									type="checkbox"
									checked={chat.writeAccess}
									onchange={async (e) => {
										const box = e.currentTarget;
										await chat.setWriteAccess(box.checked);
										box.checked = chat.writeAccess;
									}}
								/>
								{t('chat.writeAccess')}
							</label>
						{/if}
						<!-- Command tools (Phase 1f): per-conversation toggle, default on.
						     The global Settings opt-out still wins; every command waits
						     for the approval card regardless of this toggle. Shown with
						     OR without a workspace (cwd falls back to the home dir). -->
						{#if settings.commandTools}
							<label class="rules-toggle" title={t('chat.commandToolsHint')}>
								<input
									type="checkbox"
									checked={chat.execToolsOn}
									onchange={(e) => chat.setExecTools(e.currentTarget.checked)}
								/>
								{t('chat.commandTools')}
							</label>
							{#if chat.activeWorkspace}
								<label
									class="rules-toggle"
									title={t('chat.commandAccessHint').replace('{dir}', chat.activeWorkspace)}
								>
									<input
										type="checkbox"
										checked={chat.commandAccess}
										onchange={async (e) => {
											const box = e.currentTarget;
											await chat.setCommandAccess(box.checked);
											box.checked = chat.commandAccess;
										}}
									/>
									{t('chat.commandAccess')}
								</label>
							{/if}
							<!-- Command mode: per-conversation, guarded by default.
							     Manual lets the guard decide (safe reads and granted
							     project work run, the rest ask); auto runs everything
							     the floor let through without a card. Only meaningful
							     with command tools on, so it hides with them. -->
							<div class="rules-select" title={t('chat.commandModeHint')}>
								<label for="command-mode">{t('chat.commandMode')}</label>
								<select
									id="command-mode"
									value={chat.commandAutoOn ? 'auto' : chat.commandConfinedOn ? 'confined' : 'manual'}
									onchange={(e) =>
										chat.setCommandMode(e.currentTarget.value as 'manual' | 'auto' | 'confined')
									}
								>
									<option value="manual">{t('chat.commandMode.manual')}</option>
									<option value="auto">{t('chat.commandMode.auto')}</option>
									<!-- Only where the operating system can hold a command
									     to it. -->
									{#if confineAvailable}
										<option value="confined">{t('chat.commandMode.confined')}</option>
									{/if}
								</select>
							</div>
							<!-- A lasting mark on the project folder, so it is the
							     user's click and a confirm, never a default. -->
							{#if confineAvailable && chat.commandConfinedOn && ui.workspacePath}
								<label class="rules-toggle">
									<input
										type="checkbox"
										checked={confineProject}
										disabled={confineProjectBusy}
										onchange={(e) => {
											const box = e.currentTarget;
											void setConfineProject(box.checked).then(() => (box.checked = confineProject));
										}}
									/>
									{t('chat.confineProject')}
								</label>
							{/if}
							<!-- Approval mode: per-conversation opt-in that skips the
							     write approval cards. Only meaningful with command
							     tools on, so it hides with them. -->
							<label class="rules-toggle" title={t('chat.autoApproveHint')}>
								<input
									type="checkbox"
									checked={chat.autoApproveOn}
									onchange={(e) => chat.setAutoApprove(e.currentTarget.checked)}
								/>
								{t('chat.autoApprove')}
							</label>
						{/if}
						<!-- Which rules feed the system section. Toggling a scope flips
						     `rules.enabled`, which re-runs the refresh $effect above. -->
						{#if chat.activeProvider}
							<p class="menu-head">{t('chat.rules')}</p>
							{#if rules.reportFailed}
								<p class="rules-warn">⚠ {t('chat.rules.stale')}</p>
							{/if}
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
						{/if}
						</div>
					{/if}
				</div>
				{#if chat.providers.length}
					<span
						class="reach {reach.state}"
						role="img"
						aria-label={t(`chat.reach.${reach.state}`)}
						title={reach.state === 'down'
							? `${t('chat.reach.down')}: ${reach.detail}`
							: t(`chat.reach.${reach.state}`)}
					></span>
					<span class="select-wrap status-select">
						<select
							aria-label={t('chat.model')}
							value={JSON.stringify([chat.activeProvider?.id ?? '', chat.activeModel ?? ''])}
							onchange={(e) => pickModel(e.currentTarget.value)}
							onpointerdown={() => void reach.check()}
							onfocus={() => void reach.check()}
						>
							{#each modelChoices as p (p.id)}
								{@const off = reach.of(p.id) === 'down'}
								<optgroup label={off ? `${p.name} — ${t('chat.reach.off')}` : p.name}>
									{#each p.models as m (m)}
										<option
											value={JSON.stringify([p.id, m])}
											disabled={!pickable(
												reach.of(p.id),
												p.id === chat.activeProvider?.id && m === (chat.activeModel ?? '')
											)}>{m || p.name}</option
										>
									{/each}
								</optgroup>
							{/each}
						</select>
					</span>
				{/if}
				<span class="spacer"></span>
				{#if chat.activeProvider}
					<span class="context" class:compact={contextWarning !== null} title={contextTitle}>
						{#if contextWarning}⚠{/if}
						{contextPercent === null
							? t('chat.status.windowUnknown')
							: t('chat.context').replace('{n}', String(contextPercent))}
					</span>
				{/if}
				{#if chat.queuedCount > 0}
					<!-- Messages sent while a turn runs: they go out in order once
					     it ends (Stop discards them). -->
					<span class="queued-badge" title={t('chat.queuedTitle')}>
						{chat.queuedCount}
					</span>
				{/if}
				<!-- Stop covers BOTH send phases (busy = the pre-stream claim plus
				     the running stream): a hung status IPC would otherwise leave
				     the composer with no cancel affordance. Text typed while
				     busy brings Send back: it queues and flushes at turn end. -->
				{#if chat.busy}
					<button
						class="icon round solid"
						onclick={() => void chat.stop()}
						title={t('chat.stop')}
						aria-label={t('chat.stop')}
					>
						<svg viewBox="0 0 24 24" width="12" height="12" aria-hidden="true">
							<rect x="2" y="2" width="20" height="20" rx="4" fill="currentColor" />
						</svg>
					</button>
				{/if}
				{#if !chat.busy || input.trim() || pending.length > 0}
					<button
						class="icon round solid"
						onclick={send}
						disabled={!input.trim() && pending.length === 0}
						title={chat.busy ? t('chat.queueSend') : t('chat.send')}
						aria-label={t('chat.send')}
					>
						<svg viewBox="0 0 24 24" width="17" height="17" aria-hidden="true">
							<path
								d="M12 19V5M6 11l6-6 6 6"
								fill="none"
								stroke="currentColor"
								stroke-width="2.2"
								stroke-linecap="round"
								stroke-linejoin="round"
							/>
						</svg>
					</button>
				{/if}
			</div>
		</footer>

		<!-- Below the box: running agents and errors, in a row of fixed height. -->
		<div class="status">
			<!-- Follow-view entry (Phase 3b): live agent tasks; waiting
			     beats running in the label. Click opens the detail tree. -->
			{#if otherAgents.length > 0}
				<button
					class="agent-segment"
					class:waiting={agents.waiting.length > 0}
					title={t(cardPending ? 'agents.jumpHint' : 'agents.openHint')}
					onclick={openAgentStatus}
				>
					{#if agents.waiting.length > 0}
						{agents.waiting.length} {t('agents.waiting')}
					{:else}
						{otherAgents.length} {t('agents.running')} — {otherAgents[0].label}
					{/if}
				</button>
			{/if}
			<span class="spacer"></span>
			{#if chat.error}<span class="error" title={chat.error}>{chat.error}</span>{/if}
		</div>
	{/if}
</div>

{#if showProviders}
	<ProviderManager onclose={() => (showProviders = false)} />
{/if}

{#if zoomed !== null}
	<button type="button" class="zoom" aria-label={t('chat.closeImage')} onclick={() => (zoomed = null)}>
		<img src={zoomed} alt="" />
	</button>
{/if}

<style>
	.chat {
		display: flex;
		flex-direction: column;
		height: 100%;
		min-height: 0;
		/* Anchors the checkpoints popover. */
		position: relative;
		/* Transcript, cards and composer share one centered column. */
		--column: max(24px, calc((100% - 860px) / 2));
	}
	.bar {
		display: flex;
		align-items: center;
		gap: 4px;
		height: 46px;
		flex: none;
		padding: 0 14px;
		border-bottom: 1px solid var(--border);
	}
	.bar.floating {
		position: absolute;
		top: 6px;
		right: 22px;
		z-index: 5;
		height: auto;
		padding: 0;
		border-bottom: none;
		background: var(--bg-main);
		border-radius: 6px;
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
		width: 580px;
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
	button.solid {
		width: 34px;
		height: 34px;
		border: none;
		background: var(--fg);
		color: var(--bg-main);
	}
	button.solid:hover:not(:disabled) {
		background: color-mix(in srgb, var(--fg) 80%, var(--bg-main));
	}
	button.solid:disabled {
		opacity: 0.25;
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
		padding: 32px var(--column) 28px;
		display: flex;
		flex-direction: column;
		gap: 16px;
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
		flex: none;
		min-width: 0;
	}
	.msg .body > .tool-live {
		margin-bottom: 14px;
	}
	.msg.user {
		align-self: flex-end;
		max-width: 75%;
		margin: 12px 0 8px;
	}
	.msg .role {
		display: flex;
		gap: 8px;
		margin-bottom: 4px;
	}
	.msg .role .who {
		font-size: 11px;
		color: var(--fg-muted);
	}
	.msg .role .no-tools {
		font-size: 11px;
		color: var(--fg-warning, #b26a00);
	}
	.msg .body {
		font-size: calc(15px * var(--chat-scale, 1));
		line-height: 1.65;
		overflow-wrap: anywhere;
		min-width: 0;
	}
	.msg.user .body {
		border-radius: 18px;
		padding: 10px 16px;
		background: color-mix(in srgb, var(--accent) 5%, var(--bg-panel));
	}
	/* The settled final report sits in its own bubble again (user ask
	   2026-12-13: the flat full-width answer lost the container that made
	   "this is the report" visible at a glance). Streaming narration stays
	   flat outside; only the settled report bubbles. */
	.msg.assistant .body {
		background: var(--bg-panel);
		border: 1px solid var(--border);
		border-radius: 16px;
		padding: 12px 16px;
	}
	/* Settings > General > "Answer in a frame" off: the report reads as
	   plain text like the narration around it. */
	.chat.unframed .msg.assistant .body {
		background: none;
		border: none;
		border-radius: 0;
		padding: 0;
	}
	/* The Strato pilcrow in front of headings without the model's own
	   emoji; the span is inserted by the markdown renderer. Masked so the
	   mark takes the accent color and scales with the heading. The mask is
	   an inline copy of heading.svg with an explicit black stroke: inside a
	   mask context `currentColor` resolves to nothing in some engines (the
	   mark vanished there entirely), and the fatter stroke keeps the glyph
	   readable at 0.8em instead of a hairline. */
	:global(.hd-mark) {
		display: inline-block;
		width: 0.8em;
		height: 0.8em;
		margin-right: 0.45em;
		vertical-align: -0.05em;
		background: var(--accent);
		mask: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='%23000' stroke-width='2.5' stroke-linecap='round' stroke-linejoin='round'%3E%3Cpath d='M15.5 20V4H13a3.75 3.75 0 0 0 0 7.5h2.5'/%3E%3C/svg%3E") center / contain no-repeat;
		-webkit-mask: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='%23000' stroke-width='2.5' stroke-linecap='round' stroke-linejoin='round'%3E%3Cpath d='M15.5 20V4H13a3.75 3.75 0 0 0 0 7.5h2.5'/%3E%3C/svg%3E") center / contain no-repeat;
	}
	.plain {
		white-space: pre-wrap;
	}
	.body :global(> :first-child) {
		margin-top: 0 !important;
	}
	.body :global(> :last-child) {
		margin-bottom: 0 !important;
	}
	.body :global(:is(p, ul, ol, pre, blockquote, table)),
	.seg-prose :global(:is(p, ul, ol, pre, blockquote, table)) {
		margin: 0 0 14px;
	}
	.body :global(:is(ul, ol)),
	.seg-prose :global(:is(ul, ol)) {
		padding-left: 24px;
	}
	.body :global(li),
	.seg-prose :global(li) {
		margin: 3px 0;
	}
	.body :global(:is(h1, h2, h3, h4)),
	.seg-prose :global(:is(h1, h2, h3, h4)) {
		margin: 22px 0 8px;
		font-size: calc(16px * var(--chat-scale, 1));
		font-weight: 600;
		line-height: 1.4;
	}
	.body :global(:is(h1, h2)),
	.seg-prose :global(:is(h1, h2)) {
		font-size: calc(17px * var(--chat-scale, 1));
	}
	.body :global(hr),
	.seg-prose :global(hr) {
		height: 1px;
		margin: 20px 0;
		border: none;
		background: var(--border);
	}
	.body :global(blockquote),
	.seg-prose :global(blockquote) {
		padding-left: 14px;
		border-left: 3px solid var(--border);
		color: var(--fg-muted);
	}
	.body :global(table),
	.seg-prose :global(table) {
		border-collapse: collapse;
		font-size: calc(14px * var(--chat-scale, 1));
	}
	.body :global(:is(th, td)),
	.seg-prose :global(:is(th, td)) {
		padding: 6px 12px 6px 0;
		border-bottom: 1px solid var(--border);
		text-align: left;
	}
	.body :global(pre),
	.seg-prose :global(pre) {
		background: var(--bg-panel);
		border-radius: 10px;
		padding: 12px 16px;
		overflow-x: auto;
	}
	.body :global(.code-block),
	.seg-prose :global(.code-block) {
		position: relative;
		margin: 0 0 14px;
	}
	.body :global(.code-block pre),
	.seg-prose :global(.code-block pre) {
		margin: 0;
	}
	.body :global(.code-copy),
	.seg-prose :global(.code-copy) {
		position: absolute;
		top: 6px;
		right: 6px;
		height: 24px;
		padding: 0 8px;
		font-size: 12px;
		opacity: 0;
	}
	.body :global(.code-run),
	.seg-prose :global(.code-run) {
		position: absolute;
		top: 6px;
		right: 96px;
		height: 24px;
		padding: 0 8px;
		font-size: 12px;
		opacity: 0;
	}
	.body :global(.code-block:hover .code-run),
	.body :global(.code-run:focus-visible),
	.seg-prose :global(.code-block:hover .code-run),
	.seg-prose :global(.code-run:focus-visible) {
		opacity: 1;
	}
	.body :global(.code-block:hover .code-copy),
	.body :global(.code-copy:focus-visible),
	.seg-prose :global(.code-block:hover .code-copy),
	.seg-prose :global(.code-copy:focus-visible) {
		opacity: 1;
	}
	.messages :global(:is(.tok-keyword, .tok-meta, .tok-operatorKeyword)) {
		color: var(--code-keyword);
	}
	.messages :global(:is(.tok-string, .tok-string2)) {
		color: var(--code-string);
	}
	.messages :global(.tok-comment) {
		color: var(--code-comment);
	}
	.messages :global(:is(.tok-number, .tok-atom, .tok-bool, .tok-literal)) {
		color: var(--code-value);
	}
	.messages :global(:is(.tok-definition, .tok-labelName, .tok-heading)) {
		color: var(--code-name);
	}
	.messages :global(:is(.tok-typeName, .tok-className, .tok-namespace, .tok-propertyName)) {
		color: var(--code-type);
	}
	.approval-input {
		max-height: 160px;
		margin: 0;
		padding: 6px 10px;
		overflow: auto;
		border: 1px solid var(--border);
		border-radius: 8px;
		font-family: Consolas, monospace;
		font-size: 12px;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
	}
	.changes-line {
		display: flex;
		align-items: center;
		gap: 8px;
		margin: 2px 0;
		padding: 2px 12px;
		border: none;
		border-radius: 8px;
		background: none;
		color: var(--fg-muted);
		font: inherit;
		font-size: 12px;
		text-align: left;
		cursor: pointer;
	}
	.changes-line:hover {
		background: var(--bg-hover);
		color: var(--fg);
	}
	.change-added {
		color: var(--fg-success);
	}
	.change-removed {
		color: var(--fg-error);
	}
	.body :global(code),
	.seg-prose :global(code) {
		font-family: Consolas, monospace;
		font-size: calc(13px * var(--chat-scale, 1));
	}
	.body :global(:not(pre) > code),
	.seg-prose :global(:not(pre) > code) {
		padding: 1px 5px;
		border-radius: 5px;
		background: var(--bg-panel);
	}
	.body :global(code.file-ref),
	.seg-prose :global(code.file-ref) {
		cursor: pointer;
		text-decoration: underline;
		text-decoration-color: var(--border);
		text-underline-offset: 3px;
	}
	.body :global(code.file-ref:hover),
	.seg-prose :global(code.file-ref:hover) {
		color: var(--accent);
		text-decoration-color: var(--accent);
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
		margin-top: -8px;
		padding: 6px 0;
		border: 1px solid var(--border);
		border-radius: 10px;
		font-size: 13px;
	}
	/* Live tool column (user ask 2026-12-10): the plain-text live line sits
	   OUTSIDE the bubble; .stream-col keeps line, expanded log and bubble in
	   one narrow column. */
	.stream-col {
		display: flex;
		flex-direction: column;
		gap: 16px;
		min-width: 0;
	}
	.tool-live {
		display: flex;
		gap: 8px;
		align-items: center;
		align-self: flex-start;
		max-width: 100%;
		font-size: 14px;
		color: var(--fg-muted);
		cursor: pointer;
	}
	.tool-live:hover {
		color: var(--fg);
	}
	/* While the turn runs: one line of fixed height and width, the count
	   never wraps, the mark at the end keeps its place. */
	.tool-live.steady {
		align-self: stretch;
		height: 21px;
	}
	.tool-live.steady .tool-arg {
		flex: 1;
	}
	.tool-live.steady :is(.tool-ok, .tool-fail:not(.steps-failed), .spin) {
		flex: none;
		width: 13px;
		text-align: center;
	}
	.steps-label,
	.steps-failed {
		flex: none;
		white-space: nowrap;
	}
	/* The model's step list: fixed row height and mark size, so a step
	   changing state moves nothing. */
	.plan-box {
		margin: 8px 0;
		padding: 6px 12px;
		border: 1px solid var(--border);
		border-radius: 8px;
	}
	.plan-row {
		display: flex;
		align-items: center;
		gap: 10px;
		height: 24px;
		font-size: 13px;
		color: var(--fg-muted);
	}
	.plan-row.running {
		color: var(--fg);
	}
	.plan-mark {
		flex: none;
		box-sizing: border-box;
		width: 14px;
		height: 14px;
		border-radius: 50%;
	}
	.plan-mark.pending {
		border: 1.5px dashed var(--fg-muted);
	}
	.plan-mark.running {
		border: 2px solid var(--border);
		border-top-color: var(--accent);
		animation: spin 1s linear infinite;
	}
	.plan-text {
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	/* Live status line: what the model is producing before it is visible. */
	.live-slot {
		/* One line of the 14px status text, kept between rounds so the
		   line appearing and vanishing does not reflow the transcript. */
		min-height: 21px;
	}
	.draft-line,
	.draft-wait {
		display: flex;
		align-items: center;
		gap: 10px;
		height: auto;
		margin: 0;
		padding: 0;
		border: none;
		background: none;
		font: inherit;
		font-size: 14px;
		font-variant-numeric: tabular-nums;
		text-align: left;
		color: var(--fg-muted);
	}
	.draft-line {
		cursor: pointer;
	}
	.draft-line:hover {
		color: var(--fg);
	}
	.draft-view {
		max-height: 260px;
		margin: 2px 0 6px;
		padding: 8px;
		overflow: auto;
		border: 1px solid var(--border);
		border-radius: 6px;
		background: var(--bg-main);
		font-family: monospace;
		font-size: 11px;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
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
	.queued-now {
		margin-left: 6px;
		padding: 1px 8px;
		border: 1px solid var(--border);
		border-radius: 999px;
		font-size: 10px;
		color: var(--fg);
		background: none;
		white-space: nowrap;
		cursor: pointer;
	}
	.queued-now:hover {
		border-color: var(--accent);
	}
	.tool-line {
		display: flex;
		gap: 12px;
		align-items: baseline;
		padding: 4px 14px;
	}
	/* Live bubble segments: prose blocks get air between them so a running
	   turn reads in order instead of as one paragraph. */
	.seg-prose {
		margin: 0;
	}
	.seg-prose :global(> :first-child) {
		margin-top: 0 !important;
	}
	.seg-prose :global(> :last-child) {
		margin-bottom: 0 !important;
	}
	.seg-qa {
		padding: 10px 16px;
		border: 1px solid var(--border);
		border-radius: 12px;
		font-size: 15px;
		line-height: 1.5;
		overflow-wrap: anywhere;
	}
	.seg-qa p {
		margin: 0;
		white-space: pre-wrap;
	}
	.qa-question {
		font-size: 14px;
		color: var(--fg-muted);
	}
	.qa-answer {
		font-weight: 600;
	}
	.tool-log.open .tool-name {
		width: 86px;
		overflow: hidden;
		text-overflow: ellipsis;
		color: var(--fg-muted);
	}
	.chevron {
		flex: none;
		transition: transform 0.15s;
	}
	.chevron.open {
		transform: rotate(90deg);
	}
	.spin {
		display: inline-block;
		flex: none;
		width: 13px;
		height: 13px;
		border: 2px solid var(--border);
		border-top-color: var(--accent);
		border-radius: 50%;
		animation: spin 1s linear infinite;
	}
	@keyframes spin {
		to {
			transform: rotate(1turn);
		}
	}
	.tool-log.open .tool-arg {
		flex: 1;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
	}
	.tool-detail {
		padding: 0 14px 4px 112px;
		font-size: 12px;
		color: var(--fg-muted);
		overflow-wrap: anywhere;
	}
	.resume {
		margin: 0;
	}
	.pending-dock {
		position: absolute;
		left: 0;
		right: 0;
		bottom: 6px;
		z-index: 5;
		max-height: 75%;
		overflow-y: auto;
		margin-inline: var(--column);
		border-radius: 12px;
		background: var(--bg-panel);
		box-shadow: 0 6px 18px rgba(0, 0, 0, 0.25);
	}
	.pending-dock > :global(div) {
		margin: 0;
	}
	/* Flat feedback lines carry the bubble's typography (user report
	   2026-12-11): outside the bubble they would fall back to the 16 px
	   default and read as a different, default font. */
	.seg-prose,
	.seg-user {
		font-size: 15px;
		line-height: 1.65;
		overflow-wrap: anywhere;
	}
	/* Mid-turn user lines: flat transcript lines, not bubbles. */
	.seg-user {
		align-self: flex-end;
		max-width: 75%;
		padding: 10px 16px;
		border-radius: 18px;
		background: color-mix(in srgb, var(--accent) 5%, var(--bg-panel));
	}
	.seg-user .plain {
		color: var(--fg);
	}
	.queued-line {
		margin: 0;
	}
	.tool-name {
		flex: none;
	}
	.tool-arg {
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-family: Consolas, monospace;
		font-size: 13px;
		color: var(--fg);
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
	.regenerate button {
		display: inline-flex;
		align-items: center;
		gap: 6px;
		padding: 2px 8px;
		font-size: 12px;
		color: var(--fg-muted);
		background: none;
		border: 1px solid transparent;
		border-radius: 6px;
		cursor: pointer;
	}
	/* Beside the bubble, out of the flow: showing it moves nothing. */
	.msg.user {
		position: relative;
	}
	.edit-msg {
		position: absolute;
		right: 100%;
		top: 8px;
		margin-right: 6px;
		padding: 2px 8px;
		font-size: 12px;
		white-space: nowrap;
		color: var(--fg-muted);
		background: none;
		border: 1px solid transparent;
		border-radius: 6px;
		cursor: pointer;
		opacity: 0;
	}
	.msg.user:hover .edit-msg,
	.edit-msg:focus-visible {
		opacity: 1;
	}
	.edit-msg:hover {
		color: var(--fg);
		border-color: var(--border);
	}
	.edit-text {
		display: block;
		width: min(560px, 60vw);
		resize: vertical;
		font: inherit;
		color: inherit;
		background: var(--bg);
		border: 1px solid var(--border);
		border-radius: 8px;
		padding: 6px 8px;
	}
	.edit-actions {
		display: flex;
		justify-content: flex-end;
		gap: 8px;
		margin-top: 8px;
	}
	.regenerate button:hover {
		color: var(--fg);
		border-color: var(--border);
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
	.approval-note {
		margin: 4px 0 0;
		font-size: 11px;
		color: var(--fg-muted);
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
	.approval-why {
		flex: 1;
		min-width: 0;
		height: 26px;
		padding: 0 8px;
		font-size: 12px;
	}
	.approval-deny {
		color: var(--fg-error);
	}
	.failed {
		display: flex;
		align-items: center;
		gap: 12px;
		margin: 12px 0 0;
		font-size: 13px;
		color: var(--fg-error);
	}
	.failed.muted {
		color: var(--fg-muted);
	}
	.failed::before,
	.failed::after {
		content: '';
		flex: 1 0 24px;
		height: 1px;
		background: var(--border);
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
		flex: none;
		display: flex;
		flex-direction: column;
		margin-inline: var(--column);
		border: 1px solid color-mix(in srgb, var(--border) 85%, var(--fg));
		border-radius: 18px;
		background: var(--bg-main);
		box-shadow: 0 2px 10px rgba(0, 0, 0, 0.05);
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
	.attach-open {
		display: flex;
		flex: none;
		padding: 0;
		border: 0;
		background: none;
		cursor: zoom-in;
	}
	/* The opened picture: over the whole window, a click anywhere closes. */
	.zoom {
		position: fixed;
		inset: 0;
		z-index: 1000;
		display: flex;
		align-items: center;
		justify-content: center;
		padding: 32px;
		border: 0;
		background: color-mix(in srgb, #000 78%, transparent);
		cursor: zoom-out;
	}
	.zoom img {
		max-width: 100%;
		max-height: 100%;
		object-fit: contain;
		border-radius: 6px;
	}
	/* The reading look (a setting): a narrower column in the middle, a
	   slightly larger text and more air between paragraphs and list items. */
	.messages.reading {
		padding-inline: max(var(--column), calc((100% - 820px) / 2));
		font-family: 'Segoe UI Variable Text', 'Segoe UI', system-ui, sans-serif;
	}
	.messages.reading .body {
		font-size: calc(16px * var(--chat-scale, 1));
		line-height: 1.55;
	}
	.messages.reading :is(.body, .seg-prose) :global(:is(p, ul, ol, pre, blockquote, table)) {
		margin-bottom: 16px;
	}
	.messages.reading :is(.body, .seg-prose) :global(:is(ul, ol)) {
		padding-left: 30px;
	}
	.messages.reading :is(.body, .seg-prose) :global(li) {
		margin: 8px 0;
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
	.replies {
		display: flex;
		flex-wrap: wrap;
		gap: 6px;
		margin-top: 10px;
	}
	.replies button {
		height: 28px;
		padding: 0 12px;
		border: 1px solid var(--border);
		border-radius: 6px;
		background: transparent;
		color: var(--fg);
		font-size: 13px;
	}
	.replies button:hover {
		background: var(--bg-hover);
	}
	.accept {
		position: absolute;
		top: 14px;
		right: 14px;
		height: 22px;
		padding: 0 7px;
		border-radius: 5px;
		background: transparent;
		font-size: 11px;
		color: var(--fg-muted);
	}
	.composer textarea {
		width: 100%;
		resize: none;
		background: transparent;
		color: var(--fg);
		border: none;
		outline: none;
		padding: 14px 18px 4px;
		font-size: 15px;
		font-family: inherit;
		/* Fixed line box so the auto-grow maths (10-line cap) is exact, and
		   scrolling once the cap is reached. */
		line-height: 1.5;
		overflow-y: auto;
		min-height: 63px;
	}
	.composer textarea.suggested {
		padding-right: 64px;
	}
	.composer-bar {
		display: flex;
		align-items: center;
		gap: 4px;
		flex-wrap: wrap;
		padding: 2px 10px 10px;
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
		height: auto;
		padding: 0;
		border: none;
		background: none;
		color: inherit;
		font: inherit;
		cursor: pointer;
	}
	.agent-segment.waiting {
		color: var(--fg-warning);
	}
	.status {
		flex: none;
		display: flex;
		gap: 14px;
		align-items: center;
		height: 26px;
		margin-inline: var(--column);
		font-size: 12px;
		color: var(--fg-muted);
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
		max-width: 220px;
		border-radius: 8px;
		flex-shrink: 1;
	}
	.chat-tab.active {
		background: var(--bg-panel);
	}
	.tab-label {
		padding: 6px 10px;
		font-size: 13px;
		color: var(--fg-muted);
		cursor: pointer;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.chat-tab.active .tab-label {
		color: var(--fg);
		font-weight: 600;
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
	/* As wide as the chosen model, its arrow right behind it. */
	.status-select select {
		field-sizing: content;
		max-width: 280px;
		height: 32px;
		padding: 0 22px 0 10px;
		border: none;
		border-radius: 8px;
		background: transparent;
		font-size: 13px;
		color: var(--fg-muted);
		text-overflow: ellipsis;
		cursor: pointer;
	}
	.status-select::after {
		right: 9px;
		border-width: 4px 3.5px 0;
	}
	/* Whether the chosen model's server answers; grey until the first check. */
	.reach {
		flex: none;
		width: 8px;
		height: 8px;
		margin: 0 -4px 0 6px;
		border-radius: 50%;
		background: var(--fg-muted);
		opacity: 0.5;
	}
	.reach.ok {
		background: var(--fg-success);
		opacity: 1;
	}
	.reach.down {
		background: var(--fg-error);
		opacity: 1;
	}
	.status-select:hover select {
		background: var(--bg-hover);
		color: var(--fg);
	}
	/* Auto-compaction bubble: a model-written summary standing in for older
	   messages. Centered and muted so it reads as apparatus, not conversation. */
	.msg.compacted {
		align-self: stretch;
		max-width: none;
	}
	.msg.compacted .body {
		padding: 10px 16px;
		border: 1px dashed var(--border);
		border-radius: 12px;
		background: none;
		color: var(--fg-muted);
		font-size: 13px;
	}
	/* Superseded messages: replaced by the summary but kept fully visible.
	   Dimmed so the transcript reads as history the model no longer sees. */
	.msg.superseded {
		opacity: 0.55;
	}
	.compacting {
		color: var(--fg-muted);
		font-size: 11px;
		margin: 0 0 4px;
	}
	.error {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		color: var(--fg-error);
	}
	/* Rules chip + menu (Phase 1e). The menu opens upward from the strip so
	   it never covers the composer. */
	.rules-wrap {
		position: relative;
	}
	.rules-chip {
		height: 30px;
		padding: 0 10px;
		font-size: 13px;
		color: var(--fg-muted);
		background: transparent;
		border: none;
		border-radius: 8px;
		cursor: pointer;
	}
	.rules-chip:hover {
		background: var(--bg-hover);
		color: var(--fg);
	}
	.rules-chip.warn {
		color: var(--fg-warning, #b26a00);
	}
	.rules-chip.plan {
		color: var(--accent);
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
	.rules-chip.plus {
		width: 32px;
		padding: 0;
		font-size: 20px;
		font-weight: 300;
		line-height: 1;
	}
	.caret {
		font-size: 12px;
	}
	.rules-menu.tight {
		min-width: 190px;
		gap: 2px;
		padding: 6px;
	}
	.menu-head {
		margin: 2px 0 0;
		padding-top: 8px;
		border-top: 1px solid var(--border);
		font-size: 12px;
		color: var(--fg-muted);
	}
	.rules-menu.more {
		top: calc(100% + 6px);
		bottom: auto;
		left: auto;
		right: 0;
		min-width: 190px;
		gap: 2px;
		padding: 6px;
	}
	.menu-item {
		padding: 6px 10px;
		border: none;
		border-radius: 6px;
		background: transparent;
		font-size: 13px;
		text-align: left;
	}
	.menu-item:hover {
		background: var(--bg-hover);
	}
	.quiet {
		width: 30px;
		height: 30px;
		padding: 0;
		border: none;
		background: transparent;
		font-size: 17px;
		color: var(--fg-muted);
	}
	.context {
		margin-right: 8px;
		font-size: 13px;
		color: var(--fg-muted);
		white-space: nowrap;
	}
	.context.compact {
		color: var(--fg-warning, #b26a00);
	}
	.tab-name {
		width: 150px;
		height: 26px;
		padding: 0 8px;
		font-size: 13px;
	}
	.rules-toggle {
		display: flex;
		align-items: center;
		gap: 6px;
		font-size: 12px;
		cursor: pointer;
	}
	.rules-select {
		display: flex;
		align-items: center;
		gap: 6px;
		font-size: 12px;
	}
	.rules-select select {
		font-size: 12px;
		padding: 2px 4px;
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