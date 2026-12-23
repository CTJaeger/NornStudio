<script lang="ts">
/**
 * Source-control sidebar view (Phase 2c): changed files split into staged and
 * unstaged with per-file stage/unstage, a diff viewer for the selected file,
 * the pull-conflict list and the commit box. Registered as module
 * `core.scm`; the branch switcher and sync buttons live in the explorer's git
 * bar, which shares the same store.
 */
import { onMount } from 'svelte';
import { git } from '../stores/git.svelte';
import { scm } from '../stores/scm.svelte';
import { ui } from '../stores/ui.svelte';
import { t } from '../i18n';
import Icon from '../components/Icon.svelte';

/** Status glyph letters, one per status value the backend can emit; unknown
 *  values degrade to a neutral dot, never a broken row. */
const GLYPHS: Record<string, string> = {
	modified: 'M',
	added: 'A',
	deleted: 'D',
	renamed: 'R',
	untracked: 'U',
	conflicted: '!'
};

const staged = $derived(scm.changed.filter((e) => e.staged));
// Not `!staged`: a file staged and then edited again belongs in both lists.
const unstaged = $derived(scm.changed.filter((e) => e.unstaged));

function discard(path: string): void {
	if (!window.confirm(t('scm.discardConfirm').replace('{file}', path))) return;
	void scm.discard(path);
}

onMount(() => {
	void scm.refreshBranches();
});

// Selection, diff and notes belong to one project.
$effect(() => {
	scm.forWorkspace(ui.workspacePath);
});

// A file that left the list (committed, reverted) has no diff to show.
$effect(() => {
	const list = scm.changed;
	const sel = scm.selected;
	if (sel === null || scm.diffBusy || scm.busy !== null) return;
	if (!list.some((e) => e.path === sel)) {
		scm.selected = null;
		scm.diff = null;
	}
});

function abortMerge(): void {
	if (window.confirm(t('scm.mergeAbortConfirm'))) void scm.abortMerge();
}
</script>

