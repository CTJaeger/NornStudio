<script lang="ts">
/**
 * Projects sidebar view: every project with its chat sessions as a tree
 * (project → sessions), then the chats of no project and last the latest
 * chats that no open group above shows. Opening a session opens its project
 * first. The ⋯ menu also relinks a moved folder, removes a project and
 * assigns a global chat.
 */
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { invoke } from '@tauri-apps/api/core';
import { onMount, tick } from 'svelte';
import { t } from '../i18n';
import { chat, type Conversation } from '../stores/chat.svelte';
import { settings } from '../stores/settings.svelte';
import { ui } from '../stores/ui.svelte';
import { workspaces, type Project } from '../stores/workspaces.svelte';
import { deleteChat, ensureProject, openSession } from '../sessions';
import Icon from '../components/Icon.svelte';

/** Folder paths whose directory probe failed (moved or removed on disk). */
let missing = $state<Set<string>>(new Set());
/** Import offer of the old recent-folders list. */
let importPending = $state(false);

onMount(() => {
	chat.init();
	importPending = ui.recentFolders.length > 0 && !workspaces.importOffered;
	void probeMissing();
});

async function probeMissing(): Promise<void> {
	const results = await Promise.all(
		workspaces.projects.map(async (p) => ((await workspaces.pathExists(p.path)) ? null : p.path))
	);
	missing = new Set(results.filter((p): p is string => p !== null));
}

const COLLAPSED_KEY = 'norn.sessions.collapsed';
/** Key of the recent group; a project's key is its path. */
const RECENT = 'recent';
const RECENT_COUNT = 5;

function readCollapsed(): Set<string> {
	try {
		const v: unknown = JSON.parse(localStorage.getItem(COLLAPSED_KEY) ?? '[]');
		return new Set(Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []);
	} catch {
		return new Set();
	}
}
let collapsed = $state<Set<string>>(readCollapsed());
function setCollapsed(key: string, on: boolean): void {
	const next = new Set(collapsed);
	if (on) next.add(key);
	else next.delete(key);
	collapsed = next;
	try {
		localStorage.setItem(COLLAPSED_KEY, JSON.stringify([...next]));
	} catch {
		// Only the fold state is lost.
	}
}

/** The "⋯" menu: its row and where it opens. */
let menu = $state<{ conv: Conversation | null; key: string; x: number; y: number } | null>(null);
/** `conv` null: the menu of the project `key`. */
function openMenu(e: MouseEvent, conv: Conversation | null, key: string): void {
	e.preventDefault();
	e.stopPropagation();
	menu = {
		conv,
		key,
		x: Math.min(e.clientX, window.innerWidth - 190),
		y: Math.min(e.clientY, window.innerHeight - 220)
	};
}

/** Stands for the project itself where a chat id is expected. */
const HEAD = '';
/** Row whose name is edited: a chat can stand in two groups. */
let renaming = $state<{ key: string; id: string } | null>(null);
let draft = $state('');
let renameEl = $state<HTMLInputElement | null>(null);

const projects = $derived(
	[...workspaces.projects].sort((a, b) => a.label.localeCompare(b.label))
);

/** Untouched empty chats stay out of the lists unless one is open. */
const sessions = $derived(
	chat.conversations.filter((c) => c.title || c.messages.length > 0 || c.id === chat.activeId)
);
/** Whether a chat already shows in an open group above. */
function shownAbove(c: Conversation): boolean {
	const key = c.workspace ?? 'global';
	if (collapsed.has(key)) return false;
	return c.workspace === undefined || workspaces.projects.some((p) => p.path === c.workspace);
}
/** The project a recent chat belongs to; nothing for a chat of no project. */
function projectOf(c: Conversation): string {
	return workspaces.projects.find((p) => p.path === c.workspace)?.label ?? '';
}
/** By last message, so a mere switch moves no row; only chats not already
 *  in an open group above. */
const recent = $derived(
	sessions
		.filter((c) => c.messages.length > 0 && !shownAbove(c))
		.sort((a, b) => b.updatedAt - a.updatedAt)
		.slice(0, RECENT_COUNT)
);

/** Creation order: a session keeps its place however often it is used. */
function sessionsOf(path: string | undefined): Conversation[] {
	return sessions
		.filter((c) => c.workspace === path)
		.sort((a, b) => a.createdAt - b.createdAt);
}

