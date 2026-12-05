<script lang="ts">
/**
 * Explorer sidebar view: opens a workspace folder via the native dialog and
 * renders the lazy-loaded tree. Registered as module `core.explorer`.
 */
import { open } from '@tauri-apps/plugin-dialog';
import { ui } from '../stores/ui.svelte';
import { t } from '../i18n';
import TreeItem from './TreeItem.svelte';

async function pickFolder(): Promise<void> {
	const selected = await open({ directory: true, title: t('shell.openFolder') });
	if (typeof selected === 'string') {
		await ui.openWorkspace(selected);
	}
}
</script>

<div class="explorer">
	<div class="toolbar">
		<button onclick={pickFolder}>{t('shell.openFolder')}</button>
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
		padding: 8px;
		border-bottom: 1px solid var(--border);
	}
	.toolbar button {
		width: 100%;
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