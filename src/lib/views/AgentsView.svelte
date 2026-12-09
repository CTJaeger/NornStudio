<!-- Agent follow view (Phase 3b): the working tree the registry pushes —
     conversation → task → tool steps, with status, elapsed, live detail and
     a per-task stop. The chat strip's segment opens this; one data source
     (stores/agents.svelte.ts), no second derivation. -->
<script lang="ts">
import { onMount } from 'svelte';
import { t } from '../i18n';
import { agents } from '../stores/agents.svelte';
import type { AgentTask } from '../ipc';

/** Ticks so live elapsed times move; only while something is live. */
let now = $state(Date.now());
let timer: ReturnType<typeof setInterval> | null = null;
$effect(() => {
	const live = agents.live.length > 0;
	if (live && timer === null) {
		timer = setInterval(() => (now = Date.now()), 1000);
	} else if (!live && timer !== null) {
		clearInterval(timer);
		timer = null;
	}
});
onMount(() => () => {
	if (timer !== null) clearInterval(timer);
});

/** Conversation groups in registry order, each with its tasks. */
const groups = $derived.by(() => {
	const out: { key: string; label: string; tasks: AgentTask[] }[] = [];
	for (const task of agents.tasks) {
		const key = task.conversation ?? 'none';
		let group = out.find((g) => g.key === key);
		if (!group) {
			group = { key, label: key === 'none' ? t('agents.noConversation') : key.slice(0, 8), tasks: [] };
			out.push(group);
		}
		group.tasks.push(task);
	}
	return out;
});

function isLive(task: AgentTask): boolean {
	return task.status === 'running' || task.status === 'waiting_approval';
}

/** Seconds / minutes-seconds; only shown for live tasks (finished ones
 *  would otherwise keep counting). */
function fmtElapsed(startMs: number): string {
	const s = Math.max(0, Math.floor((now - startMs) / 1000));
	return s >= 60 ? `${Math.floor(s / 60)}m ${s % 60}s` : `${s}s`;
}
</script>

<div class="agents">
	<div class="head">
		<h1>{t('agents.title')}</h1>
		<span class="hint">{t('agents.hint')}</span>
	</div>
	{#if agents.tasks.length === 0}
		<p class="empty">{t('agents.noTasks')}</p>
	{:else}
		{#each groups as group (group.key)}
			<section class="group">
				<h2 title={group.key}>{group.label}</h2>
				{#each group.tasks as task (task.id)}
					<article class="task" data-live={isLive(task)}>
						<header>
							<span class="chip" data-status={task.status}>{t(`agents.status.${task.status}`)}</span>
							<span class="label">{task.label}</span>
							{#if isLive(task)}
								<span class="elapsed">{fmtElapsed(task.started_ms)}</span>
							{/if}
							{#if isLive(task) && task.cancel_channel !== null}
								<button class="stop" onclick={() => agents.stop(task.id)}>{t('agents.stop')}</button>
							{/if}
						</header>
						{#if task.detail}
							<p class="detail">{task.detail}</p>
						{/if}
						{#if task.tools.length > 0}
							<ul class="tools">
								{#each task.tools as tool, i (i)}
									<li>
										<span class="ok" data-ok={tool.ok === null ? 'pending' : tool.ok ? 'ok' : 'fail'}>
											{#if tool.ok === null}⋯{:else if tool.ok}✓{:else}✕{/if}
										</span>
										<code>{tool.name}</code>
										<span class="target">{tool.target}</span>
									</li>
								{/each}
							</ul>
						{/if}
					</article>
				{/each}
			</section>
		{/each}
	{/if}
</div>

<style>
	.agents {
		padding: 1.2rem 1.6rem;
		overflow-y: auto;
		height: 100%;
	}
	.head {
		display: flex;
		align-items: baseline;
		gap: 0.8rem;
	}
	.head h1 {
		font-size: 1.1rem;
		margin: 0;
	}
	.hint {
		opacity: 0.6;
		font-size: 0.8rem;
	}
	.empty {
		opacity: 0.6;
		margin-top: 1rem;
	}
	.group h2 {
		font-size: 0.85rem;
		opacity: 0.7;
		margin: 1rem 0 0.4rem;
		font-family: monospace;
	}
	.task {
		border: 1px solid var(--border, #333);
		border-radius: 6px;
		padding: 0.5rem 0.7rem;
		margin-bottom: 0.5rem;
	}
	.task[data-live='true'] {
		border-color: var(--accent, #6c93ff);
	}
	.task header {
		display: flex;
		align-items: center;
		gap: 0.6rem;
	}
	.chip {
		font-size: 0.7rem;
		padding: 0.1rem 0.45rem;
		border-radius: 999px;
		border: 1px solid var(--border, #333);
		text-transform: lowercase;
	}
	.chip[data-status='running'] {
		color: var(--accent, #6c93ff);
		border-color: var(--accent, #6c93ff);
	}
	.chip[data-status='waiting_approval'] {
		color: #e8b34b;
		border-color: #e8b34b;
	}
	.chip[data-status='failed'],
	.chip[data-status='stopped'] {
		color: #e06c6c;
		border-color: #e06c6c;
	}
	.chip[data-status='done'] {
		opacity: 0.75;
	}
	.label {
		font-family: monospace;
		font-size: 0.85rem;
	}
	.elapsed {
		font-family: monospace;
		font-size: 0.75rem;
		opacity: 0.7;
	}
	.stop {
		margin-left: auto;
		font-size: 0.75rem;
		padding: 0.15rem 0.6rem;
	}
	.detail {
		margin: 0.35rem 0 0;
		font-size: 0.8rem;
		opacity: 0.85;
		word-break: break-word;
	}
	.tools {
		list-style: none;
		margin: 0.4rem 0 0;
		padding: 0 0 0 0.4rem;
	}
	.tools li {
		display: flex;
		gap: 0.5rem;
		align-items: baseline;
		font-size: 0.78rem;
	}
	.tools code {
		opacity: 0.9;
	}
	.target {
		opacity: 0.65;
		word-break: break-all;
	}
	.ok[data-ok='ok'] {
		color: #7ec97e;
	}
	.ok[data-ok='fail'] {
		color: #e06c6c;
	}
	.ok[data-ok='pending'] {
		opacity: 0.6;
	}
</style>