<script lang="ts">
/**
 * One explorer row (P2): a single file or directory line of the tree.
 * The windowing lives in ExplorerView — this component renders exactly one
 * row with no recursion, so a 1000-row directory only costs the rows that
 * are on screen. `empty` renders the "(empty)" placeholder of an expanded
 * empty directory (node is null then).
 */
import type { TreeNode } from '../stores/ui.svelte';
import { ui } from '../stores/ui.svelte';
import { git } from '../stores/git.svelte';
import { isImageName } from '../media';
import { t } from '../i18n';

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
	const p = node.entry.path;
	const root = st.repo_root;
	if (p === root) return git.dirStatus.get('') ?? null;
	if (!p.startsWith(root + '/')) return null;
	const rel = p.slice(root.length + 1);
	return node.entry.is_dir
		? (git.dirStatus.get(rel) ?? null)
		: (git.entryStatus.get(rel) ?? null);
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
</script>

{#if node}
	<div
		class="row"
		style="--depth: {depth}"
		role="treeitem"
		aria-selected={ui.activeTabPath === node.entry.path}
		tabindex="0"
		onkeydown={(e) => e.key === 'Enter' && onClick()}
		onclick={onClick}
	>
		<span class="caret">{node.entry.is_dir ? (node.expanded ? '▾' : '▸') : ' '}</span>
		<span class="name" class:deleted={marker === 'deleted'}>{node.entry.name}</span>
		{#if node.loading}<span class="muted">…</span>{/if}
		{#if node.error}<span class="error">{node.error}</span>{/if}
		{#if marker}
			<span
				class="marker marker-{marker}"
				title={markerLabel(marker)}
				aria-hidden="true"
			></span>
		{/if}
	</div>
{:else}
	<div class="row muted" style="--depth: {depth}" role="treeitem" aria-selected={false}>
		<span class="caret"> </span>
		<span class="name">(empty)</span>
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
</style>