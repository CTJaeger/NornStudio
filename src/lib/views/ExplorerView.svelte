<script lang="ts">
/**
 * Explorer sidebar view: opens a workspace folder via the native dialog and
 * renders the lazy-loaded tree. Registered as module `core.explorer`.
 */
import { open } from '@tauri-apps/plugin-dialog';
import { onMount } from 'svelte';
import { ui, type TreeNode } from '../stores/ui.svelte';
import { t } from '../i18n';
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

// Catch-up on mount: changes that happened while the explorer wasn't
// mounted (or a watcher that failed to start) show up without a manual
// collapse/expand.
onMount(() => {
	void ui.reloadWorkspace();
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
				onclick={() => void ui.reloadWorkspace()}
				title={t('explorer.refresh')}
				aria-label={t('explorer.refresh')}
			>
				<Icon name="refresh" size={15} />
			</button>
		{/if}
	</div>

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
</style>