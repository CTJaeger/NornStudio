<script lang="ts">
/**
 * One explorer row (P2): a single file or directory line of the tree.
 * The windowing lives in ExplorerView — this component renders exactly one
 * row with no recursion, so a 1000-row directory only costs the rows that
 * are on screen. `empty` renders the "(empty)" placeholder of an expanded
 * empty directory (node is null then).
 */
import { dirName, pathWithin } from '../paths';
import type { TreeNode } from '../stores/ui.svelte';
import { ui } from '../stores/ui.svelte';
import { git } from '../stores/git.svelte';
import { isImageName } from '../media';
import { t } from '../i18n';
import Icon from '../components/Icon.svelte';

let {
	node,
	depth = 0,
	empty = false
}: {
	node: TreeNode | null;
	depth?: number;
	empty?: boolean;
} = $props();

/** Git marker for this row (2a): the store's O(1) maps, keyed by
 *  repo-relative path (the workspace may sit inside the repo). Null when
 *  there is no repo or the row lies outside it. */
const marker = $derived.by(() => {
	const st = git.status;
	if (!node || !st?.is_repo || !st.repo_root) return null;
	const rel = pathWithin(st.repo_root, node.entry.path);
	if (rel === null) return null;
	if (rel === '') return git.dirStatus.get('') ?? null;
	return node.entry.is_dir
		? (git.dirStatus.get(rel) ?? null)
		: (git.entryStatus.get(rel) ?? null);
});

/** The project folder itself: renaming, deleting or dragging it would pull
 *  the open project out from under the app. */
const isRoot = $derived(node !== null && node.entry.path === ui.rootNode?.entry.path);

/** The rename input element; focused per rename session instead of an
 *  autofocus attribute (a11y: focus moves with the row, not on load). */
let renameInput = $state<HTMLInputElement | null>(null);
$effect(() => {
	if (ui.renamingPath === node?.entry.path && renameInput) renameInput.focus();
});

function markerLabel(status: string): string {
	switch (status) {
		case 'modified':
			return t('git.statusModified');
		case 'added':
			return t('git.statusAdded');
		case 'deleted':
			return t('git.statusDeleted');
		case 'untracked':
			return t('git.statusUntracked');
		case 'renamed':
			return t('git.statusRenamed');
		case 'conflicted':
			return t('git.statusConflicted');
		default:
			return status;
	}
}

function onClick(): void {
	if (!node) return;
	if (node.entry.is_dir) {
		void ui.toggleNode(node);
	} else if (isImageName(node.entry.name)) {
		// Images go to the built-in viewer, not the text editor.
		void ui.openImage(node.entry.path);
	} else {
		void ui.openFile(node.entry.path);
	}
}

/** 2.5 row actions + drag & drop */
function startRename(): void {
	if (!node || isRoot) return;
	ui.renamingPath = node.entry.path;
	ui.renameDraft = node.entry.name;
}

function commitRename(): void {
	const path = ui.renamingPath;
	const draft = ui.renameDraft.trim();
	ui.renamingPath = null;
	if (path && draft !== '' && draft !== node?.entry.name) void ui.renameEntry(path, draft);
}

function onDragStart(e: DragEvent): void {
	if (!node || isRoot) return;
	ui.dragSource = node.entry.path;
	e.dataTransfer?.setData('text/plain', node.entry.path);
	if (e.dataTransfer) e.dataTransfer.effectAllowed = 'move';
}

function onDragOver(e: DragEvent): void {
	if (!node?.entry.is_dir || ui.dragSource === null) return;
	const src = ui.dragSource;
	// A folder never drops onto itself or into its own subtree.
	if (pathWithin(src, node.entry.path) !== null) return;
	// It already lies in this folder: nothing to move.
	if (dirName(src) === node.entry.path) return;
	e.preventDefault();
	if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
	ui.dragOverPath = node.entry.path;
}

function onDrop(e: DragEvent): void {
	if (!node?.entry.is_dir) return;
	e.preventDefault();
	// Only a row of this tree: text dragged in from elsewhere moves nothing.
	const from = ui.dragSource;
	ui.dragSource = null;
	ui.dragOverPath = null;
	if (from && from !== node.entry.path && dirName(from) !== node.entry.path) {
		void ui.moveEntry(from, node.entry.path);
	}
}
</script>

