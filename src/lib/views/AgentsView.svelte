<!-- Agent follow view (Phase 3b): the working tree the registry pushes —
     conversation → task → tool steps, with status, elapsed, live detail and
     a per-task stop. The chat strip's segment opens this; one data source
     (stores/agents.svelte.ts), no second derivation. -->
<script lang="ts">
import { onMount } from 'svelte';
import { t } from '../i18n';
import { agents } from '../stores/agents.svelte';
import { chat } from '../stores/chat.svelte';
import { ui } from '../stores/ui.svelte';
import { workspaces } from '../stores/workspaces.svelte';
import { isAbsolutePath, joinPath } from '../paths';
import {
	auditPlan,
	auditStart,
	workflowList,
	workflowStart,
	type AgentTask,
	type AuditPlan,
	type WorkflowInfo
} from '../ipc';

/** Launch form (Phase 3c): workflow + target + provider, one click away. */
let workflows = $state<WorkflowInfo[]>([]);
let workflowId = $state('');
let targetKind = $state<'diff' | 'file'>('diff');
let filePath = $state('');
let providerId = $state('');
let launchError = $state<string | null>(null);
let launching = $state(false);

onMount(() => {
	// The provider list loads from ChatView only; the Agents view can be the
	// first surface opened, so init it here too (idempotent via `loaded`).
	chat.init();
	void workflowList()
		.then((list) => {
			workflows = list;
			if (workflowId === '' && list.length > 0) workflowId = list[0].id;
		})
		.catch(() => undefined);
	if (providerId === '') {
		providerId = chat.activeProvider?.id ?? chat.providers[0]?.id ?? '';
		reviewProviderId = providerId;
	}
});

function startRun(): void {
	launchError = null;
	const p = chat.providers.find((x) => x.id === providerId);
	if (!p) {
		launchError = t('agents.needProvider');
		return;
	}
	if (!ui.workspacePath) {
		launchError = t('agents.needWorkspace');
		return;
	}
	// The composer's model wins for the active provider; elsewhere the
	// provider's own default model stands in.
	const model =
		chat.activeProvider?.id === p.id && chat.activeModel ? chat.activeModel : p.model;
	launching = true;
	void workflowStart({
		channel: crypto.randomUUID(),
		workflowId,
		targetKind,
		targetPath: targetKind === 'file' ? filePath || null : null,
		workspaceRoot: ui.workspacePath,
		config: { ...p, model },
		conversation: chat.active?.id ?? null
	})
		.catch((err: unknown) => {
			launchError = String(err);
		})
		.finally(() => {
			launching = false;
		});
}

/** Findings carry repo-relative paths; the editor needs the absolute one.
 *  Workspace == repo root in the common case; a subfolder workspace opens
 *  the relative path against the root we have (documented limitation). An
 *  absolute path (single-file targets echo what the material header showed)
 *  passes through. */
function findingPath(file: string): string {
	if (isAbsolutePath(file)) return file;
	return ui.workspacePath ? joinPath(ui.workspacePath, file) : file;
}

/** Audit tab (Phase 3d): detected stages + the run controls. The plan
 *  reloads whenever the workspace changes — a different folder means a
 *  different toolchain. */
let tab = $state<'tasks' | 'audit'>('tasks');
let plan = $state<AuditPlan | null>(null);
let selected = $state<Record<string, boolean>>({});
let runReviews = $state(false);
let reviewProviderId = $state('');
let writeReport = $state(false);
let reportMode = $state<'append' | 'fresh'>('append');
let auditError = $state<string | null>(null);
let launchingAudit = $state(false);

let planSeq = 0;
function loadPlan(): void {
	// Rapid workspace swaps can interleave IPC replies; only the newest
	// request may write the plan, or a stale folder's stages would show.
	const seq = ++planSeq;
	void auditPlan(ui.workspacePath)
		.then((p) => {
			if (seq !== planSeq) return;
			plan = p;
			const sel: Record<string, boolean> = {};
			for (const s of p.stages) sel[s.id] = true;
			selected = sel;
		})
		.catch(() => undefined);
}
let lastWs = $state<string | null>(ui.workspacePath);
onMount(loadPlan);
$effect(() => {
	// Workspace swaps re-derive the stage list; the assignment below is the
	// trigger's own state, so the effect settles after one extra run.
	const ws = ui.workspacePath;
	if (ws !== lastWs) {
		lastWs = ws;
		loadPlan();
	}
});

const auditTasks = $derived(agents.tasks.filter((x) => x.kind === 'audit'));

