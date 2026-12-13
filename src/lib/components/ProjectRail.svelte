<script lang="ts">
/**
 * The projects page's summary rail: everything the model wrote in a project
 * (with the diffs and the undo), everything it created, the workspace's
 * folders, the rules and memory docs that steer it and the access state that
 * guards it. The changes list moved here out of the chat card because a turn
 * with hundreds of changed files pushed the answer's summary out of sight
 * (user report 2026-12-12); the further sections complete the overview
 * (user ask 2026-12-12). Every section collapses on its own, remembered.
 */
import { untrack, type Snippet } from 'svelte';
import { t } from '../i18n';
import { chat, type ChatMsg, type Conversation } from '../stores/chat.svelte';
import { workspaces } from '../stores/workspaces.svelte';
import { rules } from '../stores/rules.svelte';
import { ui } from '../stores/ui.svelte';
import { baseName } from '../paths';
import {
	commandAccessGet,
	fileChangeDiff,
	listDir,
	memoryDocExists,
	rulesReport,
	writeAccessGet,
	type DirEntry,
	type FileDiff,
	type RuleScopeReport
} from '../ipc';
import DiffText from './DiffText.svelte';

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

interface PanelGroup {
	key: string;
	label: string;
	/** The path of a project group; empty for the global chats. */
	title: string;
	live: boolean;
	added: number;
	removed: number;
	files: PanelFile[];
}

/** The read-only facts about the open project: folders, rule sources,
 *  memory docs and the access state. Loaded together, one seq guard. */
interface RailDetail {
	root: string;
	dirs: DirEntry[];
	dirTruncated: boolean;
	scopes: RuleScopeReport[];
	mems: { id: string; title: string }[];
	write: boolean;
	cmds: boolean;
	autoCount: number;
	sessionCount: number;
}

const GLOBAL = 'global';

/** All recorded changes, newest conversation first: the rail lists the
 *  newest work at the top, a file once with the sums of all its writes. */
function buildGroups(): PanelGroup[] {
	const groups = new Map<string, PanelGroup>();
	const convs = [...chat.conversations].sort((a, b) => b.updatedAt - a.updatedAt);
	// One dedup map per GROUP, not per conversation: a file written in two
	// conversations of the same workspace is a single rail row carrying the
	// sums of all its writes. A per-conversation map pushed the same
	// fullPath twice into one group, and the keyed each threw the whole
	// page to the error page (user report 2026-12-13).
	const seen = new Map<string, PanelFile>();
	for (const conv of convs) {
		const key = conv.workspace ?? GLOBAL;
		let group = groups.get(key);
		if (group === undefined) {
			group = {
				key,
				label:
					conv.workspace === undefined
						? t('projects.globalTitle')
						: (workspaces.project(conv.workspace)?.label ?? baseName(conv.workspace)),
				title: conv.workspace ?? '',
				live: false,
				added: 0,
				removed: 0,
				files: []
			};
			groups.set(key, group);
		}
		if (chat.streams[conv.id]) group.live = true;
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
						created: change.backup === null,
						added: 0,
						removed: 0,
						undone: change.undone === true,
						msg
					};
					seen.set(change.full_path, file);
					group.files.push(file);
				}
				// A file written twice: the newer write carries the backup the
				// undo restores, the older one still counts as its creation.
				file.created ||= change.backup === null;
				file.added += change.added;
				file.removed += change.removed;
				group.added += change.added;
				group.removed += change.removed;
			}
		}
	}
	return [...groups.values()].filter((g) => g.files.length > 0);
}

const groups = $derived(buildGroups());
const totalAdded = $derived(groups.reduce((sum, g) => sum + g.added, 0));
const totalRemoved = $derived(groups.reduce((sum, g) => sum + g.removed, 0));
const anyLive = $derived(groups.some((g) => g.live));
const project = $derived(workspaces.project(ui.workspacePath));
/** The open project's created files: the outputs section. */
const outputs = $derived.by(() => {
	const group = groups.find((g) => g.key === ui.workspacePath);
	return group === undefined ? [] : group.files.filter((f) => f.created);
});

