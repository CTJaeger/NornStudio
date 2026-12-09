<script lang="ts">
/**
 * Project workspaces (Phase 4a): the organisation page behind the activity
 * bar's Projects entry. Registers folders as projects, opens them with their
 * session (chat surface + tabs, remembered by the workspaces store), renames
 * and removes entries, and offers the one-time import of the pre-project
 * recent-folders list. Chats are counted per project from the additive
 * `workspace` field; legacy/global chats belong to no project.
 */
import { onMount } from 'svelte';
import { open } from '@tauri-apps/plugin-dialog';
import { t } from '../i18n';
import { checkpointDelete, checkpointList, memoryDelete } from '../ipc';
import { chat, type Conversation } from '../stores/chat.svelte';
import { ui } from '../stores/ui.svelte';
import { workspaces, type Project } from '../stores/workspaces.svelte';

/** Folder paths whose directory probe failed (moved or removed on disk). */
let missing = $state<Set<string>>(new Set());
/** Row being renamed right now, plus its draft text. */
let renamingPath = $state<string | null>(null);
let renameDraft = $state('');
/** Import banner showing (recent folders not offered as projects yet). */
let importPending = $state(false);

onMount(() => {
	// The chat counts below read the conversation list; init is idempotent,
	// so visiting Projects before Chat ever opened still shows real counts.
	chat.init();
	importPending = ui.recentFolders.length > 0 && !workspaces.importOffered;
	void probeMissing();
});

/** Probes every registered folder once; the flag survives until the view is
 *  recreated (a relink or re-add clears its own entry). */
async function probeMissing(): Promise<void> {
	// Parallel: one existence probe per project, not one round-trip at a time.
	const results = await Promise.all(
		workspaces.projects.map(async (p) =>
			(await workspaces.pathExists(p.path)) ? null : p.path
		)
	);
	missing = new Set(results.filter((p): p is string => p !== null));
}

/** Project paths whose chat list is expanded on this page. */
let expanded = $state<Set<string>>(new Set());

function toggleExpand(path: string): void {
	const next = new Set(expanded);
	if (next.has(path)) next.delete(path);
	else next.add(path);
	expanded = next;
}

/** The project's chats, newest first; the page lists them live (the store is
 *  reactive, so a turn landing elsewhere updates the list in place). */
function chatsOf(path: string): Conversation[] {
	return chat.conversations
		.filter((c) => c.workspace === path)
		.sort((a, b) => b.updatedAt - a.updatedAt);
}

/** Legacy/global chats: no project assignment yet (the decision was to keep
 *  them in a group and assign them from here, with a confirm). */
function globalChats(): Conversation[] {
	return chat.conversations
		.filter((c) => c.workspace === undefined)
		.sort((a, b) => b.updatedAt - a.updatedAt);
}

async function openChat(projectPath: string, convId: string): Promise<void> {
	if (ui.workspacePath !== projectPath) await ui.openWorkspace(projectPath);
	// openWorkspace returns silently when the user cancels its dirty-tab
	// confirm — opening the chat anyway would show it under the wrong project.
	if (ui.workspacePath !== projectPath) return;
	chat.openChatTab(convId);
}

function assignChat(convId: string, projectPath: string): void {
	if (projectPath === '') return;
	if (!window.confirm(t('projects.assignConfirm'))) return;
	chat.setConversationWorkspace(convId, projectPath);
	ui.setStatus(t('projects.assigned'), 'ok');
}

/** Deletes a conversation record — the only door to it anywhere — and offers
 *  the cleanup of what it leaves behind (memory doc, checkpoints) so no
 *  orphaned state survives silently, and none is removed unasked. */
