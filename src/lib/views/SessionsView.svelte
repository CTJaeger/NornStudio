<script lang="ts">
/**
 * Sessions sidebar view: every project with its chat sessions as a tree
 * (project → sessions), above it the latest chats of all projects. Opening a
 * session opens its project first.
 */
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { onMount, tick } from 'svelte';
import { t } from '../i18n';
import { chat, type Conversation } from '../stores/chat.svelte';
import { ui } from '../stores/ui.svelte';
import { workspaces } from '../stores/workspaces.svelte';
import { deleteChat, ensureProject, openSession } from '../sessions';
import Icon from '../components/Icon.svelte';

onMount(() => chat.init());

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
		x: Math.min(e.clientX, window.innerWidth - 170),
		y: Math.min(e.clientY, window.innerHeight - 90)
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
/** By last message, so a mere switch moves no row. */
const recent = $derived(
	sessions
		.filter((c) => c.messages.length > 0)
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

/** Any folder becomes a project; the dialog can make a new one. */
async function newProject(): Promise<void> {
	const folder = await openDialog({ directory: true, title: t('sessions.newProject') });
	if (typeof folder !== 'string') return;
	// Opening registers it; one that is a project already just opens.
	if (!(await ensureProject(folder))) return;
	setCollapsed(folder, false);
	ui.mainView = 'core.chat';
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
				class:active={chat.activeId === c.id}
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

<div class="sessions">
	<button class="new-project" onclick={() => void newProject()}>
		<Icon name="plus" size={14} />
		{t('sessions.newProject')}
	</button>
	{#if recent.length > 0}
		{@render group(RECENT, t('sessions.recent'), recent, null)}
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
</div>

{#if menu}
	{@const { conv, key } = menu}
	<div class="menu" style:left="{menu.x}px" style:top="{menu.y}px">
		<button
			onclick={() =>
				void startRename(
					key,
					conv?.id ?? HEAD,
					conv ? conv.title : (workspaces.project(key)?.label ?? '')
				)}
		>
			{t('projects.rename')}
		</button>
		{#if conv}
			<button class="delete" onclick={() => void deleteChat(conv)}>{t('sessions.delete')}</button>
		{/if}
	</div>
{/if}

<style>
	.sessions {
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
	.menu .delete {
		color: var(--fg-error);
	}
</style>
