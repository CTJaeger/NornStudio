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
import { chat } from '../stores/chat.svelte';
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

function chatCount(path: string): number {
	return chat.conversations.filter((c) => c.workspace === path).length;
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
	missing = new Set([...missing].filter((p) => p !== path));
}

async function relinkProject(path: string): Promise<void> {
	const selected = await open({ directory: true, title: t('shell.openFolder') });
	if (typeof selected !== 'string') return;
	if (!workspaces.relinkProject(path, selected)) {
		ui.setStatus(t('projects.alreadyRegistered'));
		return;
	}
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
				<li class="project-row" class:current={workspaces.currentPath === p.path}>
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
						<span class="chip">{t('projects.chats').replace('{n}', String(chatCount(p.path)))}</span>
					</div>
					<div class="project-actions">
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
				</li>
			{/each}
		</ul>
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
	.project-actions button {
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
	.project-row.current {
		border-color: var(--accent);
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