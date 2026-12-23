<!-- Journal: every tool call the model made on this computer, newest first —
     what it was, which chat asked for it, who allowed it, how it ended. -->
<script lang="ts">
import { onMount } from 'svelte';
import { t } from '../i18n';
import { journalRead, type JournalEntry } from '../ipc';
import { chat } from '../stores/chat.svelte';

const LIMIT = 500;
/** What runs something counts as a command, also on another machine or on
 *  the desktop: the filter is for checking what was executed. */
const KINDS: Record<string, string[]> = {
	commands: ['run_command', 'ssh', 'desktop'],
	writes: [
		'write_file',
		'edit_file',
		'save_attachment',
		'save_generated',
		'memory_note',
		'generate_image',
		'run_comfy_workflow'
	],
	web: ['web_search', 'web_fetch']
};
const SORTED = Object.values(KINDS).flat();

/** 'other' is the rest (MCP calls, the preview, reads): nothing is left
 *  without a filter that shows it. */
function ofKind(tool: string, wanted: string): boolean {
	return wanted === 'other' ? !SORTED.includes(tool) : (KINDS[wanted]?.includes(tool) ?? false);
}

let entries = $state<JournalEntry[]>([]);
let loaded = $state(false);
let kind = $state('');
let query = $state('');

onMount(() => {
	chat.init();
	const load = async (): Promise<void> => {
		if (document.hidden) return;
		try {
			entries = await journalRead(LIMIT);
		} catch {
			// Keeps what is shown; the next round tries again.
		}
		loaded = true;
	};
	void load();
	const timer = setInterval(() => void load(), 4000);
	return () => clearInterval(timer);
});

const titles = $derived(new Map(chat.conversations.map((c) => [c.id, c.title])));

const shown = $derived.by(() => {
	const q = query.trim().toLowerCase();
	return entries.filter(
		(e) =>
			(!kind || ofKind(e.tool, kind)) &&
			(!q ||
				`${e.tool} ${e.target} ${e.folder} ${e.detail} ${titles.get(e.chat) ?? ''}`
					.toLowerCase()
					.includes(q))
	);
});

function outcome(e: JournalEntry): string {
	if (['blocked', 'denied', 'timeout', 'cancelled'].includes(e.decision))
		return t(`journal.decision.${e.decision}` as Parameters<typeof t>[0]);
	if (e.ok === null) return t('journal.open');
	return e.ok ? t('journal.ok') : t('journal.failed');
}

function allowedBy(e: JournalEntry): string {
	return ['safe', 'auto', 'remembered', 'new', 'user'].includes(e.decision)
		? t(`journal.decision.${e.decision}` as Parameters<typeof t>[0])
		: '';
}
</script>

<div class="journal">
	<div class="head">
		<h1>{t('journal.title')}</h1>
		<input type="search" bind:value={query} placeholder={t('journal.search')} />
		<select bind:value={kind} aria-label={t('journal.kind')}>
			<option value="">{t('journal.kind.all')}</option>
			<option value="commands">{t('journal.kind.commands')}</option>
			<option value="writes">{t('journal.kind.writes')}</option>
			<option value="web">{t('journal.kind.web')}</option>
			<option value="other">{t('journal.kind.other')}</option>
		</select>
	</div>
	{#if loaded && shown.length === 0}
		<p class="empty">{t('journal.empty')}</p>
	{:else if shown.length > 0}
		<table>
			<thead>
				<tr>
					<th class="time">{t('journal.col.time')}</th>
					<th class="chat">{t('journal.col.chat')}</th>
					<th class="tool">{t('journal.col.tool')}</th>
					<th>{t('journal.col.target')}</th>
					<th class="by">{t('journal.col.allowed')}</th>
					<th class="end">{t('journal.col.result')}</th>
				</tr>
			</thead>
			<tbody>
				{#each shown as e (e.id)}
					<tr>
						<td class="time">{new Date(e.at_ms).toLocaleString()}</td>
						<td class="chat">{titles.get(e.chat) || '–'}</td>
						<td class="tool">{e.tool}</td>
						<td class="target" title={e.folder}>{e.target}</td>
						<td class="by">{allowedBy(e)}</td>
						<td
							class="end"
							class:bad={e.ok === false}
							class:blocked={e.decision === 'blocked'}
							title={e.detail}>{outcome(e)}</td
						>
					</tr>
				{/each}
			</tbody>
		</table>
	{/if}
</div>

<style>
	.journal {
		padding: 1.2rem 1.6rem;
		overflow: auto;
		height: 100%;
	}
	.head {
		display: flex;
		align-items: center;
		gap: 0.8rem;
	}
	.head h1 {
		font-size: 1.1rem;
		margin: 0;
		margin-right: auto;
	}
	.head input {
		width: 240px;
	}
	.empty {
		opacity: 0.6;
		margin-top: 1rem;
		font-size: 0.8rem;
	}
	table {
		width: 100%;
		min-width: 760px;
		table-layout: fixed;
		border-collapse: collapse;
		margin-top: 1rem;
		font-size: 0.8rem;
	}
	th,
	td {
		text-align: left;
		vertical-align: top;
		padding: 5px 8px;
		border-bottom: 1px solid var(--border, #333);
		overflow-wrap: anywhere;
	}
	th {
		font-weight: 600;
		opacity: 0.7;
	}
	.time {
		width: 125px;
	}
	.chat {
		width: 110px;
	}
	.tool {
		width: 105px;
	}
	.by {
		width: 100px;
	}
	.end {
		width: 105px;
	}
	.target {
		font-family: var(--font-mono, monospace);
		white-space: pre-wrap;
	}
	.bad {
		color: var(--danger, #c33);
	}
	.blocked {
		font-weight: 600;
	}
</style>
