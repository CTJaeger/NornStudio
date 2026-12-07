<script lang="ts">
/**
 * Explorer sidebar view: opens a workspace folder via the native dialog and
 * renders the lazy-loaded tree. Registered as module `core.explorer`.
 */
import { open } from '@tauri-apps/plugin-dialog';
import { onMount } from 'svelte';
import { ui } from '../stores/ui.svelte';
import { t } from '../i18n';
import Icon from '../components/Icon.svelte';
import TreeItem from './TreeItem.svelte';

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
		<div class="tree" role="tree" aria-label={t('explorer.title')}>
			<TreeItem node={ui.rootNode} depth={0} />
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