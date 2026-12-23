<script lang="ts">
/** The commands of the open project: the model's and the user's own. A row
 *  of commands, the output while it comes, a line to type one. */
import { tick } from 'svelte';
import { t } from '../i18n';
import { terminal } from '../stores/terminal.svelte';
import { ui } from '../stores/ui.svelte';

const active = $derived(
	terminal.shown.find((e) => e.id === terminal.activeId) ?? terminal.shown.at(-1) ?? null
);
const text = $derived(active ? (terminal.output[active.id] ?? '') : '');

let outEl = $state<HTMLPreElement | null>(null);
let pinned = true;
function onScroll(): void {
	if (!outEl) return;
	pinned = outEl.scrollHeight - outEl.scrollTop - outEl.clientHeight < 24;
}
$effect(() => {
	void text;
	if (!pinned) return;
	void tick().then(() => {
		if (outEl) outEl.scrollTop = outEl.scrollHeight;
	});
});
$effect(() => {
	void active?.id;
	pinned = true;
});
// The active command's tab stays in sight in a long row.
let tabsEl = $state<HTMLDivElement | null>(null);
$effect(() => {
	const id = active?.id;
	if (id === undefined || !tabsEl) return;
	void tick().then(() => {
		tabsEl?.querySelector(`[data-id="${id}"]`)?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
	});
});

function marked(): string {
	const sel = window.getSelection();
	return sel && outEl && sel.rangeCount && outEl.contains(sel.anchorNode) ? sel.toString() : '';
}
function copy(): void {
	navigator.clipboard
		.writeText(marked() || text)
		.catch((err: unknown) => ui.setStatus(String(err)));
}

/** The search: the output in pieces, the hits marked. */
let searching = $state(false);
let query = $state('');
let searchEl = $state<HTMLInputElement | null>(null);
const MAX_HITS = 2000;
const pieces = $derived.by(() => {
	const needle = query.toLowerCase();
	if (!searching || !needle) return null;
	const hay = text.toLowerCase();
	const out: { text: string; hit: boolean }[] = [];
	let from = 0;
	let hits = 0;
	for (let at = hay.indexOf(needle); at >= 0 && hits < MAX_HITS; at = hay.indexOf(needle, from)) {
		if (at > from) out.push({ text: text.slice(from, at), hit: false });
		out.push({ text: text.slice(at, at + needle.length), hit: true });
		from = at + needle.length;
		hits += 1;
	}
	out.push({ text: text.slice(from), hit: false });
	return { out, hits };
});
function toggleSearch(): void {
	searching = !searching;
	if (searching) void tick().then(() => searchEl?.focus());
}
/** The hit in sight: typing shows the first, Enter walks on. */
let hitAt = 0;
function showHit(index: number): void {
	const marks = outEl?.querySelectorAll('mark');
	if (!marks || marks.length === 0) return;
	hitAt = ((index % marks.length) + marks.length) % marks.length;
	// New output must not pull the view back to the end.
	pinned = false;
	marks[hitAt].scrollIntoView({ block: 'center' });
}
$effect(() => {
	void query;
	if (!searching) return;
	void tick().then(() => showHit(0));
});

/** A command of the user's own. */
let line = $state('');
/** What was typed before, oldest first, for the arrow keys. */
const HISTORY_MAX = 100;
let history: string[] = [];
/** Position in the history while walking it; -1 = the line being typed. */
let historyAt = -1;
let typed = '';
function runLine(): void {
	if (!line.trim()) return;
	terminal.run(line, null, false);
	if (history.at(-1) !== line) history = [...history, line].slice(-HISTORY_MAX);
	historyAt = -1;
	line = '';
}
function walkHistory(e: KeyboardEvent): void {
	if (e.key !== 'ArrowUp' && e.key !== 'ArrowDown') return;
	if (history.length === 0) return;
	e.preventDefault();
	if (historyAt === -1) {
		if (e.key === 'ArrowDown') return;
		typed = line;
		historyAt = history.length - 1;
	} else if (e.key === 'ArrowUp') {
		historyAt = Math.max(0, historyAt - 1);
	} else if (historyAt === history.length - 1) {
		// Past the newest: back to what was being typed.
		historyAt = -1;
		line = typed;
		return;
	} else {
		historyAt += 1;
	}
	line = history[historyAt];
}

