<script lang="ts">
/** Search through all files of the project; a click opens the line. */
import { onMount } from 'svelte';
import { projectSearch, type SearchResult } from '../ipc';
import { t } from '../i18n';
import { ui } from '../stores/ui.svelte';

let query = $state('');
let matchCase = $state(false);
let regex = $state(false);
let result = $state<SearchResult | null>(null);
let error = $state<string | null>(null);
let busy = $state(false);
let folded = $state<Record<string, boolean>>({});

/** Enter searches again: the files change while the results stand. */
let again = $state(0);

let seq = 0;
$effect(() => {
	void again;
	const root = ui.workspacePath;
	const text = query;
	const [useCase, useRegex] = [matchCase, regex];
	const mine = ++seq;
	if (!root || text.trim() === '') {
		result = null;
		error = null;
		busy = false;
		return;
	}
	const timer = setTimeout(() => {
		busy = true;
		projectSearch(root, text, useCase, useRegex)
			.then((found) => {
				if (mine !== seq) return;
				result = found;
				error = null;
				folded = {};
			})
			.catch((err: unknown) => {
				if (mine !== seq) return;
				result = null;
				error = String(err);
			})
			.finally(() => {
				if (mine === seq) busy = false;
			});
	}, 250);
	return () => clearTimeout(timer);
});

let field: HTMLInputElement;
onMount(() => field.focus());

const hits = $derived(result?.files.reduce((n, f) => n + f.hits.length, 0) ?? 0);
</script>

<div class="search">
	<input
		type="search"
		bind:this={field}
		bind:value={query}
		placeholder={t('search.placeholder')}
		disabled={!ui.workspacePath}
		onkeydown={(e) => {
			if (e.key === 'Enter') again++;
		}}
	/>
	<div class="options">
		<label><input type="checkbox" bind:checked={matchCase} />{t('search.case')}</label>
		<label><input type="checkbox" bind:checked={regex} />{t('search.regex')}</label>
	</div>
	<p class="note" class:bad={error !== null}>
		{#if !ui.workspacePath}
			{t('search.noProject')}
		{:else if error !== null}
			{error}
		{:else if busy && !result}
			…
		{:else if result}
			{hits === 0
				? t('search.none')
				: t('search.found')
						.replace('{n}', String(hits))
						.replace('{f}', String(result.files.length))}
			{#if result.truncated}· {t('search.more')}{/if}
			{#if busy}…{/if}
		{/if}
	</p>
	<div class="results">
		{#each result?.files ?? [] as file (file.path)}
			<button
				class="file"
				title={file.path}
				aria-expanded={!folded[file.path]}
				onclick={() => (folded[file.path] = !folded[file.path])}
			>
				<span class="name">{file.shown}</span>
				<span class="count">{file.hits.length}</span>
			</button>
			{#if !folded[file.path]}
				{#each file.hits as hit (hit.line)}
					<button class="hit" title={hit.text} onclick={() => ui.revealLine(file.path, hit.line)}>
						<span class="line">{hit.line}</span>
						<span class="text">{hit.text}</span>
					</button>
				{/each}
			{/if}
		{/each}
	</div>
</div>

<style>
	.search {
		display: flex;
		flex-direction: column;
		gap: 8px;
		height: 100%;
		padding: 10px;
	}
	.options {
		display: flex;
		gap: 14px;
		font-size: 12px;
		color: var(--fg-muted);
	}
	.options label {
		display: flex;
		align-items: center;
		gap: 5px;
	}
	.note {
		min-height: 16px;
		margin: 0;
		font-size: 12px;
		color: var(--fg-muted);
	}
	.note.bad {
		color: var(--fg-error);
		overflow-wrap: anywhere;
	}
	.results {
		flex: 1;
		min-height: 0;
		margin: 0 -10px;
		overflow-y: auto;
	}
	.file,
	.hit {
		display: flex;
		gap: 8px;
		width: 100%;
		height: 24px;
		padding: 0 10px;
		align-items: center;
		border: none;
		border-radius: 0;
		background: none;
		font-size: 12px;
		text-align: left;
	}
	.file:hover,
	.hit:hover {
		background: var(--bg-hover);
	}
	.name {
		flex: 1;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-weight: 600;
	}
	.count,
	.line {
		flex: none;
		color: var(--fg-muted);
	}
	.line {
		min-width: 34px;
		text-align: right;
	}
	.text {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: pre;
		font-family: Consolas, monospace;
	}
</style>
