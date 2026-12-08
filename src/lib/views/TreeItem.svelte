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
import { isImageName } from '../media';

let {
	node,
	depth = 0,
	empty = false
}: {
	node: TreeNode | null;
	depth?: number;
	empty?: boolean;
} = $props();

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
		<span class="name">{node.entry.name}</span>
		{#if node.loading}<span class="muted">…</span>{/if}
		{#if node.error}<span class="error">{node.error}</span>{/if}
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
</style>