function startAudit(): void {
	auditError = null;
	if (!ui.workspacePath) {
		auditError = t('agents.needWorkspace');
		return;
	}
	const stageIds = Object.entries(selected)
		.filter(([, on]) => on)
		.map(([id]) => id);
	let config = null;
	if (runReviews) {
		const p = chat.providers.find((x) => x.id === reviewProviderId);
		if (!p) {
			auditError = t('agents.needProvider');
			return;
		}
		const model =
			chat.activeProvider?.id === p.id && chat.activeModel ? chat.activeModel : p.model;
		config = { ...p, model };
	}
	if (stageIds.length === 0 && !runReviews) {
		auditError = t('audit.nothingSelected');
		return;
	}
	launchingAudit = true;
	void auditStart({
		channel: crypto.randomUUID(),
		workspaceRoot: ui.workspacePath,
		stageIds,
		runReviews,
		writeReport,
		reportMode: writeReport ? reportMode : null,
		config,
		conversation: chat.active?.id ?? null
	})
		.catch((err: unknown) => {
			auditError = String(err);
		})
		.finally(() => {
			launchingAudit = false;
			// After a run that wrote a report the file now exists: refresh the
			// append/fresh prompt without resetting the user's stage selection.
			if (writeReport && ui.workspacePath) {
				const seq = planSeq;
				void auditPlan(ui.workspacePath)
					.then((p) => {
						if (seq === planSeq && plan) plan = { ...plan, report_exists: p.report_exists };
					})
					.catch(() => undefined);
			}
		});
}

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
			// The chat's title says more than its id; the id stands in for a
			// chat that is gone.
			const title = chat.conversations.find((c) => c.id === key)?.title.trim();
			group = {
				key,
				label: key === 'none' ? t('agents.noConversation') : title || key.slice(0, 8),
				tasks: []
			};
			out.push(group);
		}
		group.tasks.push(task);
	}
	return out;
});

/** Project filter (4c): '' = every project, 'global' = chats without one.
 *  A task's conversation carries the project stamp, so groups map to it. */
let projectFilter = $state('');
const visibleGroups = $derived.by(() => {
	if (projectFilter === '') return groups;
	return groups.filter((g) => {
		// A task without a conversation belongs to no project at all.
		if (g.key === 'none') return false;
		const ws = chat.conversations.find((c) => c.id === g.key)?.workspace;
		return projectFilter === 'global' ? ws === undefined : ws === projectFilter;
	});
});