function statusLabel(status: string, code: number | null): string {
	if (status === 'running') return t('terminal.running');
	if (status === 'stopped') return t('terminal.stopped');
	return code === 0 || code === null
		? t('terminal.ended')
		: t('terminal.failed').replace('{code}', String(code));
}
</script>

<section class="terminal" aria-label={t('terminal.title')}>
	<div class="bar">
		<div
			class="tabs"
			role="tablist"
			bind:this={tabsEl}
			onwheel={(e) => {
				if (e.deltaY) e.currentTarget.scrollLeft += e.deltaY;
			}}
		>
			{#each terminal.shown as entry (entry.id)}
				<div
					class="tab"
					class:active={entry.id === active?.id}
					role="tab"
					tabindex="0"
					data-id={entry.id}
					aria-selected={entry.id === active?.id}
					title={`${entry.title}\n${entry.cwd}`}
					onclick={() => (terminal.activeId = entry.id)}
					onkeydown={(e) => {
						if (e.key === 'Enter' || e.key === ' ') terminal.activeId = entry.id;
					}}
					onauxclick={(e) => {
						if (e.button === 1) terminal.close(entry.id);
					}}
				>
					<span class="dot {entry.status}" class:bad={entry.status === 'exited' && entry.code !== 0}
					></span>
					<span class="name">{entry.title}</span>
				</div>
			{/each}
		</div>
		<span class="state">{active ? statusLabel(active.status, active.code) : ''}</span>
		{#if active?.status === 'running'}
			<button class="act" onclick={() => terminal.stop(active.id)}>{t('terminal.stop')}</button>
		{:else}
			<button class="act" disabled={!active} onclick={() => active && terminal.close(active.id)}
				>{t('terminal.remove')}</button
			>
		{/if}
		<button
			class="icon"
			title={t('terminal.rerun')}
			aria-label={t('terminal.rerun')}
			disabled={!active || active.status === 'running'}
			onclick={() => active && terminal.rerun(active.id)}>↻</button
		>
		<button
			class="icon"
			title={t('terminal.toChat')}
			aria-label={t('terminal.toChat')}
			disabled={!active}
			onclick={() => active && terminal.toChat(active.id, marked())}
			>↩</button
		>
		<button
			class="icon"
			title={t('terminal.copy')}
			aria-label={t('terminal.copy')}
			disabled={!active}
			onclick={copy}>⧉</button
		>
		<button
			class="icon"
			class:on={searching}
			title={t('terminal.search')}
			aria-label={t('terminal.search')}
			aria-pressed={searching}
			disabled={!active}
			onclick={toggleSearch}>⌕</button
		>
	</div>
	<div class="body">
		{#if active}
			<pre class="out" bind:this={outEl} onscroll={onScroll}>{#if pieces}{#each pieces.out as piece, i (i)}{#if piece.hit}<mark
								>{piece.text}</mark
							>{:else}{piece.text}{/if}{/each}{:else}{text}{/if}</pre>
		{:else}
			<p class="empty">{t('terminal.empty')}</p>
		{/if}
		{#if searching}
			<div class="search">
				<input
					type="text"
					spellcheck="false"
					placeholder={t('terminal.search')}
					bind:this={searchEl}
					bind:value={query}
					onkeydown={(e) => {
						if (e.key === 'Escape') searching = false;
						if (e.key === 'Enter') showHit(hitAt + (e.shiftKey ? -1 : 1));
					}}
				/>
				<span class="hits">{pieces ? pieces.hits : 0}</span>
			</div>
		{/if}
	</div>
	<form
		class="line"
		onsubmit={(e) => {
			e.preventDefault();
			runLine();
		}}
	>
		<span class="prompt" aria-hidden="true">›</span>
		<input
			type="text"
			spellcheck="false"
			autocomplete="off"
			placeholder={t('terminal.line')}
			aria-label={t('terminal.line')}
			disabled={!ui.workspacePath}
			bind:value={line}
			onkeydown={walkHistory}
		/>
	</form>
</section>

<style>
	.terminal {
		display: flex;
		flex-direction: column;
		height: 100%;
		min-height: 0;
		background: var(--bg-main);
	}
	.bar {
		display: flex;
		align-items: center;
		gap: 2px;
		height: 32px;
		flex: none;
		padding: 0 6px;
		border-bottom: 1px solid var(--border);
	}
	.tabs {
		display: flex;
		align-items: stretch;
		gap: 10px;
		flex: 1;
		min-width: 0;
		height: 100%;
		margin-right: 4px;
		overflow-x: auto;
		scrollbar-width: none;
	}
	.tabs::-webkit-scrollbar {
		display: none;
	}
	/* The commands are entries of the Terminal tab, not tabs of their own
	   rank: plain text with a line under the open one. */
	.tab {
		display: flex;
		flex: none;
		align-items: center;
		gap: 6px;
		max-width: 150px;
		padding: 0 2px;
		border-bottom: 2px solid transparent;
		font-size: 12px;
		color: var(--fg-muted);
		cursor: pointer;
	}
	.tab:hover {
		color: var(--fg);
	}
	.tab.active {
		border-bottom-color: var(--accent);
		color: var(--fg);
	}
	.name {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-family: Consolas, monospace;
	}
	.dot {
		flex: none;
		width: 7px;
		height: 7px;
		border-radius: 50%;
		background: var(--fg-muted);
	}
	.dot.running {
		background: var(--fg-success);
	}
	.dot.bad {
		background: var(--fg-error);
	}
	.state {
		flex: none;
		width: 70px;
		overflow: hidden;
		font-size: 12px;
		text-align: right;
		white-space: nowrap;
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
	.act {
		flex: none;
		width: 82px;
		height: 24px;
		padding: 0 6px;
		font-size: 12px;
	}
	.icon:not(:disabled):hover,
	.icon.on {
		background: var(--bg-hover);
		color: var(--fg);
	}
	.body {
		position: relative;
		flex: 1;
		min-height: 0;
		display: flex;
		flex-direction: column;
	}
	.out {
		flex: 1;
		min-height: 0;
		margin: 0;
		padding: 8px 12px;
		overflow: auto;
		font-family: Consolas, monospace;
		font-size: 12px;
		line-height: 1.5;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
		user-select: text;
	}
	mark {
		background: color-mix(in srgb, var(--accent) 40%, transparent);
		color: inherit;
	}
	.search {
		position: absolute;
		top: 6px;
		right: 14px;
		display: flex;
		align-items: center;
		gap: 6px;
		padding: 4px 8px 4px 4px;
		border: 1px solid var(--border);
		border-radius: 8px;
		background: var(--bg-panel);
	}
	.search input {
		width: 160px;
		height: 24px;
		font-size: 12px;
	}
	.hits {
		width: 34px;
		font-size: 12px;
		text-align: right;
		color: var(--fg-muted);
	}
	.empty {
		margin: 0;
		padding: 12px;
		font-size: 12px;
		color: var(--fg-muted);
	}
	.line {
		display: flex;
		align-items: center;
		gap: 6px;
		height: 32px;
		flex: none;
		padding: 0 10px;
		border-top: 1px solid var(--border);
	}
	.prompt {
		color: var(--fg-muted);
		font-family: Consolas, monospace;
	}
	.line input {
		flex: 1;
		min-width: 0;
		height: 24px;
		border: none;
		background: none;
		outline: none;
		font-family: Consolas, monospace;
		font-size: 12px;
	}
</style>
