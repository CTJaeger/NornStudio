<script lang="ts">
/**
 * One recursive explorer row: a file or directory with lazy-loaded children.
 * Rendered by ExplorerView; directories expand on click and load their first
 * level through the ui store. Self-import enables the recursion.
 */
import type { TreeNode } from '../stores/ui.svelte';
import { ui } from '../stores/ui.svelte';
import { isImageName } from '../media';
import TreeItem from './TreeItem.svelte';

let { node, depth = 0 }: { node: TreeNode; depth?: number } = $props();

function onClick(): void {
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

{#if node.expanded && node.children}
	{#if node.children.length === 0}
		<div class="row muted" style="--depth: {depth + 1}">
			<span class="caret"> </span>
			<span class="name">(empty)</span>
		</div>
	{:else}
		{#each node.children as child (child.entry.path)}
			<TreeItem node={child} depth={depth + 1} />
		{/each}
	{/if}
{/if}

<style>
	.row {
		display: flex;
		align-items: center;
		gap: 4px;
		padding: 2px 8px 2px calc(8px + var(--depth) * 14px);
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