/** The share of a group's changes that are additions, for the two-colour bar. */
function share(g: PanelGroup): number {
	const sum = g.added + g.removed;
	return sum === 0 ? 0 : Math.round((100 * g.added) / sum);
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
$effect(() => {
	const root = ui.workspacePath;
	void sessionSig;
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
	const [dirs, rep, write, cmds, mems] = await Promise.all([
		listDir(root).catch(() => null),
		rulesReport(root, null, rules.enabled).catch(() => null),
		writeAccessGet(root).catch(() => null),
		commandAccessGet(root).catch(() => null),
		loadMems(sessions)
	]);
	if (seq !== detailSeq) return;
	detail = {
		root,
		dirs: dirs?.entries.filter((e) => e.is_dir) ?? [],
		dirTruncated: dirs?.truncated ?? false,
		// The provider scope carries no project file; the section is about the
		// project's own steering.
		scopes: rep?.scopes.filter((s) => s.scope !== 'provider') ?? [],
		mems,
		write: write ?? false,
		cmds: cmds ?? false,
		autoCount: sessions.filter((c) => c.autoApprove === true).length,
		sessionCount: sessions.length
	};
}

/** The project's sessions that keep a memory doc, newest first, a handful at
 *  a time: the docs are per session, so the rail names their sessions. */
async function loadMems(sessions: Conversation[]): Promise<{ id: string; title: string }[]> {
	const head = [...sessions].sort((a, b) => b.updatedAt - a.updatedAt).slice(0, 12);
	const flags = await Promise.all(head.map((c) => memoryDocExists(c.id).catch(() => false)));
	return head.filter((_, i) => flags[i]).map((c) => ({ id: c.id, title: c.title || t('chat.newChat') }));
}

/** The difference shown in full: its row, and the diff or why there is none. */
let openChange = $state<{ key: string; diff: FileDiff | null; error: string | null } | null>(null);

async function toggleChange(key: string, file: PanelFile): Promise<void> {
	if (openChange?.key === key) {
		openChange = null;
		return;
	}
	openChange = { key, diff: null, error: null };
	let diff: FileDiff | null = null;
	let error: string | null = null;
	try {
		diff = await fileChangeDiff(file.fullPath, file.backup);
	} catch (err) {
		error = String(err);
	}
	if (openChange?.key === key) openChange = { key, diff, error };
}

async function undo(file: PanelFile): Promise<void> {
	openChange = null;
	await chat.undoChange(file.msg, file.fullPath);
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
	{#if groups.length === 0}
		<p class="empty">{t('changes.empty')}</p>
	{:else}
		{#each groups as g (g.key)}
			{@const gOpen = !collapsed.has(`grp:${g.key}`)}
			<div class="group">
				<button
					class="group-head"
					aria-expanded={gOpen}
					onclick={() => toggleSection(`grp:${g.key}`, gOpen)}
				>
					<span class="chevron" class:open={gOpen} aria-hidden="true">›</span>
					<span class="group-label" title={g.title || undefined}>{g.label}</span>
					{#if g.live}
						<span class="live">{t('changes.live')}</span>
					{/if}
					<span class="group-total">
						<span class="plus">+{g.added}</span>
						<span class="minus">−{g.removed}</span>
					</span>
				</button>
				{#if gOpen}
					<div class="bar" aria-hidden="true">
						<span class="bar-add" style:width="{share(g)}%"></span>
					</div>
					{#each g.files as file (file.fullPath)}
						{@const row = `${g.key}:${file.fullPath}`}
						{@const opened = openChange?.key === row}
						<div class="change" class:undone={file.undone}>
							<button
								class="change-file"
								title={file.fullPath}
								aria-expanded={opened}
								disabled={file.undone}
								onclick={() => void toggleChange(row, file)}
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
						{#if opened && openChange?.diff}
							<DiffText diff={openChange.diff} />
						{:else if opened && openChange?.error}
							<p class="change-error">{openChange.error}</p>
						{/if}
					{/each}
				{/if}
			</div>
		{/each}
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
		{#each detail.mems as mem (mem.id)}
			<div class="plain" title={mem.title}>
				<span class="change-name">{mem.title}</span>
			</div>
		{:else}
			<p class="empty">{t('rail.noMemory')}</p>
		{/each}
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

<div class="rail">
	{#if project}
		<div class="proj">
			<span class="proj-name">{project.label}</span>
			<span class="proj-path" title={project.path}>{project.path}</span>
		</div>
	{/if}
	{@render secHead('changes', t('changes.title'), liveBadge, `+${totalAdded} −${totalRemoved}`, changesBody)}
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
				: String(detail.scopes.length + detail.mems.length),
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
	.head:hover,
	.group-head:hover {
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
	.group {
		margin-top: 4px;
	}
	.group-head {
		display: flex;
		align-items: center;
		gap: 6px;
		width: 100%;
		min-width: 0;
		height: 26px;
		padding: 0 6px;
		border: none;
		border-radius: 8px;
		background: transparent;
		color: var(--fg);
		font: inherit;
		text-align: left;
		cursor: pointer;
	}
	.group-label {
		flex: 1;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-weight: 600;
	}
	.group-total {
		flex: none;
		display: flex;
		gap: 6px;
		font-size: 12px;
	}
	.plus {
		color: var(--fg-success);
	}
	.minus {
		color: var(--fg-error);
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
	.change-error {
		margin: 0 6px;
		font-size: 12px;
		color: var(--fg-error);
	}
</style>