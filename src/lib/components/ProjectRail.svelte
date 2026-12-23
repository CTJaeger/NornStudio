<script lang="ts">
/**
 * The projects page's summary rail: the open chat's recorded changes (with
 * the diffs and the undo) and the files it created, beside the workspace's
 * folders, the rules and memory docs that steer it and the access state that
 * guards it. The changes side follows the chat that is open: an all-projects
 * cumulative list kept showing the previous project's work after a switch and
 * never matched what the undo buttons take back (user report 2026-12-14);
 * the further sections complete the overview (user ask 2026-12-12). Every
 * section collapses on its own, remembered.
 */
import { untrack, type Snippet } from 'svelte';
import { t } from '../i18n';
import { chat, type ChatMsg, type Conversation } from '../stores/chat.svelte';
import { workspaces } from '../stores/workspaces.svelte';
import { rules } from '../stores/rules.svelte';
import { ui } from '../stores/ui.svelte';
import {
	commandAccessGet,
	listDir,
	machineAccessList,
	machineAccessRemove,
	memoryProjectMerge,
	rulesReport,
	writeAccessGet,
	type DirEntry,
	type RuleScopeReport
} from '../ipc';
import { sideFile } from '../stores/sidefile.svelte';
import { WORK_KINDS, workDuration, workStats, type WorkKind } from '../workstats';

interface PanelFile {
	path: string;
	fullPath: string;
	backup: number | null;
	/** The model created it: some write kept no version from before. */
	created: boolean;
	added: number;
	removed: number;
	undone: boolean;
	/** The turn of the newest recorded change: the undo takes that one back. */
	msg: ChatMsg;
}

/** The read-only facts about the open project: folders, rule sources,
 *  memory docs and the access state. Loaded together, one seq guard. */
interface RailDetail {
	root: string;
	dirs: DirEntry[];
	dirTruncated: boolean;
	scopes: RuleScopeReport[];
	/** The project keeps a memory doc. */
	memory: boolean;
	write: boolean;
	cmds: boolean;
	/** Machines the project allowed for good, as grant keys. */
	machines: string[];
	autoCount: number;
	sessionCount: number;
}

/** One chat's recorded changes, newest write first: a file appears once
 *  carrying the sums of all its writes in this chat (a per-conversation dedup
 *  map: the same fullPath twice in the list threw the page to the error page,
 *  user report 2026-12-13). */
function buildFiles(conv: Conversation): PanelFile[] {
	const files: PanelFile[] = [];
	const seen = new Map<string, PanelFile>();
	for (let i = conv.messages.length - 1; i >= 0; i--) {
		const msg = conv.messages[i];
		for (const { change } of msg.tools ?? []) {
			if (!change) continue;
			let file = seen.get(change.full_path);
			if (file === undefined) {
				file = {
					path: change.path,
					fullPath: change.full_path,
					backup: change.backup,
					created: false,
					added: 0,
					removed: 0,
					undone: change.undone === true,
					msg
				};
				seen.set(change.full_path, file);
				files.push(file);
			} else if (file.undone && change.undone !== true) {
				// The newer write was taken back, this older one still stands:
				// it is the one the row shows and the undo takes back next.
				file.backup = change.backup;
				file.undone = false;
				file.msg = msg;
			}
			// A write that was taken back changed nothing that is still there.
			if (change.undone === true) continue;
			// A file written twice: the newer write carries the backup the
			// undo restores, the older one still counts as its creation.
			file.created ||= change.backup === null;
			file.added += change.added;
			file.removed += change.removed;
		}
	}
	return files;
}

/** The chat the rail follows: the open conversation, null when none is open
 *  (welcome screen). The changes side is scoped to it, never to a project's
 *  whole history. */
