<script lang="ts">
/**
 * Command palette: one field over the window that finds a view, a chat or a
 * project and opens it. Opened and closed by the shell (Ctrl+K); it only
 * lists what it is handed and says which entry was picked.
 */
import { onMount } from 'svelte';
import { t } from '../i18n';
import { rank, step, type PaletteEntry } from '../palette';

interface Props {
	entries: PaletteEntry[];
	onpick: (id: string) => void;
	onclose: () => void;
}
let { entries, onpick, onclose }: Props = $props();

let query = $state('');
let selected = $state(0);
let field: HTMLInputElement | undefined = $state();
let list: HTMLDivElement | undefined = $state();
const shown = $derived(rank(entries, query));

onMount(() => field?.focus());

function move(by: 1 | -1): void {
	selected = step(selected, shown.length, by);
	list?.children[selected]?.scrollIntoView({ block: 'nearest' });
}

function onKey(e: KeyboardEvent): void {
	if (e.key === 'Escape') {
		e.preventDefault();
		onclose();
	} else if (e.key === 'ArrowDown') {
		e.preventDefault();
		move(1);
	} else if (e.key === 'ArrowUp') {
		e.preventDefault();
		move(-1);
	} else if (e.key === 'Enter' && !e.isComposing) {
		e.preventDefault();
		const entry = shown[selected];
		if (entry) onpick(entry.id);
	}
}
</script>

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
<div class="veil" onclick={onclose}>
	<div class="palette" role="dialog" tabindex="-1" aria-label={t('palette.title')} onclick={(e) => e.stopPropagation()}>
		<input
			bind:this={field}
			bind:value={query}
			oninput={() => (selected = 0)}
			onkeydown={onKey}
			placeholder={t('palette.placeholder')}
			aria-label={t('palette.title')}
			spellcheck="false"
			autocomplete="off"
		/>
		<div class="list" role="listbox" bind:this={list}>
			{#each shown as entry, i (entry.id)}
				<button
					type="button"
					role="option"
					aria-selected={i === selected}
					class:selected={i === selected}
					onmousemove={() => (selected = i)}
					onclick={() => onpick(entry.id)}
				>
					<span class="label">{entry.label}</span>
					{#if entry.hint}<span class="hint">{entry.hint}</span>{/if}
				</button>
			{/each}
		</div>
	</div>
</div>

<style>
	.veil {
		position: fixed;
		inset: 0;
		z-index: 200;
		display: flex;
		justify-content: center;
		align-items: flex-start;
		padding-top: 12vh;
		background: color-mix(in srgb, #000 30%, transparent);
	}
	.palette {
		width: min(560px, 90vw);
		background: var(--bg-panel);
		border: 1px solid var(--border);
		border-radius: 10px;
		box-shadow: 0 12px 40px color-mix(in srgb, #000 35%, transparent);
		overflow: hidden;
	}
	input {
		width: 100%;
		box-sizing: border-box;
		padding: 12px 14px;
		font: inherit;
		font-size: 14px;
		color: var(--fg);
		background: none;
		border: none;
		border-bottom: 1px solid var(--border);
		outline: none;
	}
	.list {
		max-height: 50vh;
		overflow-y: auto;
		padding: 4px;
	}
	.list button {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 12px;
		width: 100%;
		height: 30px;
		padding: 0 10px;
		font: inherit;
		font-size: 13px;
		color: var(--fg);
		background: none;
		border: none;
		border-radius: 6px;
		text-align: left;
		cursor: pointer;
	}
	.list button.selected {
		background: color-mix(in srgb, var(--accent) 14%, transparent);
	}
	.label {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.hint {
		flex: none;
		font-size: 11px;
		color: var(--fg-muted);
	}
</style>