/** What the dot says: at work, or waiting for the user. */
function stateOf(list: Conversation[]): 'running' | 'waiting' | null {
	const streams = list.flatMap((c) => chat.streams[c.id] ?? []);
	if (streams.some((st) => st.approval !== undefined || st.question !== undefined)) return 'waiting';
	return streams.length > 0 ? 'running' : null;
}

/** Focuses the name field as the dialog opens (the autofocus attribute is
 *  an a11y warning; an action does the same without it). */
function focusName(node: HTMLInputElement): void {
	node.focus();
}

/** Name prompt for a project created inside the work base (0.33.0). */
let namePrompt = $state(false);
let projectName = $state('');
let createError = $state('');
let creating = $state(false);

/** Any folder becomes a project. With a work base set the fast path is a
 *  name: the folder is created inside the base; the folder dialog stays the
 *  way to add an existing folder from anywhere. */
async function newProject(): Promise<void> {
	if (settings.workBase !== '') {
		projectName = '';
		createError = '';
		namePrompt = true;
		return;
	}
	await pickFolder();
}

/** Opens the folder dialog and registers whatever it picks. */
async function pickFolder(): Promise<void> {
	const folder = await openDialog({ directory: true, title: t('sessions.newProject') });
	if (typeof folder !== 'string') return;
	namePrompt = false;
	await registerAndOpen(folder);
}

/** Registers the folder and opens it; false when the registration was
 *  declined (the unsaved-editor confirm) — nothing switched, nothing
 *  registered. */
async function registerAndOpen(folder: string): Promise<boolean> {
	// Opening registers it; one that is a project already just opens.
	if (!(await ensureProject(folder))) return false;
	setCollapsed(folder, false);
	ui.mainView = 'core.chat';
	return true;
}

/** Creates <workBase>/<name> — Rust validates the name and refuses to
 *  clobber — then registers the folder like any other. The dialog stays
 *  open while the create runs (a cancel mid-flight must not pretend the
 *  create never happened) and closes only once the outcome is known. */
async function createFromBase(): Promise<void> {
	const name = projectName.trim();
	if (name === '' || creating) return;
	creating = true;
	createError = '';
	try {
		const path = await invoke<string>('project_create', {
			base: settings.workBase,
			name
		});
		const opened = await registerAndOpen(path);
		namePrompt = false;
		if (!opened) {
			// Declined registration (unsaved-editor confirm): the folder
			// exists but is no project yet — say so, never leave it a
			// silent orphan in the base.
			ui.setStatus(t('sessions.createdNotOpened').replace('{path}', path));
		}
	} catch (err) {
		createError = String(err);
	} finally {
		creating = false;
	}
}

async function addSession(path: string): Promise<void> {
	if (!(await ensureProject(path))) return;
	ui.mainView = 'core.chat';
	// An untouched empty chat becomes the new session instead of piling up.
	const blank = chat.conversations.find(
		(c) => c.workspace === path && !c.title && c.messages.length === 0
	);
	let id = blank?.id;
	if (id === undefined) {
		const provider = chat.activeProvider ?? chat.providers[0];
		if (provider === undefined) {
			ui.setStatus(t('sessions.noProvider'));
			return;
		}
		id = chat.newConversation(provider);
	}
	chat.openChatTab(id);
	setCollapsed(path, false);
	await startRename(path, id, '');
}

async function startRename(key: string, id: string, title: string): Promise<void> {
	renaming = { key, id };
	draft = title;
	await tick();
	renameEl?.focus();
	renameEl?.select();
}

/** A click closes the name dialog only when it also STARTED on the backdrop:
 *  a text selection that ends outside is not a click on it. */
let downOnBackdrop = false;

function removeProject(p: Project): void {
	menu = null;
	if (!window.confirm(t('projects.removeConfirm').replace('{name}', p.label))) return;
	// Closing the open project comes first: its dirty-tab confirm can abort.
	if (ui.workspacePath === p.path) ui.closeProject();
	if (ui.workspacePath === p.path) return;
	workspaces.removeProject(p.path);
	// Its chats go to the global group, so they stay reachable.
	chat.unstampWorkspace(p.path);
	missing = new Set([...missing].filter((m) => m !== p.path));
}