// A deleted or unregistered project must not strand the filter on a value
// with no matching option (the view would read "empty" for everything).
$effect(() => {
	const paths = workspaces.ordered.map((p) => p.path);
	if (projectFilter !== '' && projectFilter !== 'global' && !paths.includes(projectFilter)) {
		projectFilter = '';
	}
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
		<div class="tabs" role="tablist">
			<button
				type="button"
				class="tab"
				class:active={tab === 'tasks'}
				onclick={() => (tab = 'tasks')}>{t('agents.tabTasks')}</button
			>
			<button
				type="button"
				class="tab"
				class:active={tab === 'audit'}
				onclick={() => (tab = 'audit')}>{t('agents.tabAudit')}</button
			>
		</div>
	</div>

	{#if tab === 'audit'}
		<section class="launch">
			<h2>{t('audit.title')}</h2>
			{#if plan && plan.stages.length > 0}
				<div class="stages">
					{#each plan.stages as st (st.id)}
						<label class="stage-check">
							<input type="checkbox" bind:checked={selected[st.id]} />
							<span>{st.label}</span>
							<code>{st.id}</code>
						</label>
					{/each}
				</div>
			{:else}
				<p class="hint">{t('audit.noStages')}</p>
			{/if}
			<div class="row">
				<label class="check">
					<input type="checkbox" bind:checked={runReviews} />
					<span>{t('audit.reviews')}</span>
				</label>
				{#if runReviews}
					<label class="field">
						<span>{t('agents.provider')}</span>
						<select bind:value={reviewProviderId}>
							{#each chat.providers as p (p.id)}
								<option value={p.id}>{p.name}</option>
							{/each}
						</select>
					</label>
				{/if}
				<label class="check">
					<input type="checkbox" bind:checked={writeReport} />
					<span>{t('audit.report')}</span>
				</label>
				{#if writeReport && plan?.report_exists}
					<label class="field">
						<span>{t('audit.reportMode')}</span>
						<select bind:value={reportMode}>
							<option value="append">{t('audit.append')}</option>
							<option value="fresh">{t('audit.fresh')}</option>
						</select>
					</label>
				{/if}
				<button class="run" disabled={launchingAudit} onclick={startAudit}>{t('audit.run')}</button>
			</div>
			{#if auditError}
				<p class="launch-error">{auditError}</p>
			{/if}
		</section>

		{#if auditTasks.length === 0}
			<p class="empty">{t('audit.none')}</p>
		{:else}
			{#each auditTasks as task (task.id)}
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
					{#each task.audit_stages as st (st.id)}
						<div class="stage">
							<div class="stage-head">
								<span class="schip" data-st={st.status}>{t(`agents.stage.${st.status}`)}</span>
								<span class="stage-label">{st.label}</span>
								<span class="stage-detail">{st.detail}</span>
							</div>
							{#if st.findings.length > 0}
								<ul class="findings">
									{#each st.findings as f, i (i)}
										<li>
											<button
												class="sev"
												data-sev={f.severity}
												title={t('agents.revealHint')}
												onclick={() => ui.revealLine(findingPath(f.file), f.line)}
											>
												{f.severity}
											</button>
											<div class="fbody">
												<p class="fdesc">{f.description}</p>
												{#if f.suggestion}
													<p class="ffix">{f.suggestion}</p>
												{/if}
												<span class="floc">{f.line > 0 ? `${f.file}:${f.line}` : f.file}</span>
											</div>
										</li>
									{/each}
								</ul>
							{/if}
							{#if st.tail}
								<details class="tail">
									<summary>{t('audit.tail')}</summary>
									<pre>{st.tail}</pre>
								</details>
							{/if}
						</div>
					{/each}
				</article>
			{/each}
		{/if}
	{:else}
		<section class="launch">
		<h2>{t('agents.launchTitle')}</h2>
		<div class="row">
			<label class="field">
				<span>{t('agents.workflow')}</span>
				<select bind:value={workflowId}>
					{#each workflows as w (w.id)}
						<option value={w.id}>{w.name}</option>
					{/each}
				</select>
			</label>
			<label class="field">
				<span>{t('agents.target')}</span>
				<select
					bind:value={targetKind}
					onchange={(e) => {
						// The file in the editor is the likely target.
						if (e.currentTarget.value === 'file' && filePath === '') {
							filePath = ui.activeTabPath ?? '';
						}
					}}
				>
					<option value="diff">{t('agents.targetDiff')}</option>
					<option value="file">{t('agents.targetFile')}</option>
				</select>
			</label>
			{#if targetKind === 'file'}
				<label class="field grow">
					<span>{t('agents.filePath')}</span>
					<input type="text" bind:value={filePath} />
				</label>
			{/if}
			<label class="field">
				<span>{t('agents.provider')}</span>
				<select bind:value={providerId}>
					{#each chat.providers as p (p.id)}
						<option value={p.id}>{p.name}</option>
					{/each}
				</select>
			</label>
			{#if workflows.length > 0}
				<button class="run" disabled={launching} onclick={startRun}>{t('agents.run')}</button>
			{/if}
		</div>
		{#if launchError}
			<p class="launch-error">{launchError}</p>
		{/if}
	</section>

	{#if agents.tasks.length === 0}
		<p class="empty">{t('agents.noTasks')}</p>
	{:else}
		<div class="filter-row">
			<select class="project-filter" aria-label={t('agents.projectFilter')} bind:value={projectFilter}>
				<option value="">{t('agents.filterAll')}</option>
				<option value="global">{t('agents.filterGlobal')}</option>
				{#each workspaces.ordered as p (p.path)}
					<option value={p.path}>{p.label}</option>
				{/each}
			</select>
		</div>
		{#if visibleGroups.length === 0}
			<p class="empty">{t('agents.filterEmpty')}</p>
		{/if}
		{#each visibleGroups as group (group.key)}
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
						{#if task.findings.length > 0}
							<ul class="findings">
								{#each task.findings as f, i (i)}
									<li>
										<button
											class="sev"
											data-sev={f.severity}
											title={t('agents.revealHint')}
											onclick={() => ui.revealLine(findingPath(f.file), f.line)}
										>
											{f.severity}
										</button>
										<div class="fbody">
											<p class="fdesc">{f.description}</p>
											{#if f.suggestion}
												<p class="ffix">{f.suggestion}</p>
											{/if}
											<span class="floc">{f.line > 0 ? `${f.file}:${f.line}` : f.file}</span>
										</div>
									</li>
								{/each}
							</ul>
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
		/* No base font-size on body: an un-styled p would land at the UA
		   default 16px among 12-13px view text. */
		opacity: 0.6;
		margin-top: 1rem;
		font-size: 0.8rem;
	}
	.launch {
		border: 1px solid var(--border, #333);
		border-radius: 6px;
		padding: 0.6rem 0.8rem;
		margin-top: 0.8rem;
	}
	.launch h2 {
		font-size: 0.85rem;
		opacity: 0.7;
		margin: 0 0 0.5rem;
	}
	.row {
		display: flex;
		flex-wrap: wrap;
		gap: 0.7rem;
		align-items: end;
	}
	.field {
		display: flex;
		flex-direction: column;
		gap: 0.2rem;
		font-size: 0.75rem;
		opacity: 0.85;
	}
	.field.grow {
		flex: 1;
		min-width: 12rem;
	}
	.field select,
	.field input {
		background: var(--bg-main, #111);
		color: var(--fg);
		border: 1px solid var(--border, #333);
		border-radius: 4px;
		padding: 0.25rem 0.4rem;
		font-size: 0.8rem;
	}
	.run {
		border: 1px solid var(--accent, #6c93ff);
		color: var(--accent, #6c93ff);
		border-radius: 999px;
		padding: 0.3rem 0.9rem;
		font-size: 0.8rem;
		background: none;
		cursor: pointer;
	}
	.run:disabled {
		opacity: 0.5;
		cursor: default;
	}
	.launch-error {
		color: #e06c6c;
		font-size: 0.78rem;
		margin: 0.4rem 0 0;
	}
	.findings {
		list-style: none;
		margin: 0.5rem 0 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
	}
	.findings li {
		display: flex;
		gap: 0.5rem;
		align-items: baseline;
	}
	.sev {
		font-size: 0.68rem;
		padding: 0.05rem 0.45rem;
		border-radius: 999px;
		border: 1px solid;
		background: none;
		cursor: pointer;
		text-transform: lowercase;
		flex-shrink: 0;
	}
	.sev[data-sev='critical'] {
		color: #e06c6c;
		border-color: #e06c6c;
	}
	.sev[data-sev='warning'] {
		color: #e8b34b;
		border-color: #e8b34b;
	}
	.sev[data-sev='note'] {
		color: #7ec97e;
		border-color: #7ec97e;
	}
	.fbody {
		min-width: 0;
	}
	.fdesc {
		margin: 0;
		font-size: 0.8rem;
	}
	.ffix {
		margin: 0.1rem 0 0;
		font-size: 0.78rem;
		opacity: 0.8;
	}
	.floc {
		font-family: monospace;
		font-size: 0.7rem;
		opacity: 0.6;
	}
	.filter-row {
		display: flex;
		justify-content: flex-end;
		margin: 4px 0 8px;
	}
	.project-filter {
		border: 1px solid var(--border);
		border-radius: 8px;
		background: var(--bg-panel);
		color: var(--fg);
		padding: 4px 6px;
		font-size: 12px;
		max-width: 200px;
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
	.head .tabs {
		margin-left: auto;
		display: flex;
		gap: 4px;
	}
	.tabs .tab {
		border: 1px solid var(--border, #333);
		border-radius: 999px;
		background: none;
		color: var(--fg-muted);
		font-size: 0.75rem;
		padding: 0.15rem 0.8rem;
		cursor: pointer;
	}
	.tabs .tab.active {
		color: var(--accent, #6c93ff);
		border-color: var(--accent, #6c93ff);
	}
	.stages {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		margin-bottom: 0.5rem;
	}
	.stage-check,
	.check {
		display: flex;
		align-items: center;
		gap: 0.4rem;
		font-size: 0.78rem;
		cursor: pointer;
	}
	.stage-check code {
		opacity: 0.5;
		font-size: 0.68rem;
	}
	.check input,
	.stage-check input {
		accent-color: var(--accent, #6c93ff);
	}
	.stage {
		border-top: 1px solid var(--border, #333);
		margin-top: 0.5rem;
		padding-top: 0.4rem;
	}
	.stage-head {
		display: flex;
		align-items: baseline;
		gap: 0.5rem;
		flex-wrap: wrap;
	}
	.schip {
		font-size: 0.68rem;
		padding: 0.05rem 0.45rem;
		border-radius: 999px;
		border: 1px solid;
		text-transform: lowercase;
		flex-shrink: 0;
	}
	.schip[data-st='ok'] {
		color: #7ec97e;
		border-color: #7ec97e;
	}
	.schip[data-st='warn'] {
		color: #e8b34b;
		border-color: #e8b34b;
	}
	.schip[data-st='fail'],
	.schip[data-st='timeout'] {
		color: #e06c6c;
		border-color: #e06c6c;
	}
	.schip[data-st='skipped'] {
		color: var(--fg-muted);
		border-color: var(--border, #333);
	}
	.schip[data-st='running'] {
		color: var(--accent, #6c93ff);
		border-color: var(--accent, #6c93ff);
	}
	.stage-label {
		font-size: 0.8rem;
		font-family: monospace;
	}
	.stage-detail {
		font-size: 0.72rem;
		opacity: 0.6;
		word-break: break-all;
	}
	.tail {
		margin-top: 0.3rem;
	}
	.tail summary {
		font-size: 0.72rem;
		cursor: pointer;
		opacity: 0.7;
	}
	.tail pre {
		font-size: 0.68rem;
		background: var(--bg-main, #111);
		border: 1px solid var(--border, #333);
		border-radius: 4px;
		padding: 0.4rem;
		overflow-x: auto;
		max-height: 16rem;
	}
</style>