async function deleteChat(conv: Conversation): Promise<void> {
	const name = conv.title || t('chat.newChat');
	if (!window.confirm(t('projects.chatDeleteConfirm').replace('{name}', name))) return;
	const artifacts = await chat.artifactsOf(conv.id);
	let cleanup = false;
	let cleanupFailed = false;
	if (artifacts.memory && artifacts.checkpoints.length > 0) {
		cleanup = window.confirm(
			t('projects.chatDeleteCleanupBoth').replace('{n}', String(artifacts.checkpoints.length))
		);
	} else if (artifacts.memory) {
		cleanup = window.confirm(t('projects.chatDeleteCleanupMemory'));
	} else if (artifacts.checkpoints.length > 0) {
		cleanup = window.confirm(
			t('projects.chatDeleteCleanupCheckpoints').replace('{n}', String(artifacts.checkpoints.length))
		);
	}
	if (cleanup) {
		if (artifacts.memory) {
			const err = await memoryDelete(conv.id).then(
				() => null,
				(e: unknown) => String(e)
			);
			if (err !== null) {
				cleanupFailed = true;
				ui.setStatus(err);
			}
		}
		for (const cp of artifacts.checkpoints) {
			const err = await checkpointDelete(conv.id, cp.id).then(
				() => null,
				(e: unknown) => String(e)
			);
			if (err !== null) {
				cleanupFailed = true;
				ui.setStatus(err);
			}
		}
		// Cleanup was asked for but failed: keep the record so the cleanup can
		// be offered again — deleting now would orphan what the user accepted
		// removing, with no further door to it.
		if (cleanupFailed) return;
	}
	chat.deleteConversation(conv.id);
}

// -- actions -------------------------------------------------------------------

async function addProject(): Promise<void> {
	const selected = await open({ directory: true, title: t('shell.openFolder') });
	if (typeof selected !== 'string') return;
	if (!workspaces.addProject(selected)) {
		ui.setStatus(t('projects.alreadyRegistered'));
		return;
	}
	missing = new Set([...missing].filter((p) => p !== selected));
	ui.setStatus(t('projects.added').replace('{name}', selected), 'ok');
}

function openProject(path: string): void {
	void ui.openWorkspace(path);
}

function startRename(project: Project): void {
	renamingPath = project.path;
	renameDraft = project.label;
}

function commitRename(): void {
	if (renamingPath !== null) workspaces.renameProject(renamingPath, renameDraft);
	renamingPath = null;
}

function removeProject(path: string, label: string): void {
	if (!window.confirm(t('projects.removeConfirm').replace('{name}', label))) return;
	// Closing the open project comes FIRST: its dirty-tab confirm must be
	// able to abort while the registry entry and session still exist — the
	// other order would destroy the session memory of an aborted removal.
	if (ui.workspacePath === path) ui.closeProject();
	workspaces.removeProject(path);
	// Its chats would match no project anymore: drop them into the Global
	// group so they stay reachable (and the assign/delete UI keeps working).
	chat.unstampWorkspace(path);
	missing = new Set([...missing].filter((p) => p !== path));
}