async function relinkProject(path: string): Promise<void> {
	menu = null;
	const selected = await openDialog({ directory: true, title: t('shell.openFolder') });
	if (typeof selected !== 'string') return;
	if (!workspaces.relinkProject(path, selected)) {
		ui.setStatus(t('projects.alreadyRegistered'));
		return;
	}
	// The chats move with the folder; only removing a project lets them go.
	chat.restampWorkspace(path, selected);
	missing = new Set([...missing].filter((p) => p !== path));
	if (ui.workspacePath === path) void ui.openWorkspace(selected);
	ui.setStatus(t('projects.relinked'), 'ok');
}

function assignChat(conv: Conversation, p: Project): void {
	menu = null;
	if (!window.confirm(t('projects.assignConfirm'))) return;
	chat.setConversationWorkspace(conv.id, p.path);
	ui.setStatus(t('projects.assigned'), 'ok');
}

function importRecent(): void {
	const added = workspaces.importFolders(ui.recentFolders);
	importPending = false;
	ui.setStatus(t('projects.imported').replace('{n}', String(added)), 'ok');
}

function skipImport(): void {
	workspaces.markImportOffered();
	importPending = false;
}

function commitRename(): void {
	if (renaming?.id === HEAD) workspaces.renameProject(renaming.key, draft);
	else if (renaming !== null) chat.renameConversation(renaming.id, draft);
	renaming = null;
}
</script>

<svelte:window
	onclick={() => (menu = null)}
	onkeydown={(e) => {
		if (e.key === 'Escape') menu = null;
	}}
/>