<div class="scm">
	<header class="scm-head">
		<span class="scm-title"><Icon name="source-control" size={14} /> {t('scm.title')}</span>
		{#if git.status?.merging}
			<button class="abort" disabled={scm.busy !== null} onclick={abortMerge}>
				{t('scm.mergeAbort')}
			</button>
		{/if}
	</header>

	{#if git.status === null}
		<p class="hint">{t('scm.loading')}</p>
	{:else if !git.status.is_repo}
		<p class="hint">{t('scm.noRepo')}</p>
	{:else}
		{#if staged.length > 0}
			<span class="scm-sub">{t('scm.stagedTitle')} ({staged.length})</span>
			<ul>
				{#each staged as entry (entry.path)}
					<li class:selected={scm.selected === entry.path}>
						<button
							class="file"
							onclick={() => void scm.selectFile(entry.path)}
							title={entry.path}
						>
							<span class="glyph staged">{GLYPHS[entry.status] ?? '•'}</span>
							<span class="path">{entry.path}</span>
						</button>
						<button
							class="op"
							disabled={scm.busy !== null}
							title={t('scm.unstage')}
							aria-label={t('scm.unstage')}
							onclick={() => void scm.unstage(entry.path)}
						>
							<Icon name="minus" size={12} />
						</button>
					</li>
				{/each}
			</ul>
		{/if}

		{#if unstaged.length > 0}
			<div class="sub-row">
				<span class="scm-sub">{t('scm.changesTitle')} ({unstaged.length})</span>
				<button
					class="op"
					disabled={scm.busy !== null}
					title={t('scm.stageAll')}
					aria-label={t('scm.stageAll')}
					onclick={() => void scm.stageAll(unstaged.map((e) => e.path))}
				>
					<Icon name="plus" size={12} />
				</button>
			</div>
			<ul>
				{#each unstaged as entry (entry.path)}
					<li class:selected={scm.selected === entry.path}>
						<button
							class="file"
							onclick={() => void scm.selectFile(entry.path)}
							title={entry.path}
						>
							<span class="glyph">{GLYPHS[entry.status] ?? '•'}</span>
							<span class="path">{entry.path}</span>
						</button>
						<button
							class="op"
							disabled={scm.busy !== null || entry.status === 'conflicted'}
							title={t('scm.discard')}
							aria-label={t('scm.discard')}
							onclick={() => discard(entry.path)}
						>
							<Icon name="trash" size={12} />
						</button>
						<button
							class="op"
							disabled={scm.busy !== null || entry.status === 'conflicted'}
							title={t('scm.stage')}
							aria-label={t('scm.stage')}
							onclick={() => void scm.stage(entry.path)}
						>
							<Icon name="plus" size={12} />
						</button>
					</li>
				{/each}
			</ul>
		{:else if staged.length === 0}
			<p class="hint">{t('scm.cleanTree')}</p>
		{/if}

		{#if scm.conflicts && scm.conflicts.length > 0}
			<span class="scm-sub conflict">{t('scm.conflictsTitle')}</span>
			<ul>
				{#each scm.conflicts as path (path)}
					<li class="conflict-row" title={path}>{path}</li>
				{/each}
			</ul>
		{/if}

		{#if scm.selected !== null}
			<section class="diff">
				<span class="scm-sub diff-name" title={scm.selected}>{scm.selected}</span>
				{#if scm.diffBusy}
					<p class="hint">{t('scm.loading')}</p>
				{:else if scm.diff}
					{#if scm.diff.binary}
						<p class="hint">{t('scm.binaryNote')}</p>
					{:else}
						<pre>{scm.diff.text}</pre>
					{/if}
				{/if}
			</section>
		{/if}

		<section class="commit">
			<textarea
				rows="3"
				placeholder={t('scm.commitPlaceholder')}
				value={scm.commitMsg}
				oninput={(e) => (scm.commitMsg = e.currentTarget.value)}
				onkeydown={(e) => {
					if (e.key !== 'Enter' || !(e.ctrlKey || e.metaKey)) return;
					e.preventDefault();
					if (scm.busy === null && staged.length > 0) void scm.commit();
				}}
			></textarea>
			<button
				class="primary"
				disabled={scm.busy !== null || staged.length === 0 || !scm.commitMsg.trim()}
				onclick={() => void scm.commit()}
			>
				{scm.busy === 'commit' ? t('scm.working') : t('scm.commit')}
			</button>
		</section>

		{#if scm.lastResult}
			<p class="op-result">{scm.lastResult}</p>
		{/if}

		{#if scm.error}
			<p class="error">{scm.error}</p>
		{/if}
	{/if}
</div>

<style>
	.scm {
		display: flex;
		flex-direction: column;
		gap: 8px;
		padding: 10px;
		font-size: 12px;
		/* Same as the GitHub pane: the sidebar clips, the pane scrolls. */
		height: 100%;
		overflow-y: auto;
	}
	.scm-head {
		display: flex;
		align-items: center;
		justify-content: space-between;
		/* The abort button comes and goes; the row keeps its height. */
		min-height: 24px;
	}
	.scm-head .abort {
		font-size: 11px;
		padding: 1px 8px;
		color: var(--fg-error);
		border-color: var(--fg-error);
	}
	.scm-title {
		display: flex;
		align-items: center;
		gap: 6px;
		font-weight: 600;
	}
	.scm-sub {
		color: var(--fg-muted);
		font-size: 11px;
	}
	.sub-row {
		display: flex;
		align-items: center;
		justify-content: space-between;
		padding-right: 2px;
	}
	.scm-sub.conflict {
		color: var(--fg-error);
	}
	ul {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 2px;
	}
	li {
		display: flex;
		align-items: center;
		gap: 4px;
		border-radius: 6px;
		padding: 1px 2px;
	}
	li.selected {
		background: var(--bg-hover);
	}
	li.conflict-row {
		color: var(--fg-error);
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.file {
		display: flex;
		align-items: center;
		gap: 6px;
		flex: 1;
		min-width: 0;
		background: none;
		border: none;
		color: inherit;
		font: inherit;
		text-align: left;
		padding: 2px 4px;
		cursor: pointer;
	}
	.glyph {
		flex: none;
		width: 14px;
		text-align: center;
		color: var(--fg-muted);
		font-weight: 600;
	}
	.glyph.staged {
		color: var(--fg-success);
	}
	.path {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.op {
		flex: none;
		padding: 2px 4px;
	}
	.diff {
		display: flex;
		flex-direction: column;
		gap: 4px;
		border: 1px solid var(--border);
		border-radius: 8px;
		padding: 6px;
	}
	.diff-name {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.diff pre {
		margin: 0;
		max-height: 260px;
		overflow: auto;
		font-family: monospace;
		font-size: 11px;
		white-space: pre;
	}
	.commit {
		display: flex;
		flex-direction: column;
		gap: 6px;
	}
	.commit textarea {
		resize: vertical;
		font: inherit;
	}
	.hint {
		color: var(--fg-muted);
		margin: 0;
	}
	.error {
		color: var(--fg-error);
		margin: 0;
		overflow-wrap: anywhere;
	}
	.op-result {
		color: var(--fg-success);
		margin: 0;
		overflow-wrap: anywhere;
	}
</style>