async function relinkProject(path: string): Promise<void> {
	const selected = await open({ directory: true, title: t('shell.openFolder') });
	if (typeof selected !== 'string') return;
	if (!workspaces.relinkProject(path, selected)) {
		ui.setStatus(t('projects.alreadyRegistered'));
		return;
	}
	// The old path is no longer a project: its chats go to the Global group
	// rather than matching nothing (re-assign them from there if wanted).
	chat.unstampWorkspace(path);
	missing = new Set([...missing].filter((p) => p !== path));
	// The open project moved: re-open it so tree, git and the watcher point
	// at the new path instead of the stale one.
	if (ui.workspacePath === path) void ui.openWorkspace(selected);
	ui.setStatus(t('projects.relinked'), 'ok');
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
</script>

<div class="projects">
	<header class="projects-head">
		<h1>{t('projects.title')}</h1>
		<div class="head-actions">
			{#if ui.workspacePath !== null}
				<button type="button" onclick={() => ui.closeProject()}>{t('projects.close')}</button>
			{/if}
			<button type="button" onclick={() => void addProject()}>{t('projects.add')}</button>
		</div>
	</header>
	<p class="projects-hint">{t('projects.hint')}</p>

	{#if importPending}
		<div class="import-banner">
			<span>{t('projects.importBanner').replace('{n}', String(ui.recentFolders.length))}</span>
			<span class="banner-actions">
				<button type="button" onclick={importRecent}>{t('projects.import')}</button>
				<button type="button" onclick={skipImport}>{t('projects.skip')}</button>
			</span>
		</div>
	{/if}

	{#if workspaces.projects.length === 0}
		<p class="projects-empty">{t('projects.empty')}</p>
	{:else}
		<ul class="project-list">
			{#each workspaces.ordered as p (p.path)}
				<li class="project-entry" class:current={workspaces.currentPath === p.path}>
					<div class="project-row">
						<div class="project-main">
							{#if renamingPath === p.path}
								<input
									class="rename-input"
									value={renameDraft}
									oninput={(e) => (renameDraft = e.currentTarget.value)}
									onkeydown={(e) => {
										if (e.key === 'Enter') commitRename();
										if (e.key === 'Escape') renamingPath = null;
									}}
									onblur={commitRename}
									aria-label={t('projects.rename')}
								/>
							{:else}
								<span class="project-name">{p.label}</span>
								<span class="project-path">{p.path}</span>
							{/if}
						</div>
						<div class="project-chips">
							{#if workspaces.currentPath === p.path}
								<span class="chip chip-current">{t('projects.current')}</span>
							{/if}
							{#if missing.has(p.path)}
								<span class="chip chip-missing">{t('projects.missing')}</span>
							{/if}
						</div>
						<div class="project-actions">
							<button
								type="button"
								aria-expanded={expanded.has(p.path)}
								onclick={() => toggleExpand(p.path)}
							>
								{expanded.has(p.path) ? '−' : '+'} {t('projects.chats').replace('{n}', String(chatsOf(p.path).length))}
							</button>
							<button type="button" onclick={() => openProject(p.path)}>{t('projects.open')}</button>
							{#if missing.has(p.path)}
								<button type="button" onclick={() => void relinkProject(p.path)}>
									{t('projects.relink')}
								</button>
							{:else}
								<button type="button" onclick={() => startRename(p)}>{t('projects.rename')}</button>
							{/if}
							<button type="button" onclick={() => removeProject(p.path, p.label)}>
								{t('projects.remove')}
							</button>
						</div>
					</div>
					{#if expanded.has(p.path)}
						{#if chatsOf(p.path).length === 0}
							<p class="chat-list-empty">{t('projects.noChats')}</p>
						{:else}
							<ul class="chat-list">
								{#each chatsOf(p.path) as c (c.id)}
									<li class="chat-row">
										<span class="chat-title">{c.title || t('chat.newChat')}</span>
										<span class="chat-when">{new Date(c.updatedAt).toLocaleString()}</span>
										<button type="button" onclick={() => void openChat(p.path, c.id)}>
											{t('projects.open')}
										</button>
										<button type="button" onclick={() => void deleteChat(c)}>
											{t('projects.remove')}
										</button>
									</li>
								{/each}
							</ul>
						{/if}
					{/if}
				</li>
			{/each}
		</ul>
	{/if}

	{#if globalChats().length > 0}
		<section class="global-section">
			<h2>{t('projects.globalTitle')}</h2>
			<p class="projects-hint">{t('projects.globalHint')}</p>
			<ul class="project-list">
				{#each globalChats() as c (c.id)}
					<li class="project-entry">
						<div class="project-row">
							<div class="project-main">
								<span class="project-name">{c.title || t('chat.newChat')}</span>
								<span class="project-path">{new Date(c.updatedAt).toLocaleString()}</span>
							</div>
							<div class="project-actions">
								<button type="button" onclick={() => chat.openChatTab(c.id)}>
									{t('projects.open')}
								</button>
								<select
									class="assign-select"
									aria-label={t('projects.assignTo')}
									value=""
									onchange={(e) =>
										assignChat(c.id, (e.currentTarget as HTMLSelectElement).value)}
								>
									<option value="">{t('projects.assignTo')}</option>
									{#each workspaces.ordered as p (p.path)}
										<option value={p.path}>{p.label}</option>
									{/each}
								</select>
								<button type="button" onclick={() => void deleteChat(c)}>
									{t('projects.remove')}
								</button>
							</div>
						</div>
					</li>
				{/each}
			</ul>
		</section>
	{/if}
</div>

<style>
	.projects {
		height: 100%;
		overflow: auto;
		padding: 20px 24px;
		color: var(--fg);
	}
	.projects-head {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 12px;
	}
	.projects-head h1 {
		margin: 0;
		font-size: 18px;
		font-weight: 600;
	}
	.head-actions {
		display: flex;
		gap: 8px;
	}
	.head-actions button,
	.import-banner button,
	.project-actions button,
	.chat-row button {
		border: 1px solid var(--border);
		border-radius: 8px;
		background: var(--bg-panel);
		color: var(--fg);
		padding: 5px 10px;
		font-size: 12px;
		cursor: pointer;
	}
	.head-actions button:hover,
	.import-banner button:hover,
	.project-actions button:hover {
		background: var(--bg-hover);
	}
	.projects-hint {
		margin: 6px 0 0;
		font-size: 12px;
		color: var(--fg-muted);
		max-width: 640px;
	}
	.import-banner {
		margin-top: 16px;
		padding: 10px 12px;
		border: 1px solid var(--border);
		border-radius: 8px;
		background: var(--bg-panel);
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 12px;
		font-size: 12px;
	}
	.banner-actions {
		display: flex;
		gap: 8px;
		flex-shrink: 0;
	}
	.projects-empty {
		margin-top: 24px;
		font-size: 13px;
		color: var(--fg-muted);
	}
	.project-list {
		list-style: none;
		margin: 16px 0 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 8px;
		max-width: 760px;
	}
	.project-row {
		display: flex;
		align-items: center;
		gap: 12px;
		padding: 10px 12px;
		border: 1px solid var(--border);
		border-radius: 8px;
		background: var(--bg-panel);
	}
	.project-entry {
		display: block;
	}
	.project-entry.current .project-row {
		border-color: var(--accent);
	}
	.chat-list {
		list-style: none;
		margin: 4px 0 0;
		padding: 0 0 0 14px;
		display: flex;
		flex-direction: column;
		gap: 4px;
	}
	.chat-row {
		display: flex;
		align-items: center;
		gap: 8px;
		padding: 4px 8px;
		border: 1px solid var(--border);
		border-radius: 6px;
		background: var(--bg-main);
		font-size: 12px;
	}
	.chat-title {
		flex: 1;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.chat-when {
		color: var(--fg-muted);
		font-size: 11px;
		flex-shrink: 0;
	}
	.chat-list-empty {
		margin: 4px 0 0 14px;
		font-size: 11px;
		color: var(--fg-muted);
	}
	.global-section {
		margin-top: 28px;
	}
	.global-section h2 {
		font-size: 13px;
		font-weight: 600;
		margin: 0 0 4px;
	}
	.assign-select {
		border: 1px solid var(--border);
		border-radius: 8px;
		background: var(--bg-panel);
		color: var(--fg);
		padding: 4px 6px;
		font-size: 12px;
		max-width: 160px;
	}
	.project-main {
		min-width: 0;
		flex: 1;
	}
	.project-name {
		display: block;
		font-size: 13px;
		font-weight: 500;
	}
	.project-path {
		display: block;
		margin-top: 2px;
		font-size: 11px;
		color: var(--fg-muted);
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.rename-input {
		width: 100%;
		border: 1px solid var(--border);
		border-radius: 6px;
		background: var(--bg-main);
		color: var(--fg);
		padding: 4px 6px;
		font-size: 13px;
	}
	.project-chips {
		display: flex;
		gap: 6px;
		flex-shrink: 0;
	}
	.chip {
		border: 1px solid var(--border);
		border-radius: 999px;
		padding: 2px 8px;
		font-size: 10px;
		color: var(--fg-muted);
		white-space: nowrap;
	}
	.chip-current {
		color: var(--accent);
		border-color: var(--accent);
	}
	.chip-missing {
		color: var(--fg-error);
		border-color: var(--fg-error);
	}
	.project-actions {
		display: flex;
		gap: 6px;
		flex-shrink: 0;
	}
</style>