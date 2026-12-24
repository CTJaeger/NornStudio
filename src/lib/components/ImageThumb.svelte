<script lang="ts">
/** Local-image preview chip: loads the file as a blob URL and shows it;
 *  clicking opens the built-in viewer. */
import { readImageFile } from '../ipc';
import { ui } from '../stores/ui.svelte';

let { path, label }: { path: string; label: string } = $props();

let url = $state<string | null>(null);
let failed = $state(false);

$effect(() => {
	const p = path;
	let objectUrl: string | null = null;
	let alive = true;
	url = null;
	failed = false;
	readImageFile(p)
		.then((buf) => {
			if (!alive) return;
			objectUrl = URL.createObjectURL(new Blob([buf]));
			url = objectUrl;
		})
		.catch(() => {
			if (alive) failed = true;
		});
	return () => {
		alive = false;
		if (objectUrl) URL.revokeObjectURL(objectUrl);
	};
});
</script>

<button
	type="button"
	class="thumb"
	onclick={() => ui.openImage(path)}
	title={path}
>
	{#if url}
		<img src={url} alt={label} />
	{:else if failed}
		<span class="failed">?</span>
	{/if}
	<span class="label">{label}</span>
</button>

<style>
	.thumb {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 4px;
		max-width: 224px;
		/* Not the one height of row controls: the picture sets it. */
		height: auto;
		padding: 6px;
		border: 1px solid var(--border);
		border-radius: 8px;
		background: var(--bg-panel);
		color: var(--fg-muted);
		font-size: 11px;
		cursor: pointer;
	}
	.thumb:hover {
		background: var(--bg-hover);
	}
	.thumb img {
		display: block;
		height: 96px;
		width: auto;
		max-width: 212px;
		object-fit: cover;
		border-radius: 4px;
	}
	.failed {
		display: block;
		height: 96px;
		line-height: 96px;
		width: 212px;
		text-align: center;
	}
	.label {
		max-width: 212px;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
</style>