const activeConv = $derived(chat.conversations.find((c) => c.id === chat.activeId) ?? null);
/** How long the model worked in the open chat, and on what. */
const work = $derived(activeConv === null ? null : workStats(activeConv.messages));
const WORK_LABELS: Record<WorkKind, string> = {
	files: 'rail.workFiles',
	commands: 'rail.workCommands',
	research: 'rail.workResearch',
	reading: 'rail.workReading',
	preview: 'rail.workPreview',
	other: 'rail.workOther'
};
const files = $derived(activeConv === null ? [] : buildFiles(activeConv));
const totalAdded = $derived(files.reduce((sum, f) => sum + f.added, 0));
const totalRemoved = $derived(files.reduce((sum, f) => sum + f.removed, 0));
const anyLive = $derived(activeConv !== null && chat.streams[activeConv.id] !== undefined);
const project = $derived(workspaces.project(ui.workspacePath));
/** The open chat's created files: the outputs section. */
const outputs = $derived(files.filter((f) => f.created));

/** The share of the list's changes that are additions, for the two-colour bar. */
function share(list: PanelFile[]): number {
	const added = list.reduce((sum, f) => sum + f.added, 0);
	const sum = added + list.reduce((s, f) => s + f.removed, 0);
	return sum === 0 ? 0 : Math.round((100 * added) / sum);
}

const SECTIONS_KEY = 'norn.rail.collapsed';

function readCollapsed(): Set<string> {
	try {
		const v: unknown = JSON.parse(localStorage.getItem(SECTIONS_KEY) ?? '[]');
		return new Set(Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []);
	} catch {
		return new Set();
	}
}
let collapsed = $state<Set<string>>(readCollapsed());

function toggleSection(id: string, on: boolean): void {
	const next = new Set(collapsed);
	if (on) next.add(id);
	else next.delete(id);
	collapsed = next;
	try {
		localStorage.setItem(SECTIONS_KEY, JSON.stringify([...next]));
	} catch {
		// Only the fold state is lost.
	}
}

let detail = $state<RailDetail | null>(null);
let detailSeq = 0;

/** Which sessions belong to the open project and whether any runs on auto:
 *  the reload trigger. Message writes leave it untouched, so a running turn
 *  does not hammer the loaders (only a real session change reloads). */
const sessionSig = $derived.by(() =>
	chat.conversations
		.filter((c) => c.workspace === ui.workspacePath)
		.map((c) => `${c.id}:${c.autoApprove === true ? 1 : 0}`)
		.join('|')
);

/** The open project's facts, loaded together; a project switch drops a late
 *  load of the old one (same latest-wins posture as the rules store). */
/** Counts finished turns: an approval given "for good" during a turn changes
 *  the access state the rail shows. */
let turnsEnded = $state(0);
let wasLive = false;
$effect(() => {
	const live = anyLive;
	if (wasLive && !live) untrack(() => turnsEnded++);
	wasLive = live;
});

$effect(() => {
	const root = ui.workspacePath;
	void sessionSig;
	void turnsEnded;
	const seq = ++detailSeq;
	if (root === null) {
		detail = null;
		return;
	}
	const sessions = untrack(() => chat.conversations.filter((c) => c.workspace === root));
	void loadDetail(root, seq, sessions);
});

async function loadDetail(
	root: string,
	seq: number,
	sessions: Conversation[]
): Promise<void> {
	const [dirs, rep, write, cmds, memory, machines] = await Promise.all([
		listDir(root).catch(() => null),
		rulesReport(root, null, rules.enabled).catch(() => null),
		writeAccessGet(root).catch(() => null),
		commandAccessGet(root).catch(() => null),
		memoryProjectMerge(
			root,
			sessions.map((c) => c.id)
		).catch(() => false),
		machineAccessList(root).catch(() => [])
	]);
	if (seq !== detailSeq) return;
	detail = {
		root,
		dirs: dirs?.entries.filter((e) => e.is_dir) ?? [],
		dirTruncated: dirs?.truncated ?? false,
		// The provider scope carries no project file; the section is about the
		// project's own steering.
		scopes: rep?.scopes.filter((s) => s.scope !== 'provider') ?? [],
		memory,
		write: write ?? false,
		cmds: cmds ?? false,
		machines,
		autoCount: sessions.filter((c) => c.autoApprove === true).length,
		sessionCount: sessions.length
	};
}

const MACHINE_LABELS: Record<string, string> = {
	ssh: 'rail.machineSsh',
	desktop: 'rail.machineDesktop',
	'own-network': 'rail.machineRead',
	'own-network-send': 'rail.machineSend'
};

