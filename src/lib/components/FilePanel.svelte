<script lang="ts">
/** A changed file as a tab of the side column: what the model changed, with
 *  the way back and the way into the editor. */
import { t } from '../i18n';
import { chat } from '../stores/chat.svelte';
import { sideFile, type SideFile } from '../stores/sidefile.svelte';
import { ui } from '../stores/ui.svelte';
import DiffText from './DiffText.svelte';
import Icon from './Icon.svelte';

let { file }: { file: SideFile } = $props();

async function undo(): Promise<void> {
	await chat.undoChange(file.msg, file.fullPath);
	// The undo asks before it deletes a created file: a "no" keeps the tab.
	const undone = (file.msg.tools ?? []).some(
		(tool) => tool.change?.full_path === file.fullPath && tool.change.undone === true
	);
	if (undone) sideFile.close(file.fullPath);
}
</script>

<section class="file" aria-label={file.path}>
	<div class="bar">
		<span class="path" title={file.fullPath}>{file.path}</span>
		<button
			class="icon"
			title={t('side.openFile')}
			aria-label={t('side.openFile')}
			onclick={() => void ui.openFile(file.fullPath)}><Icon name="editor" size={16} /></button
		>
		<button
			class="icon"
			title={t('chat.undo')}
			aria-label={t('chat.undo')}
			disabled={chat.busy}
			onclick={() => void undo()}>↶</button
		>
	</div>
	{#if file.diff}
		<DiffText diff={file.diff} fill />
	{:else if file.error}
		<p class="error">{file.error}</p>
	{/if}
</section>

<style>
	.file {
		display: flex;
		flex-direction: column;
		height: 100%;
		min-height: 0;
		background: var(--bg-main);
	}
	.bar {
		display: flex;
		align-items: center;
		gap: 4px;
		height: 32px;
		flex: none;
		padding: 0 8px;
		border-bottom: 1px solid var(--border);
	}
	.path {
		flex: 1;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-family: Consolas, monospace;
		font-size: 12px;
		color: var(--fg-muted);
	}
	.icon {
		display: grid;
		place-items: center;
		flex: none;
		width: 26px;
		height: 26px;
		padding: 0;
		border: none;
		background: none;
		font-size: 15px;
		color: var(--fg-muted);
	}
	.icon:not(:disabled):hover {
		background: var(--bg-hover);
		color: var(--fg);
	}
	.error {
		margin: 8px;
		font-size: 12px;
		color: var(--fg-error);
	}
</style>