{#snippet dot(list: Conversation[])}
	{@const state = stateOf(list)}
	{#if state}
		<span class="dot" class:waiting={state === 'waiting'} aria-hidden="true"></span>
	{/if}
{/snippet}

{#snippet nameInput()}
	<input
		bind:this={renameEl}
		bind:value={draft}
		placeholder={t('sessions.name')}
		aria-label={t('sessions.name')}
		maxlength="80"
		onblur={commitRename}
		onkeydown={(e) => {
			if (e.key === 'Enter') commitRename();
			if (e.key === 'Escape') renaming = null;
		}}
	/>
{/snippet}

{#snippet group(key: string, label: string, list: Conversation[], path: string | null)}
	{@const open = !collapsed.has(key)}
	<div
		class="row head"
		class:current={path !== null && ui.workspacePath === path}
		role="group"
		oncontextmenu={(e) => {
			if (path !== null) openMenu(e, null, key);
		}}
	>
		{#if renaming?.key === key && renaming.id === HEAD}
			{@render nameInput()}
		{:else}
			<button
				class="label"
				title={path ?? undefined}
				aria-expanded={open}
				onclick={() => setCollapsed(key, open)}
			>
				<span class="text">{label}</span>
				<span class="chevron" class:open aria-hidden="true">›</span>
			</button>
		{/if}
		{#if path !== null && missing.has(path)}
			<span class="gone" title={t('projects.missing')}>!</span>
		{/if}
		{#if !open}
			{@render dot(list)}
		{/if}
		{#if path !== null}
			<button
				class="action"
				title={t('sessions.add')}
				aria-label={t('sessions.add')}
				onclick={() => void addSession(path)}
			>
				<Icon name="plus" size={14} />
			</button>
		{/if}
	</div>
	{#if open}
		{#each list as c (c.id)}
			<div
				class="row session"
				class:active={chat.activeId === c.id && key !== RECENT}
				role="group"
				oncontextmenu={(e) => openMenu(e, c, key)}
			>
				{#if renaming?.key === key && renaming.id === c.id}
					{@render nameInput()}
				{:else}
					<button
						class="label"
						title={c.title || t('chat.newChat')}
						onclick={() => void openSession(c)}
						ondblclick={() => void startRename(key, c.id, c.title)}
					>
						<span class="text">{c.title || t('chat.newChat')}</span>
						{#if key === RECENT && projectOf(c)}
							<span class="where">{projectOf(c)}</span>
						{/if}
					</button>
					{@render dot([c])}
					<button
						class="action"
						title={t('chat.more')}
						aria-label={t('chat.more')}
						onclick={(e) => openMenu(e, c, key)}>⋯</button
					>
				{/if}
			</div>
		{/each}
	{/if}
{/snippet}

<div class="projects-tree">
	<button class="new-project" onclick={() => void newProject()}>
		<Icon name="plus" size={14} />
		{t('sessions.newProject')}
	</button>
	{#if importPending}
		<div class="import">
			<span>{t('projects.importBanner').replace('{n}', String(ui.recentFolders.length))}</span>
			<span class="import-actions">
				<button onclick={importRecent}>{t('projects.import')}</button>
				<button onclick={skipImport}>{t('projects.skip')}</button>
			</span>
		</div>
	{/if}
	{#if projects.length === 0}
		<p class="hint">{t('projects.empty')}</p>
	{/if}
	{#each projects as p (p.path)}
		{@render group(p.path, p.label, sessionsOf(p.path), p.path)}
	{/each}
	{#if sessionsOf(undefined).length > 0}
		{@render group('global', t('projects.globalTitle'), sessionsOf(undefined), null)}
	{/if}
	{#if recent.length > 0}
		{@render group(RECENT, t('sessions.recent'), recent, null)}
	{/if}
</div>

{#if menu}
	{@const { conv, key } = menu}
	{@const project = conv ? undefined : workspaces.project(key)}
	<div class="menu" style:left="{menu.x}px" style:top="{menu.y}px">
		{#if project && missing.has(project.path)}
			<button onclick={() => void relinkProject(project.path)}>{t('projects.relink')}</button>
		{:else}
			<button
				onclick={() =>
					void startRename(key, conv?.id ?? HEAD, conv ? conv.title : (project?.label ?? ''))}
			>
				{t('projects.rename')}
			</button>
		{/if}
		{#if conv && conv.workspace === undefined && projects.length > 0}
			<p class="menu-label">{t('projects.assignTo')}</p>
			{#each projects as p (p.path)}
				<button class="indent" onclick={() => assignChat(conv, p)}>{p.label}</button>
			{/each}
		{/if}
		{#if conv}
			<button class="delete" onclick={() => void deleteChat(conv)}>{t('sessions.delete')}</button>
		{:else if project}
			{#if ui.workspacePath === project.path}
				<button onclick={() => ((menu = null), ui.closeProject())}>{t('projects.close')}</button>
			{/if}
			<button class="delete" onclick={() => removeProject(project)}>{t('projects.remove')}</button>
		{/if}
	</div>
{/if}

{#if namePrompt}
	<div
		class="backdrop"
		role="dialog"
		aria-modal="true"
		aria-label={t('sessions.newProject')}
		onpointerdown={(e) => {
			downOnBackdrop = e.target === e.currentTarget;
		}}
		onclick={(e) => {
			if (e.target === e.currentTarget && downOnBackdrop && !creating) namePrompt = false;
		}}
		onkeydown={(e) => {
			if (e.key === 'Escape' && !creating) namePrompt = false;
		}}
		tabindex="-1"
	>
		<form
			class="name-dialog"
			onsubmit={(e) => {
				e.preventDefault();
				void createFromBase();
			}}
		>
			<h2>{t('sessions.newProject')}</h2>
			<p class="where">{t('sessions.newProjectIn').replace('{path}', settings.workBase)}</p>
			<input
				type="text"
				spellcheck="false"
				use:focusName
				maxlength={64}
				placeholder={t('sessions.projectName')}
				bind:value={projectName}
			/>
			{#if createError}
				<p class="bad">{createError}</p>
			{/if}
			<div class="dialog-actions">
				<button type="button" class="link" onclick={() => void pickFolder()}>
					{t('sessions.chooseExisting')}
				</button>
				<span class="grow"></span>
				<button type="button" disabled={creating} onclick={() => (namePrompt = false)}>
					{t('chat.cancel')}
				</button>
				<button
					type="submit"
					class="primary"
					disabled={creating || projectName.trim() === ''}>
					{t('sessions.create')}
				</button>
			</div>
		</form>
	</div>
{/if}

<style>
	.projects-tree {
		height: 100%;
		overflow: auto;
		padding: 8px;
		font-size: 13px;
	}
	.hint {
		padding: 12px;
		color: var(--fg-muted);
	}
	.row {
		display: flex;
		align-items: center;
		height: 32px;
		padding-right: 6px;
		border-radius: 8px;
	}
	.new-project {
		display: flex;
		align-items: center;
		gap: 8px;
		width: 100%;
		height: 32px;
		margin-bottom: 8px;
		padding: 0 8px;
		border: none;
		border-radius: 8px;
		background: transparent;
		color: var(--fg);
		font: inherit;
		cursor: pointer;
	}
	.new-project:hover {
		background: var(--bg-hover);
	}
	.head {
		margin-top: 10px;
	}
	.new-project + .head {
		margin-top: 0;
	}
	.head .label {
		font-size: 12px;
		font-weight: 600;
		color: var(--fg-muted);
	}
	.head.current .label {
		color: var(--fg);
	}
	.row:hover {
		background: var(--bg-hover);
	}
	.session.active {
		background: color-mix(in srgb, var(--accent) 14%, transparent);
	}
	/* A session sits under its project: a step in from the heading. */
	.session .label {
		padding-left: 20px;
	}
	.label {
		flex: 1;
		min-width: 0;
		display: flex;
		align-items: center;
		gap: 6px;
		height: 100%;
		padding: 0 8px;
		border: none;
		background: none;
		color: var(--fg);
		font: inherit;
		text-align: left;
		cursor: pointer;
	}
	.text {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.where {
		flex: none;
		max-width: 40%;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		margin-left: auto;
		font-size: 11px;
		color: var(--fg-muted);
	}
	.chevron {
		flex: none;
		transition: transform 0.15s;
	}
	.chevron.open {
		transform: rotate(90deg);
	}
	.dot {
		flex: none;
		width: 8px;
		height: 8px;
		margin: 0 6px;
		border-radius: 50%;
		background: var(--accent);
	}
	.dot.waiting {
		background: var(--fg-warning);
	}
	.action {
		flex: none;
		display: grid;
		place-items: center;
		width: 24px;
		height: 24px;
		padding: 0;
		border: none;
		background: none;
		color: var(--fg-muted);
		cursor: pointer;
		opacity: 0;
	}
	.row:hover .action,
	.action:focus-visible {
		opacity: 1;
	}
	.action:hover {
		color: var(--fg);
	}
	input {
		flex: 1;
		min-width: 0;
		margin-left: 6px;
		padding: 2px 6px;
		border: 1px solid var(--border);
		border-radius: 4px;
		background: var(--bg-main);
		color: var(--fg);
		font-family: inherit;
		font-size: 13px;
	}
	.menu {
		position: fixed;
		z-index: 40;
		display: flex;
		flex-direction: column;
		min-width: 150px;
		padding: 5px;
		border: 1px solid var(--border);
		border-radius: 10px;
		background: var(--bg-main);
		box-shadow: 0 8px 24px rgba(0, 0, 0, 0.16);
	}
	.menu button {
		border: none;
		background: transparent;
		font-size: 13px;
		text-align: left;
	}
	.menu button:hover {
		background: var(--bg-hover);
	}
	.menu {
		max-height: 60vh;
		overflow: auto;
	}
	.menu .indent {
		padding-left: 20px;
	}
	.menu-label {
		margin: 6px 8px 2px;
		font-size: 11px;
		color: var(--fg-muted);
	}
	.gone {
		flex: none;
		width: 16px;
		margin: 0 4px;
		border-radius: 50%;
		font-size: 11px;
		font-weight: 700;
		text-align: center;
		color: var(--bg-main);
		background: var(--fg-warning);
	}
	.import {
		display: flex;
		flex-direction: column;
		gap: 6px;
		margin-bottom: 8px;
		padding: 8px;
		border: 1px solid var(--border);
		border-radius: 8px;
		font-size: 12px;
	}
	.import-actions {
		display: flex;
		gap: 6px;
	}
	.import-actions button {
		font-size: 12px;
	}
	.menu .delete {
		color: var(--fg-error);
	}
	.backdrop {
		position: fixed;
		inset: 0;
		background: rgba(0, 0, 0, 0.45);
		display: grid;
		place-items: center;
		z-index: 40;
	}
	.name-dialog {
		width: min(420px, 92vw);
		background: var(--bg-panel);
		border: 1px solid var(--border);
		border-radius: 10px;
		padding: 16px;
		display: flex;
		flex-direction: column;
		gap: 10px;
	}
	.name-dialog h2 {
		margin: 0;
		font-size: 15px;
	}
	.name-dialog .where {
		margin: 0;
		font-size: 12px;
		color: var(--fg-muted);
		overflow-wrap: anywhere;
	}
	.name-dialog .bad {
		margin: 0;
		font-size: 12px;
		color: var(--fg-error);
	}
	.dialog-actions {
		display: flex;
		align-items: center;
		gap: 8px;
	}
	.dialog-actions .grow {
		flex: 1;
	}
	.dialog-actions .link {
		padding: 0;
		border: none;
		background: none;
		font-size: 12px;
		color: var(--accent);
	}
</style>
