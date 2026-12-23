<script lang="ts">
/**
 * Explorer sidebar view: opens a workspace folder via the native dialog and
 * renders the lazy-loaded tree. Registered as module `core.explorer`.
 */
import { open } from '@tauri-apps/plugin-dialog';
import { onMount } from 'svelte';
import { ui, type TreeNode } from '../stores/ui.svelte';
import { git } from '../stores/git.svelte';
import { scm } from '../stores/scm.svelte';
import {
	fileBackupDeleted,
	fileBackupList,
	fileBackupUndelete,
	type DeletedFile,
	type FileBackup
} from '../ipc';
import { t } from '../i18n';
import { baseName, dirName } from '../paths';
import Icon from '../components/Icon.svelte';
import TreeItem from './TreeItem.svelte';

/** One visible line of the flattened tree (P2 virtualization). */
interface FlatRow {
	key: string;
	node: TreeNode | null;
	depth: number;
}

/** Row height the window math uses; TreeItem's .row keeps this in sync. */
const ROW_HEIGHT = 24;
/** Rows rendered above/below the viewport so fast scrolling never shows a
 *  blank strip. */
const OVERSCAN = 12;

let scrollTop = $state(0);
let viewportHeight = $state(0);

/** Depth-first list of the rows a human sees: every node, plus the children
 *  of expanded directories (and the "(empty)" placeholder). Reactive over
 *  the same $state the tree mutates, so expanding reloads the window. */
function flatten(root: TreeNode | null): FlatRow[] {
	const out: FlatRow[] = [];
	if (!root) return out;
	const walk = (node: TreeNode, depth: number): void => {
		out.push({ key: node.entry.path, node, depth });
		if (!node.expanded || node.children === null) return;
		if (node.children.length === 0) {
			out.push({ key: `empty:${node.entry.path}`, node: null, depth: depth + 1 });
			return;
		}
		for (const child of node.children) walk(child, depth + 1);
	};
	walk(root, 0);
	return out;
}

const rows = $derived(flatten(ui.rootNode));
const first = $derived(Math.max(0, Math.floor(scrollTop / ROW_HEIGHT) - OVERSCAN));
const last = $derived(
	Math.min(rows.length, Math.ceil((scrollTop + viewportHeight) / ROW_HEIGHT) + OVERSCAN)
);
const visible = $derived(rows.slice(first, last));

function onScroll(e: Event): void {
	scrollTop = (e.currentTarget as HTMLElement).scrollTop;
}

async function pickFolder(): Promise<void> {
	const selected = await open({ directory: true, title: t('shell.openFolder') });
	if (typeof selected === 'string') {
		await ui.openWorkspace(selected);
	}
}

/** 2.5: inline create row — null = hidden, otherwise the kind being named.
 *  The toolbar creates in the workspace root, a row's menu in its folder. */
let creating = $state<'file' | 'dir' | null>(null);
let createName = $state('');
/** Folder the new entry goes into; null = the workspace root. */
let createParent = $state<string | null>(null);
/** The create input element; focused per session instead of an autofocus
 *  attribute (a11y: focus moves with the row, not on load). */
let createInput = $state<HTMLInputElement | null>(null);
$effect(() => {
	if (creating !== null && createInput) createInput.focus();
});

function submitCreate(): void {
	const name = createName.trim();
	const isDir = creating === 'dir';
	const root = ui.rootNode;
	const parent = createParent ?? root?.entry.path ?? null;
	creating = null;
	createName = '';
	createParent = null;
	if (root && parent && name !== '') void ui.createEntry(parent, name, isDir);
}

/** The tree row the open menu belongs to. */
const menuNode = $derived.by(() => {
	const path = ui.contextMenu?.path;
	if (!path) return null;
	return rows.find((r) => r.node?.entry.path === path)?.node ?? null;
});
const menuIsRoot = $derived(
	ui.contextMenu !== null && ui.contextMenu.path === ui.rootNode?.entry.path
);

/** "New file/folder" from a row's menu: inside the folder, or next to the
 *  file. The folder opens so the new entry is in sight. */
function menuCreate(kind: 'file' | 'dir'): void {
	const cm = ui.contextMenu;
	const node = menuNode;
	ui.contextMenu = null;
	if (!cm) return;
	if (node?.entry.is_dir) {
		createParent = cm.path;
		if (!node.expanded) void ui.toggleNode(node);
	} else {
		createParent = dirName(cm.path);
	}
	createName = '';
	creating = kind;
}

/** 2.5: right-click row menu. Fixed-position, clamped so the menu never
 *  leaves the window; closes on outside pointerdown or Escape. */
