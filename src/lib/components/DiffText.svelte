<script lang="ts">
/** A unified diff, coloured line by line. */
import type { FileDiff } from '../ipc';
import { t } from '../i18n';

let { diff, fill = false }: { diff: FileDiff; fill?: boolean } = $props();

const KIND: Record<string, string> = { '+': 'add', '-': 'del', '@': 'hunk' };
const lines = $derived(
	diff.text
		.replace(/\n$/, '')
		.split('\n')
		// "\ No newline at end of file" says nothing to the reader.
		.filter((line) => !line.startsWith('\\'))
);
</script>

<pre class="diff" class:fill>{#each lines as line, i (i)}<span class={KIND[line[0]] ?? ''}
			>{line[0] === '@' ? '⋯' : line || ' '}</span
		>{/each}{#if diff.truncated}<span class="hunk">{t('diff.cut')}</span>{/if}</pre>

<style>
	.diff {
		max-height: 260px;
		margin: 0;
		padding: 6px 0;
		overflow: auto;
		border: 1px solid var(--border);
		border-radius: 8px;
		background: var(--bg-main);
		font-family: Consolas, monospace;
		font-size: 12px;
		line-height: 1.5;
	}
	.diff.fill {
		flex: 1;
		min-height: 0;
		max-height: none;
		border: none;
		border-radius: 0;
	}
	.diff span {
		display: block;
		min-width: max-content;
		padding: 0 12px;
		white-space: pre;
	}
	.add {
		background: color-mix(in srgb, var(--fg-success) 16%, transparent);
	}
	.del {
		background: color-mix(in srgb, var(--fg-error) 16%, transparent);
	}
	.hunk {
		color: var(--fg-muted);
	}
</style>