{#if node}
	<div
		class="row"
		class:drag-over={ui.dragOverPath === node.entry.path}
		style="--depth: {depth}"
		role="treeitem"
		aria-selected={ui.activeTabPath === node.entry.path}
		tabindex="0"
		draggable={!isRoot && ui.renamingPath !== node.entry.path}
		ondragstart={onDragStart}
		ondragend={() => {
			ui.dragSource = null;
			ui.dragOverPath = null;
		}}
		ondragover={onDragOver}
		ondragleave={() => {
			if (ui.dragOverPath === node.entry.path) ui.dragOverPath = null;
		}}
		ondrop={onDrop}
		onkeydown={(e) => e.key === 'Enter' && onClick()}
		onclick={onClick}
		oncontextmenu={(e) => {
			e.preventDefault();
			e.stopPropagation();
			// A right-click never edits the name; it opens the row menu.
			ui.renamingPath = null;
			ui.contextMenu = { path: node.entry.path, x: e.clientX, y: e.clientY };
		}}
	>
		<span class="caret">{node.entry.is_dir ? (node.expanded ? '▾' : '▸') : ' '}</span>
		{#if ui.renamingPath === node.entry.path}
			<input
				class="rename-input"
				bind:this={renameInput}
				value={ui.renameDraft}
				oninput={(e) => (ui.renameDraft = e.currentTarget.value)}
				onkeydown={(e) => {
					e.stopPropagation();
					if (e.key === 'Enter') commitRename();
					if (e.key === 'Escape') ui.renamingPath = null;
				}}
				onblur={commitRename}
				onclick={(e) => e.stopPropagation()}
			/>
		{:else}
			<span class="name" class:deleted={marker === 'deleted'}>{node.entry.name}</span>
		{/if}
		{#if node.loading}<span class="muted">…</span>{/if}
		{#if node.error}<span class="error">{node.error}</span>{/if}
		{#if marker}
			<span
				class="marker marker-{marker}"
				title={markerLabel(marker)}
				aria-hidden="true"
			></span>
		{/if}
		{#if !isRoot && ui.renamingPath !== node.entry.path}
			<span class="row-actions">
				<button
					class="icon-only"
					title={t('explorer.rename')}
					aria-label={t('explorer.rename')}
					onclick={(e) => {
						e.stopPropagation();
						startRename();
					}}
				>
					<Icon name="rename" size={12} />
				</button>
				<button
					class="icon-only"
					title={t('explorer.delete')}
					aria-label={t('explorer.delete')}
					onclick={(e) => {
						e.stopPropagation();
						void ui.deleteEntry(node.entry.path);
					}}
				>
					<Icon name="trash" size={12} />
				</button>
			</span>
		{/if}
	</div>
{:else}
	<div class="row muted" style="--depth: {depth}" role="treeitem" aria-selected={false}>
		<span class="caret"> </span>
		<span class="name">{t('explorer.emptyDir')}</span>
	</div>
{/if}

<style>
	.row {
		display: flex;
		align-items: center;
		gap: 4px;
		/* Fixed row height: the virtual window in ExplorerView does its math
		   against this value. */
		height: 24px;
		box-sizing: border-box;
		padding: 0 8px 0 calc(8px + var(--depth) * 14px);
		cursor: pointer;
		user-select: none;
		border-radius: 4px;
		font-size: 13px;
		white-space: nowrap;
	}
	.row:hover {
		background: var(--bg-hover);
	}
	.caret {
		width: 12px;
		color: var(--fg-muted);
		flex-shrink: 0;
	}
	.name {
		overflow: hidden;
		text-overflow: ellipsis;
	}
	.muted {
		color: var(--fg-muted);
	}
	.error {
		color: var(--fg-error);
		font-size: 11px;
		overflow: hidden;
		text-overflow: ellipsis;
	}
	/* 2a git markers: a dot on the right edge, colors from the theme vars
	   only. Unknown statuses fall back to the neutral dot. */
	.marker {
		width: 8px;
		height: 8px;
		border-radius: 50%;
		margin-left: auto;
		flex-shrink: 0;
		background: var(--fg-muted);
	}
	.marker-modified {
		background: var(--fg-warning);
	}
	.marker-added {
		background: var(--fg-success);
	}
	.marker-untracked,
	.marker-renamed {
		background: var(--accent);
	}
	.marker-deleted {
		background: var(--fg-error);
	}
	.marker-conflicted {
		background: var(--fg-error);
		box-shadow: 0 0 0 2px color-mix(in srgb, var(--fg-error) 35%, transparent);
	}
	.name.deleted {
		color: var(--fg-error);
		text-decoration: line-through;
	}
	/* 2.5: drop target highlight while dragging over a valid directory row. */
	.row.drag-over {
		outline: 1px dashed var(--accent);
		outline-offset: -1px;
	}
	/* 2.5: hover action buttons (rename / permanent delete), shown on hover. */
	.row-actions {
		display: none;
		gap: 2px;
		margin-left: 4px;
		flex-shrink: 0;
	}
	.row:hover .row-actions {
		display: flex;
	}
	.row-actions button {
		background: none;
		border: none;
		padding: 2px;
		margin: 0;
		color: var(--fg-muted);
		cursor: pointer;
		display: flex;
		align-items: center;
	}
	.row-actions button:hover {
		color: var(--fg);
	}
	/* 2.5: inline rename input — fills the row like the name span it replaces. */
	.rename-input {
		flex: 1;
		min-width: 0;
		height: 18px;
		font-family: inherit;
		font-size: 13px;
		color: inherit;
		background: var(--bg-input, rgba(255, 255, 255, 0.04));
		border: 1px solid var(--accent);
		border-radius: 3px;
		padding: 0 4px;
	}
</style>