function contextMenuStyle(x: number, y: number): string {
	const left = Math.max(4, Math.min(x, window.innerWidth - (showBackups ? 240 : 190)));
	const top = Math.max(4, Math.min(y, window.innerHeight - (showBackups ? 250 : 180)));
	return `left: ${left}px; top: ${top}px`;
}

/** Versions of the row's file the model has overwritten. */
let backups = $state<FileBackup[]>([]);
let showBackups = $state(false);
/** Files under the row's folder that a command of the model deleted. */
let deleted = $state<DeletedFile[]>([]);
$effect(() => {
	const path = ui.contextMenu?.path;
	backups = [];
	deleted = [];
	showBackups = false;
	if (!path) return;
	let stale = false;
	fileBackupList(path)
		.then((list) => {
			if (!stale) backups = list;
		})
		.catch(() => undefined);
	fileBackupDeleted(path)
		.then((list) => {
			if (!stale) deleted = list;
		})
		.catch(() => undefined);
	return () => {
		stale = true;
	};
});

function menuRestore(atMs: number): void {
	const cm = ui.contextMenu;
	ui.contextMenu = null;
	if (cm) void ui.restoreVersion(cm.path, atMs);
}

async function menuUndelete(id: string): Promise<void> {
	ui.contextMenu = null;
	try {
		await fileBackupUndelete(id);
		ui.setStatus(t('explorer.undeleted'), 'ok');
		await ui.reloadWorkspace();
	} catch (err) {
		ui.setStatus(String(err));
	}
}

function menuRename(): void {
	const cm = ui.contextMenu;
	if (!cm) return;
	ui.contextMenu = null;
	ui.renameDraft = baseName(cm.path);
	ui.renamingPath = cm.path;
}

$effect(() => {
	if (!ui.contextMenu) return;
	const close = (): void => {
		ui.contextMenu = null;
	};
	const onDown = (e: PointerEvent): void => {
		if (!(e.target as HTMLElement).closest('.ctx-menu')) close();
	};
	const onKey = (e: KeyboardEvent): void => {
		if (e.key === 'Escape') close();
	};
	window.addEventListener('pointerdown', onDown);
	window.addEventListener('keydown', onKey);
	return () => {
		window.removeEventListener('pointerdown', onDown);
		window.removeEventListener('keydown', onKey);
	};
});

// Selection, diff and notes of the source control belong to one project.
$effect(() => {
	scm.forWorkspace(ui.workspacePath);
});

// Catch-up on mount: changes that happened while the explorer wasn't
// mounted (or a watcher that failed to start) show up without a manual
// collapse/expand.
onMount(() => {
	void ui.reloadWorkspace();
});

// The branch switcher needs the local branch list; refresh it whenever the
// repo state or the checked-out branch changes — not on every status tick.
let branchKey = $state('');
$effect(() => {
	const key = `${git.status?.is_repo ?? false}:${git.status?.branch ?? ''}`;
	if (key === branchKey) return;
	branchKey = key;
	if (git.status?.is_repo) void scm.refreshBranches();
});
</script>

