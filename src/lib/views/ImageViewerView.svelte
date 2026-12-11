<script lang="ts">
/**
 * Built-in image viewer (module `core.imageviewer`).
 *
 * Renders the image currently loaded in the ui store as a blob URL — no
 * external application and no asset-protocol scoping needed. Zoom is a plain
 * CSS scale over an overflow-auto container, so large images stay smooth.
 */
import { t } from '../i18n';
import { ui } from '../stores/ui.svelte';
import { formatBytes } from '../media';

const img = $derived(ui.image);
let zoom = $state(1);

// Reset zoom whenever a different image is opened.
$effect(() => {
	void img?.path;
	zoom = 1;
});

function zoomBy(factor: number): void {
	zoom = Math.min(8, Math.max(0.1, zoom * factor));
}
</script>

<div class="viewer">
	{#if img}
		<header class="bar">
			<!-- The viewer replaces the main view; without this button the
				only way back was the activity bar. -->
			<button type="button" onclick={() => ui.closeImage()} title={t('image.closeHint')}>
				✕ {t('image.close')}
			</button>
			<span class="name" title={img.path}>{img.name}</span>
			<span class="muted">{formatBytes(img.size)}</span>
			<span class="spacer"></span>
			<button type="button" onclick={() => zoomBy(1 / 1.25)} title={t('image.zoomOut')}>−</button>
			<button type="button" onclick={() => (zoom = 1)} title={t('image.zoomReset')}>100%</button>
			<button type="button" onclick={() => zoomBy(1.25)} title={t('image.zoomIn')}>+</button>
		</header>
		<div class="stage">
			<img src={img.url} alt={img.name} style="width: {zoom * 100}%" />
		</div>
	{:else}
		<p class="hint">{t('image.empty')}</p>
	{/if}
</div>

<style>
	.viewer {
		display: flex;
		flex-direction: column;
		height: 100%;
	}
	.bar {
		display: flex;
		align-items: center;
		gap: 10px;
		padding: 6px 10px;
		border-bottom: 1px solid var(--border);
		background: var(--bg-panel);
		font-size: 12px;
		flex-shrink: 0;
	}
	.name {
		font-weight: 600;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.muted {
		color: var(--fg-muted);
	}
	.bar button {
		border: 1px solid var(--border);
		background: var(--bg-main);
		color: var(--fg);
		border-radius: 6px;
		padding: 2px 10px;
		cursor: pointer;
		font-size: 12px;
	}
	.stage {
		flex: 1;
		overflow: auto;
		display: flex;
		justify-content: center;
		align-items: flex-start;
		padding: 12px;
		background: repeating-conic-gradient(var(--bg-panel) 0% 25%, var(--bg-main) 0% 50%) 0 0 / 24px 24px;
	}
	.stage img {
		height: auto;
		border-radius: 4px;
	}
	.hint {
		color: var(--fg-muted);
		padding: 16px;
		font-size: 13px;
	}
	.spacer {
		flex: 1;
	}
</style>