function machineLabel(key: string): string {
	const cut = key.indexOf(':');
	const label = MACHINE_LABELS[key.slice(0, cut)];
	return label ? t(label).replace('{host}', key.slice(cut + 1)) : key;
}

async function forgetMachine(key: string): Promise<void> {
	const shown = detail;
	if (shown === null) return;
	try {
		await machineAccessRemove(shown.root, key);
		if (detail === shown) detail = { ...shown, machines: shown.machines.filter((m) => m !== key) };
	} catch (err) {
		ui.setStatus(String(err));
	}
}

async function undo(file: PanelFile): Promise<void> {
	await chat.undoChange(file.msg, file.fullPath);
	// The undo asks before it deletes a created file: a "no" keeps the tab.
	const undone = (file.msg.tools ?? []).some(
		(tool) => tool.change?.full_path === file.fullPath && tool.change.undone === true
	);
	if (undone) sideFile.close(file.fullPath);
}

</script>

{#snippet secHead(id: string, title: string, badge: Snippet, count: string, children: Snippet)}
	{@const open = !collapsed.has(id)}
	<button class="head" aria-expanded={open} onclick={() => toggleSection(id, open)}>
		<span class="chevron" class:open={open} aria-hidden="true">›</span>
		<span class="head-title">{title}</span>
		{@render badge()}
		{#if count}
			<span class="head-count">{count}</span>
		{/if}
	</button>
	{#if open}
		<div class="sec-body">{@render children()}</div>
	{/if}
{/snippet}

{#snippet none()}{/snippet}

{#snippet liveBadge()}
	{#if anyLive}
		<span class="live">{t('changes.live')}</span>
	{/if}
{/snippet}

{#snippet changesBody()}
	{#if activeConv === null}
		<p class="empty">{t('changes.noChat')}</p>
	{:else}
		<p class="chat-line" title={activeConv.title || t('chat.newChat')}>
			{activeConv.title || t('chat.newChat')}
		</p>
		{#if files.length === 0}
			<p class="empty">{t('changes.empty')}</p>
		{:else}
			<div class="bar" aria-hidden="true">
				<span class="bar-add" style:width="{share(files)}%"></span>
			</div>
			{#each files as file (file.fullPath)}
				{@const opened = sideFile.files.some((f) => f.fullPath === file.fullPath)}
				<div class="change" class:undone={file.undone}>
					<button
						class="change-file"
						title={file.fullPath}
						class:opened
						disabled={file.undone}
						onclick={() => void sideFile.open(file.path, file.fullPath, file.backup, file.msg)}
					>
						<span class="change-name">{file.path}</span>
						<span class="change-added">+{file.added}</span>
						<span class="change-removed">−{file.removed}</span>
					</button>
					{#if file.undone}
						<span class="change-undo">{t('chat.undone')}</span>
					{:else}
						<button
							class="change-undo"
							disabled={chat.busy}
							onclick={() => void undo(file)}>{t('chat.undo')}</button
						>
					{/if}
				</div>
			{/each}
		{/if}
	{/if}
{/snippet}

{#snippet outputsBody()}
	{#if outputs.length === 0}
		<p class="empty">{t('changes.empty')}</p>
	{:else}
		{#each outputs as file (file.fullPath)}
			<div class="plain" title={file.fullPath}>
				<span class="change-name">{file.path}</span>
				<span class="change-added">+{file.added}</span>
			</div>
		{/each}
	{/if}
{/snippet}

{#snippet workspaceBody()}
	{#if detail === null}
		<p class="empty">{t('rail.loading')}</p>
	{:else if detail.dirs.length === 0}
		<p class="empty">{t('rail.empty')}</p>
	{:else}
		{#each detail.dirs as dir (dir.path)}
			<div class="plain" title={dir.path}>
				<span class="change-name">{dir.name}</span>
			</div>
		{/each}
		{#if detail.dirTruncated}
			<p class="empty">{t('rail.more')}</p>
		{/if}
	{/if}
{/snippet}

{#snippet rulesMemoryBody()}
	{#if detail === null}
		<p class="empty">{t('rail.loading')}</p>
	{:else}
		<p class="sub">{t('rail.instructions')}</p>
		{#each detail.scopes as scope (scope.scope)}
			<div class="plain" title={scope.path ?? undefined}>
				<span class="change-name">
					{scope.scope === 'project' ? t('rail.scopeProject') : t('rail.scopeGlobal')}
				</span>
				{#if scope.error}
					<span class="state bad">{t('rail.failed')}</span>
				{:else}
					<span class="state">{scope.enabled ? t('rail.on') : t('rail.off')}</span>
				{/if}
			</div>
		{:else}
			<p class="empty">{t('rail.empty')}</p>
		{/each}
		<p class="sub">{t('rail.memory')}</p>
		{#if detail.memory}
			<div class="plain">
				<span class="change-name">{t('rail.projectMemory')}</span>
			</div>
		{:else}
			<p class="empty">{t('rail.noMemory')}</p>
		{/if}
	{/if}
{/snippet}

{#snippet accessBody()}
	{#if detail === null}
		<p class="empty">{t('rail.loading')}</p>
	{:else}
		<div class="plain">
			<span class="change-name">{t('rail.writes')}</span>
			<span class="state" class:good={detail.write}>
				{detail.write ? t('rail.free') : t('rail.asks')}
			</span>
		</div>
		<div class="plain">
			<span class="change-name">{t('rail.commands')}</span>
			<span class="state" class:good={detail.cmds}>
				{detail.cmds ? t('rail.free') : t('rail.asks')}
			</span>
		</div>
		{#each detail.machines as machine (machine)}
			<div class="plain">
				<span class="change-name" title={machine}>{machineLabel(machine)}</span>
				<span class="state good">{t('rail.free')}</span>
				<button class="change-undo" onclick={() => void forgetMachine(machine)}
					>{t('rail.forget')}</button
				>
			</div>
		{/each}
		<div class="plain">
			<span class="change-name">{t('rail.auto')}</span>
			<span class="state">
				{t('rail.autoCount')
					.replace('{n}', String(detail.autoCount))
					.replace('{m}', String(detail.sessionCount))}
			</span>
		</div>
	{/if}
{/snippet}

{#snippet workRow(label: string, ms: number | null, calls: number | null, failed: number)}
	<div class="plain">
		<span class="change-name">{label}</span>
		<!-- Fixed columns, only the failures in red: the label keeps its
		     room (user report 2026-12-19: "Dateien schre…"). -->
		<span class="state work-calls">
			{calls === null ? '' : t('rail.workCalls').replace('{n}', String(calls))}
		</span>
		<span class="state work-failed" class:bad={failed > 0}>
			{failed > 0 ? t('rail.workFailed').replace('{n}', String(failed)) : ''}
		</span>
		<span class="state work-time">{ms === null ? '–' : workDuration(ms)}</span>
	</div>
{/snippet}

{#snippet workBody()}
	{#if work === null}
		<p class="empty">{t('changes.noChat')}</p>
	{:else}
		{@const timed = work.measuredTurns > 0}
		{@render workRow(t('rail.workTotal'), timed ? work.totalMs : null, null, 0)}
		{@render workRow(t('rail.workThink'), timed ? work.thinkMs : null, null, 0)}
		{#each WORK_KINDS as kind (kind)}
			{@const row = work.kinds[kind]}
			{#if row.calls > 0}
				{@render workRow(t(WORK_LABELS[kind]), timed ? row.ms : null, row.calls, row.failed)}
			{/if}
		{/each}
		{#if work.waitMs > 0}
			{@render workRow(t('rail.workWait'), work.waitMs, null, 0)}
		{/if}
	{/if}
{/snippet}

<div class="rail">
	{#if project}
		<div class="proj">
			<span class="proj-name">{project.label}</span>
			<span class="proj-path" title={project.path}>{project.path}</span>
		</div>
	{/if}
	{@render secHead('changes', t('changes.title'), liveBadge, `+${totalAdded} −${totalRemoved}`, changesBody)}
	{@render secHead(
		'work',
		t('rail.work'),
		none,
		work !== null && work.measuredTurns > 0 ? workDuration(work.totalMs) : '',
		workBody
	)}
	{#if project}
		{@render secHead(
			'outputs',
			t('rail.outputs'),
			none,
			t('rail.newFiles').replace('{n}', String(outputs.length)),
			outputsBody
		)}
		{@render secHead(
			'workspace',
			t('rail.workspace'),
			none,
			detail === null ? '' : t('rail.folders').replace('{n}', String(detail.dirs.length)),
			workspaceBody
		)}
		{@render secHead(
			'rulesMemory',
			t('rail.rulesMemory'),
			none,
			detail === null
				? ''
				: String(detail.scopes.length + (detail.memory ? 1 : 0)),
			rulesMemoryBody
		)}
		{@render secHead('access', t('rail.access'), none, '', accessBody)}
	{:else}
		<p class="empty">{t('rail.noProject')}</p>
	{/if}
</div>

<style>
	.rail {
		height: 100%;
		overflow: auto;
		padding: 8px;
		font-size: 13px;
	}
	.proj {
		display: flex;
		flex-direction: column;
		gap: 1px;
		padding: 2px 6px 8px;
	}
	.proj-name {
		font-size: 13px;
		font-weight: 600;
	}
	.proj-path {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-size: 11px;
		color: var(--fg-muted);
	}
	.head {
		display: flex;
		align-items: center;
		gap: 6px;
		width: 100%;
		min-width: 0;
		height: 28px;
		padding: 0 6px;
		border: none;
		border-radius: 8px;
		background: transparent;
		color: var(--fg);
		font: inherit;
		text-align: left;
		cursor: pointer;
	}
	.head:hover {
		background: var(--bg-hover);
	}
	.head-title {
		font-size: 11px;
		font-weight: 600;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		color: var(--fg-muted);
	}
	.head-count {
		flex: none;
		margin-left: auto;
		font-size: 12px;
		color: var(--fg-muted);
	}
	.chevron {
		flex: none;
		color: var(--fg-muted);
		transition: transform 0.15s;
	}
	.chevron.open {
		transform: rotate(90deg);
	}
	.live {
		flex: none;
		padding: 1px 6px;
		border-radius: 6px;
		background: color-mix(in srgb, var(--accent) 18%, transparent);
		color: var(--accent);
		font-size: 10px;
		font-weight: 600;
		text-transform: uppercase;
		letter-spacing: 0.04em;
	}
	.sec-body {
		padding: 0 0 6px;
	}
	.empty {
		margin: 0;
		padding: 4px 6px;
		color: var(--fg-muted);
	}
	.sub {
		margin: 6px 6px 2px;
		font-size: 10px;
		font-weight: 600;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		color: var(--fg-muted);
	}
	.chat-line {
		margin: 2px 6px 4px;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-size: 12px;
		font-weight: 600;
		color: var(--fg-muted);
	}
	.bar {
		height: 3px;
		margin: 2px 6px 6px;
		border-radius: 2px;
		background: var(--fg-error);
		overflow: hidden;
	}
	.bar-add {
		display: block;
		height: 100%;
		border-radius: 2px;
		background: var(--fg-success);
	}
	.plain,
	.change,
	.change-file {
		display: flex;
		align-items: center;
		gap: 8px;
		min-width: 0;
	}
	.plain {
		padding: 0 6px;
		height: 22px;
	}
	.change-file {
		flex: 1;
		height: 24px;
		padding: 0;
		border: none;
		background: none;
		color: var(--fg);
		font: inherit;
		text-align: left;
		cursor: pointer;
	}
	.change-file:hover {
		color: var(--accent);
	}
	.change-name {
		flex: 1;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.change-added {
		color: var(--fg-success);
	}
	.change-removed {
		color: var(--fg-error);
	}
	.state {
		flex: none;
		font-size: 11px;
		color: var(--fg-muted);
	}
	.state.good {
		color: var(--fg-success);
	}
	.state.bad {
		color: var(--fg-error);
	}
	.work-calls,
	.work-failed,
	.work-time {
		text-align: right;
	}
	.work-calls {
		width: 34px;
	}
	.work-failed {
		width: 64px;
	}
	.work-time {
		width: 64px;
	}
	.change.undone .change-name {
		text-decoration: line-through;
		color: var(--fg-muted);
	}
	.change-undo {
		flex: none;
		padding: 0 6px;
		height: 22px;
		font-size: 11px;
		line-height: 20px;
		color: var(--fg-muted);
	}
	.change-undo:hover {
		color: var(--fg);
	}
</style>