<div class="explorer">
	<div class="toolbar">
		<button onclick={pickFolder}>{t('shell.openFolder')}</button>
		{#if ui.rootNode}
			<!-- Pane-only refresh: the tree reloads in place (expansion kept);
				new files from chat turns or outside tools show up without
				manually collapsing and re-expanding. -->
			<button
				class="icon-only"
				onclick={() => {
					creating = 'file';
					createName = '';
					createParent = null;
				}}
				title={t('explorer.newFile')}
				aria-label={t('explorer.newFile')}
			>
				<Icon name="file-plus" size={15} />
			</button>
			<button
				class="icon-only"
				onclick={() => {
					creating = 'dir';
					createName = '';
					createParent = null;
				}}
				title={t('explorer.newFolder')}
				aria-label={t('explorer.newFolder')}
			>
				<Icon name="folder-plus" size={15} />
			</button>
			<button
				class="icon-only"
				onclick={() => void ui.reloadWorkspace()}
				title={t('explorer.refresh')}
				aria-label={t('explorer.refresh')}
			>
				<Icon name="refresh" size={15} />
			</button>
		{/if}
	</div>

	{#if creating && ui.rootNode}
		<div class="create-row">
			<input
				class="create-input"
				bind:this={createInput}
				bind:value={createName}
				title={createParent ?? undefined}
				placeholder={creating === 'dir' ? t('explorer.folderName') : t('explorer.fileName')}
				onkeydown={(e) => {
					if (e.key === 'Enter') submitCreate();
					if (e.key === 'Escape') {
						creating = null;
						createName = '';
						createParent = null;
					}
				}}
			/>
			<button
				class="icon-only"
				onclick={submitCreate}
				title={t('explorer.create')}
				aria-label={t('explorer.create')}
			>
				<Icon name="check" size={13} />
			</button>
		</div>
	{/if}

	{#if ui.contextMenu}
		<div class="ctx-menu" style={contextMenuStyle(ui.contextMenu.x, ui.contextMenu.y)} role="menu">
			{#if showBackups}
				{#each deleted as d (d.id)}
					<button role="menuitem" title={d.path} onclick={() => void menuUndelete(d.id)}>
						{d.path}
					</button>
				{/each}
				{#each backups as b (b.at_ms)}
					<button role="menuitem" onclick={() => menuRestore(b.at_ms)}>
						{new Date(b.at_ms).toLocaleString()} · {Math.max(1, Math.round(b.size / 1024))} KB
					</button>
				{/each}
			{:else}
				{#if backups.length > 0 || deleted.length > 0}
					<button role="menuitem" onclick={() => (showBackups = true)}>
						{t(deleted.length > 0 ? 'explorer.deletedFiles' : 'explorer.versions')}
					</button>
				{/if}
				<button role="menuitem" onclick={() => menuCreate('file')}>
					{t('explorer.newFile')}
				</button>
				<button role="menuitem" onclick={() => menuCreate('dir')}>
					{t('explorer.newFolder')}
				</button>
				<!-- Not for the project folder itself: the open project would
				     lose its path. -->
				{#if !menuIsRoot}
					<button role="menuitem" onclick={menuRename}>{t('explorer.rename')}</button>
					<button
						role="menuitem"
						class="danger"
						onclick={() => {
							const cm = ui.contextMenu;
							ui.contextMenu = null;
							if (cm) void ui.deleteEntry(cm.path);
						}}
					>
						{t('explorer.delete')}
					</button>
				{/if}
			{/if}
		</div>
	{/if}

	{#if ui.workspacePath && git.refreshError}
		<!-- A failed status refresh keeps the last bar visible (best effort),
		     so say that it is stale instead of pretending tracking works. -->
		<p class="git-error" title={git.refreshError}>{t('git.statusUnavailable')}</p>
	{/if}

	{#if git.status?.is_repo}
		<!-- 2a git bar: branch (or detached sha), sync counts against the
		     LOCAL upstream ref, honest caps — submodules/truncated are said,
		     never hidden. -->
		<div class="git-bar">
			<Icon name="git" size={14} />
			{#if git.status.branch && (scm.branches?.branches.length ?? 0) > 1}
				<!-- 2c branch switcher: a local-only list; the checkout itself is
				     refused (with the files listed) when local changes would be
				     overwritten, and the error lands in the SCM pane. -->
				<select
					class="branch-select"
					disabled={scm.busy !== null}
					value={git.status.branch}
					onchange={(e) => {
						const el = e.currentTarget;
						// A refused switch leaves the branch as it was; the field
						// must say so too.
						void scm.checkout(el.value).finally(() => {
							el.value = git.status?.branch ?? el.value;
						});
					}}
					title={t('scm.switchBranch')}
				>
					{#each scm.branches?.branches ?? [] as b (b.name)}
						<option value={b.name}>{b.name}</option>
					{/each}
				</select>
			{:else}
				<span class="branch" title={git.status.branch ? undefined : t('git.detachedHead')}>
					{git.status.branch ?? git.status.head_short ?? '—'}
				</span>
			{/if}
			{#if git.status.has_upstream}
				<span
					class="sync"
					title={t('git.syncTitle')
						.replace('{ahead}', String(git.status.ahead))
						.replace('{behind}', String(git.status.behind))}
				>
					↑{git.status.ahead} ↓{git.status.behind}
				</span>
			{/if}
			{#if git.status.submodules}
				<span class="note" title={t('git.submodulesHint')}>⚠</span>
			{/if}
			{#if git.status.truncated}
				<span class="note" title={t('git.truncatedHint')}>…</span>
			{/if}
			<button
				class="icon-only"
				disabled={scm.busy !== null}
				onclick={() => void scm.pull()}
				title={t('scm.pull')}
				aria-label={t('scm.pull')}
			>
				<Icon name="pull" size={13} />
			</button>
			<button
				class="icon-only"
				disabled={scm.busy !== null}
				onclick={() => void scm.push()}
				title={t('scm.push')}
				aria-label={t('scm.push')}
			>
				<Icon name="push" size={13} />
			</button>
			<button
				class="icon-only git-refresh"
				onclick={() => void git.refresh()}
				title={t('git.refresh')}
				aria-label={t('git.refresh')}
			>
				<Icon name="refresh" size={13} />
			</button>
		</div>
		<!-- The op result lives here, not only in the auto-clearing status bar:
		     push/pull are pressed from this bar, and the SCM pane (where the
		     pane-level error row lives) is a different sidebar view. -->
		{#if scm.lastResult}
			<p class="git-result">{scm.lastResult}</p>
		{/if}
		{#if scm.error}
			<p class="git-error">{scm.error}</p>
		{/if}
	{/if}

	{#if ui.rootNode}
		<!-- P2: windowed rendering — only the rows in (and near) the viewport
		     exist in the DOM, so a 1000-row directory scrolls like a list. -->
		<div
			class="tree"
			role="tree"
			aria-label={t('explorer.title')}
			bind:clientHeight={viewportHeight}
			onscroll={onScroll}
		>
			<div style:height={first * ROW_HEIGHT}px></div>
			{#each visible as row (row.key)}
				<TreeItem node={row.node} depth={row.depth} empty={row.node === null} />
			{/each}
			<div style:height={Math.max(0, (rows.length - last) * ROW_HEIGHT)}px></div>
		</div>
	{:else}
		<p class="hint">{t('explorer.empty')}</p>
	{/if}
</div>

<style>
	.explorer {
		display: flex;
		flex-direction: column;
		height: 100%;
	}
	.toolbar {
		display: flex;
		gap: 6px;
		padding: 8px;
		border-bottom: 1px solid var(--border);
	}
	.toolbar button {
		flex: 1;
	}
	.toolbar button.icon-only {
		flex: none;
		display: flex;
		align-items: center;
		justify-content: center;
		padding: 0 8px;
	}
	/* 2a git bar */
	.git-bar {
		display: flex;
		align-items: center;
		gap: 6px;
		padding: 5px 8px;
		border-bottom: 1px solid var(--border);
		font-size: 12px;
		color: var(--fg-muted);
	}
	.git-result {
		color: var(--fg-success);
		font-size: 11px;
		margin: 4px 10px 0;
		overflow-wrap: anywhere;
	}
	.git-error {
		color: var(--fg-error);
		font-size: 11px;
		margin: 4px 10px 0;
		overflow-wrap: anywhere;
	}
	.git-bar .branch {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		color: var(--fg);
	}
	.git-bar .branch-select {
		min-width: 0;
		max-width: 45%;
		background: none;
		border: none;
		color: var(--fg);
		font: inherit;
		overflow: hidden;
		text-overflow: ellipsis;
		cursor: pointer;
	}
	.git-bar .sync {
		flex-shrink: 0;
	}
	.git-bar .note {
		color: var(--fg-warning);
		flex-shrink: 0;
	}
	.git-bar .git-refresh {
		margin-left: auto;
		flex: none;
		display: flex;
		align-items: center;
		justify-content: center;
		padding: 0 4px;
	}
	.tree {
		flex: 1;
		overflow: auto;
		padding: 4px 0;
	}
	.hint {
		color: var(--fg-muted);
		font-size: 13px;
		padding: 12px;
	}
	/* 2.5: inline create row (new file / new folder name input). */
	.create-row {
		display: flex;
		gap: 6px;
		align-items: center;
		padding: 6px 8px;
		border-bottom: 1px solid var(--border);
	}
	.create-row .create-input {
		flex: 1;
		min-width: 0;
		/* Explicit, not `font: inherit`: the shorthand resets the size to the
		   parent's 16px and the control then renders larger than every other
		   input in the app (read as a "system default" font). */
		font-family: inherit;
		font-size: 13px;
		color: inherit;
		background: var(--bg-input, rgba(255, 255, 255, 0.04));
		border: 1px solid var(--border);
		border-radius: 4px;
		padding: 4px 7px;
	}
	.create-row button {
		flex: none;
		display: flex;
		align-items: center;
		justify-content: center;
	}
	/* 2.5: right-click row menu. */
	.ctx-menu {
		position: fixed;
		z-index: 50;
		min-width: 150px;
		max-height: 240px;
		overflow-y: auto;
		display: flex;
		flex-direction: column;
		gap: 2px;
		padding: 4px;
		background: var(--bg-panel);
		border: 1px solid var(--border);
		border-radius: 6px;
		box-shadow: 0 6px 18px rgba(0, 0, 0, 0.4);
	}
	.ctx-menu button {
		text-align: left;
		background: none;
		border: none;
		color: var(--fg);
		font: inherit;
		font-size: 12px;
		padding: 5px 8px;
		border-radius: 4px;
		cursor: pointer;
	}
	.ctx-menu button:hover {
		background: var(--bg-hover);
	}
	.ctx-menu button.danger {
		color: var(--fg-error);
	}
</style>