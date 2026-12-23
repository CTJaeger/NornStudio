<script lang="ts">
/**
 * Skills library view (Phase 1c): group navigation rail + skill list +
 * preview pane. Registered as module `core.skills` — a main-surface module
 * with a fixed activity-bar entry (like Chat and the Tools).
 *
 * Sources (directories to walk, single Markdown files) are registered here.
 * Delivery is explicit: the user invokes a skill in chat with /name (skills
 * and their reference docs), and Rust assembles exactly those documents into
 * the system section — identical for every provider. The "available" toggle
 * gates /name resolution; a hidden skill never reaches a model. The view is
 * view-local state: every open rescans (bounded walk), so the library never
 * shows stale counts after files changed outside the app.
 */
import { onMount } from 'svelte';
import { open } from '@tauri-apps/plugin-dialog';
import { t } from '../i18n';
import { chat } from '../stores/chat.svelte';
import { ui } from '../stores/ui.svelte';
import { renderMarkdown } from '../markdown';
import { baseName } from '../paths';
import { externalHref } from '../links';
import {
	openExternalUrl,
	skillsAddSource,
	skillsRead,
	skillsRemoveSource,
	skillsScan,
	skillsSetEnabled,
	type SkillBody,
	type SkillEnableChange,
	type SkillEntry,
	type SkillsReport
} from '../ipc';

/** Group bucket literal the Rust scan emits for ungrouped skills. */
const UNGROUPED = 'Ungrouped';

let report = $state<SkillsReport | null>(null);
let busy = $state(false);
let search = $state('');
let sortMode = $state<'group' | 'name'>('group');
let selectedPath = $state<string | null>(null);
let activeGroup = $state<string | null>(null);
/** Groups collapsed in the list (group-sort mode only). */
let collapsed = $state<Set<string>>(new Set());
let preview = $state<SkillBody | null>(null);
let previewLoading = $state(false);

// The view is recreated on every open (view-local state), so it always
// rescans: the shell's startup scan prunes the registry but keeps no report
// for the view to reuse, and the counts must reflect files changed outside
// the app since the last scan.
/** A link in a skill document never navigates the window: only an http(s)
 *  address opens, in the system browser (as in the chat). */
function onLinkClick(e: MouseEvent): void {
	const anchor = (e.target as Element | null)?.closest('a');
	if (!anchor) return;
	e.preventDefault();
	const url = externalHref(anchor.getAttribute('href'));
	if (url) void openExternalUrl(url).catch((err: unknown) => ui.setStatus(String(err)));
}

onMount(() => {
	rescan();
});

// -- actions -------------------------------------------------------------------

/** Shared wrapper for every registry-changing action: run it, swap in the
 *  fresh report the command returns, surface failures in the status bar. */
async function applyChange(change: () => Promise<SkillsReport>): Promise<void> {
	busy = true;
	try {
		report = await change();
		// Keep the chat picker's slug set in sync: a toggle made here must be
		// visible to /name typed in the chat seconds later.
		chat.syncSkillSlugs(report);
	} catch (err) {
		ui.setStatus(`${t('skills.failed')}: ${String(err)}`);
	} finally {
		busy = false;
	}
}

function rescan(): void {
	void applyChange(() => skillsScan());
}

async function addDirectory(): Promise<void> {
	const picked = await open({
		directory: true,
		multiple: false,
		title: t('skills.addDirectory')
	});
	if (typeof picked !== 'string') return;
	await applyChange(() => skillsAddSource(picked, 'dir'));
}

async function addFile(): Promise<void> {
	const picked = await open({
		directory: false,
		multiple: false,
		title: t('skills.addFile'),
		filters: [{ name: 'Markdown', extensions: ['md', 'markdown'] }]
	});
	if (typeof picked !== 'string') return;
	await applyChange(() => skillsAddSource(picked, 'file'));
}

function removeSource(path: string): void {
	void applyChange(() => skillsRemoveSource(path));
}

/** A batch toggle — a group flip is one IPC call, not one per skill. */
function setEnabled(changes: SkillEnableChange[]): void {
	void applyChange(() => skillsSetEnabled(changes));
}

function toggleGroup(group: string): void {
	const members = (report?.skills ?? []).filter((s) => s.group === group);
	if (members.length === 0) return;
	const allEnabled = members.every((s) => s.enabled);
	setEnabled(members.map((s) => ({ path: s.path, enabled: !allEnabled })));
}

function toggleCollapsed(group: string): void {
	const next = new Set(collapsed);
	if (next.has(group)) next.delete(group);
	else next.add(group);
	collapsed = next;
}

// -- derived -------------------------------------------------------------------

const groups = $derived.by(() => {
	if (!report) return [];
	const byGroup = new Map<string, { total: number; active: number }>();
	for (const skill of report.skills) {
		const counts = byGroup.get(skill.group) ?? { total: 0, active: 0 };
		counts.total += 1;
		if (skill.enabled) counts.active += 1;
		byGroup.set(skill.group, counts);
	}
	return [...byGroup.entries()]
		.map(([group, counts]) => ({ group, ...counts }))
		.sort((a, b) => a.group.localeCompare(b.group));
});

// A group filter whose group is gone (its source was removed) would leave
// an empty list with nothing marked in the rail.
$effect(() => {
	if (activeGroup !== null && report !== null && !groups.some((g) => g.group === activeGroup)) {
		activeGroup = null;
	}
});

function groupLabel(group: string): string {
	return group === UNGROUPED ? t('skills.ungrouped') : group;
}

/** Skills matching the group filter + search, in the selected sort order. */
const visibleSkills = $derived.by(() => {
	if (!report) return [];
	let list = report.skills;
	if (activeGroup !== null) list = list.filter((s) => s.group === activeGroup);
	const query = search.trim().toLowerCase();
	if (query) {
		list = list.filter(
			(s) =>
				s.name.toLowerCase().includes(query) ||
				s.description.toLowerCase().includes(query)
		);
	}
	const sorted = [...list];
	if (sortMode === 'name') {
		sorted.sort((a, b) => a.name.localeCompare(b.name));
	} else {
		sorted.sort((a, b) =>
			a.group === b.group ? a.name.localeCompare(b.name) : a.group.localeCompare(b.group)
		);
	}
	return sorted;
});

/** Group headings for the list (group-sort mode): every group present in
 *  the visible skills, including collapsed ones (their heading stays, so
 *  they can be expanded again). */
const listGroups = $derived.by(() => {
	if (sortMode !== 'group') return [];
	const seen: string[] = [];
	for (const skill of visibleSkills) {
		if (!seen.includes(skill.group)) seen.push(skill.group);
	}
	return seen;
});

const selected = $derived(
	selectedPath === null ? null : (report?.skills.find((s) => s.path === selectedPath) ?? null)
);

/** The selected skill's reference documents: not library entries, but what
 *  chat can load from this skill's folder via /name. */
const selectedRefs = $derived(
	selected === null ? [] : (report?.refs.filter((r) => r.skill === selected.path) ?? [])
);

// -- preview -------------------------------------------------------------------

// Token-guarded like the shell's view loading: fast selection changes must
// not let an older read overwrite a newer one.
let previewToken = 0;
/** Only the path: every toggle swaps in a new report and with it a new
 *  `selected` object, which must not reload the preview from disk. */
const previewPath = $derived(selected?.path ?? null);
$effect(() => {
	const path = previewPath;
	const token = ++previewToken;
	preview = null;
	if (path === null) {
		previewLoading = false;
		return;
	}
	previewLoading = true;
	void skillsRead(path)
		.then((body) => {
			if (token !== previewToken) return;
			preview = body;
			previewLoading = false;
		})
		.catch((err: unknown) => {
			if (token !== previewToken) return;
			previewLoading = false;
			ui.setStatus(`${t('skills.previewFailed')}: ${String(err)}`);
		});
});
</script>

<div class="skills">
	{#snippet skillRow(s: SkillEntry)}
		<div class="skill-row" class:selected={selectedPath === s.path}>
			<button type="button" class="skill-select" onclick={() => (selectedPath = s.path)}>
				<span class="skill-name">
					{s.name}
					{#if !s.enabled}<span class="badge">{t('skills.state.off')}</span>{/if}
				</span>
				<span class="skill-desc">
					{s.description || t('skills.noDescription')}
				</span>
				{#if s.tags.length > 0}
					<span class="tags">
						{#each s.tags as tag (tag)}
							<span class="tag">{tag}</span>
						{/each}
					</span>
				{/if}
			</button>
			<button
				type="button"
				class="skill-toggle"
				aria-pressed={s.enabled}
				title={s.enabled ? t('skills.disable') : t('skills.enable')}
				onclick={() => setEnabled([{ path: s.path, enabled: !s.enabled }])}
			>
				{s.enabled ? t('skills.state.on') : t('skills.state.off')}
			</button>
		</div>
	{/snippet}

	<header class="toolbar">
		<h1>{t('skills.title')}</h1>
		<div class="actions">
			<button type="button" onclick={() => void addDirectory()} disabled={busy}>
				{t('skills.addDirectory')}
			</button>
			<button type="button" onclick={() => void addFile()} disabled={busy}>
				{t('skills.addFile')}
			</button>
			<button type="button" onclick={() => void rescan()} disabled={busy}>
				{t('skills.rescan')}
			</button>
		</div>
		<input
			class="search"
			type="search"
			placeholder={t('skills.search')}
			aria-label={t('skills.search')}
			bind:value={search}
		/>
		<label class="sort">
			{t('skills.sort')}
			<select bind:value={sortMode}>
				<option value="group">{t('skills.sort.group')}</option>
				<option value="name">{t('skills.sort.name')}</option>
			</select>
		</label>
	</header>

	{#if report && report.issues.length > 0}
		<div class="issues">
			<div class="issues-title">{t('skills.issuesTitle')}</div>
			<!-- Keyed by index: issue strings are not guaranteed unique. -->
			{#each report.issues as issue, i (i)}
				<div class="issue">{issue}</div>
			{/each}
		</div>
	{/if}

	<div class="body">
		<aside class="rail">
			<button
				type="button"
				class="rail-item"
				class:active={activeGroup === null}
				onclick={() => (activeGroup = null)}
			>
				<span class="rail-label">{t('skills.allSkills')}</span>
				<span class="rail-count">{report?.skills.length ?? 0}</span>
			</button>
			{#each groups as g (g.group)}
				<div class="rail-item" class:active={activeGroup === g.group}>
					<button
						type="button"
						class="rail-select"
						onclick={() => (activeGroup = activeGroup === g.group ? null : g.group)}
					>
						<span class="rail-label">{groupLabel(g.group)}</span>
						<span
							class="rail-count"
							title={t('skills.enabledCount')
								.replace('{active}', String(g.active))
								.replace('{total}', String(g.total))}
						>
							{g.active}/{g.total}
						</span>
					</button>
					<button
						type="button"
						class="rail-toggle"
						title={g.active === g.total ? t('skills.disable') : t('skills.enable')}
						onclick={() => toggleGroup(g.group)}
					>
						{g.active > 0 ? t('skills.state.on') : t('skills.state.off')}
					</button>
				</div>
			{/each}

			<div class="rail-section">
				<h2>{t('skills.sources')}</h2>
				{#each report?.sources ?? [] as src (src.path)}
					<div class="source-row" title={src.path}>
						<span class="source-info">
							<span class="source-name">
								{baseName(src.path.replace(/[\\/]+$/, '')) || src.path}
							</span>
							<span class="source-meta">
								{src.kind === 'dir' ? t('skills.kind.dir') : t('skills.kind.file')}
								· {src.skill_count}
								{#if src.stale}<span class="stale">{t('skills.stale')}</span>{/if}
							</span>
						</span>
						<button
							type="button"
							class="source-remove"
							title={t('skills.removeSource')}
							onclick={() => removeSource(src.path)}
						>
							×
						</button>
					</div>
				{:else}
					<div class="rail-empty">{t('skills.empty.noSources')}</div>
				{/each}
			</div>
		</aside>

		<section class="list" aria-label={t('skills.title')}>
			{#if !report || (report.sources.length === 0)}
				<div class="empty">{t('skills.empty.noSources')}</div>
			{:else if visibleSkills.length === 0}
				<div class="empty">{t('skills.empty.noSkills')}</div>
			{:else if sortMode === 'group'}
				{#each listGroups as group (group)}
					<div class="group-block">
						<button
							type="button"
							class="group-heading"
							aria-expanded={!collapsed.has(group)}
							onclick={() => toggleCollapsed(group)}
						>
							<svg
								class="chevron"
								class:collapsed={collapsed.has(group)}
								viewBox="0 0 24 24"
								width="14"
								height="14"
								fill="none"
								stroke="currentColor"
								stroke-width="2"
								stroke-linecap="round"
								stroke-linejoin="round"
							>
								<path d="M6 9l6 6 6-6" />
							</svg>
							<span class="group-title">{groupLabel(group)}</span>
						</button>
						{#if !collapsed.has(group)}
							{#each visibleSkills.filter((s) => s.group === group) as s (s.path)}
								{@render skillRow(s)}
							{/each}
						{/if}
					</div>
				{/each}
			{:else}
				{#each visibleSkills as s (s.path)}
					{@render skillRow(s)}
				{/each}
			{/if}
		</section>

		<section class="preview">
			{#if previewLoading}
				<div class="empty">{t('skills.loading')}</div>
			{:else if selected}
				<h2>{selected.name}</h2>
				<div class="preview-meta">
					<span>{groupLabel(selected.group)}</span>
					{#each selected.tags as tag (tag)}
						<span class="tag">{tag}</span>
					{/each}
				</div>
				<div class="preview-path" title={selected.path}>{selected.path}</div>
				{#if selectedRefs.length > 0}
					<div class="preview-refs">
						<span class="preview-refs-title">{t('skills.refsTitle')}</span>
						<div class="preview-refs-list">
							{#each selectedRefs as r (r.slug)}
								<span class="tag">/{r.slug}</span>
							{/each}
						</div>
					</div>
				{/if}
				{#if preview?.truncated}
					<div class="warn">{t('skills.truncated')}</div>
				{/if}
				{#if preview}
					<!-- Skill bodies are user-authored like chat markdown; the
					     renderer sanitizes before anything reaches the DOM. -->
					<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
					<div class="markdown" onclick={onLinkClick} onauxclick={onLinkClick}>
						{@html renderMarkdown(preview.body)}
					</div>
				{/if}
			{:else}
				<div class="empty">{t('skills.previewEmpty')}</div>
			{/if}
		</section>
	</div>
</div>

<style>
	.skills {
		display: flex;
		flex-direction: column;
		height: 100%;
		min-height: 0;
		background: var(--bg-main);
	}
	.toolbar {
		display: flex;
		align-items: center;
		gap: 10px;
		flex-wrap: wrap;
		padding: 10px 14px;
		border-bottom: 1px solid var(--border);
		background: var(--bg-panel);
	}
	.toolbar h1 {
		font-size: 15px;
		font-weight: 600;
		margin: 0;
	}
	.actions {
		display: flex;
		gap: 6px;
	}
	.toolbar button,
	.toolbar select {
		padding: 5px 10px;
		border: 1px solid var(--border);
		border-radius: 7px;
		background: var(--bg-main);
		color: var(--fg);
		cursor: pointer;
		font-size: 12px;
	}
	.toolbar button:disabled {
		opacity: 0.5;
		cursor: default;
	}
	.search {
		flex: 1;
		min-width: 140px;
		max-width: 320px;
		padding: 5px 10px;
		border: 1px solid var(--border);
		border-radius: 7px;
		background: var(--bg-main);
		color: var(--fg);
		font-size: 12px;
	}
	.sort {
		display: flex;
		align-items: center;
		gap: 6px;
		font-size: 12px;
		color: var(--fg-muted);
	}
	.issues {
		padding: 8px 14px;
		border-bottom: 1px solid var(--border);
		background: var(--bg-panel);
		font-size: 11px;
		color: var(--fg-error);
		max-height: 120px;
		overflow-y: auto;
	}
	.issues-title {
		font-weight: 600;
		margin-bottom: 2px;
	}
	.body {
		flex: 1;
		display: grid;
		grid-template-columns: 230px minmax(0, 1fr) minmax(280px, 360px);
		min-height: 0;
	}
	/* -- rail ---------------------------------------------------------------- */
	.rail {
		border-right: 1px solid var(--border);
		background: var(--bg-panel);
		overflow-y: auto;
		padding: 8px;
		display: flex;
		flex-direction: column;
		gap: 2px;
	}
	.rail-item {
		display: flex;
		align-items: center;
		border-radius: 7px;
	}
	.rail-item.active {
		background: var(--bg-hover);
	}
	.rail-select {
		flex: 1;
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 6px;
		padding: 6px 8px;
		border: none;
		border-radius: 7px;
		background: transparent;
		color: var(--fg);
		cursor: pointer;
		font-size: 12px;
		text-align: left;
		min-width: 0;
	}
	.rail-label {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.rail-count {
		font-size: 11px;
		color: var(--fg-muted);
		flex: none;
	}
	.rail-toggle {
		flex: none;
		margin-right: 4px;
		padding: 3px 7px;
		border: 1px solid var(--border);
		border-radius: 6px;
		background: var(--bg-main);
		color: var(--fg-muted);
		cursor: pointer;
		font-size: 10px;
	}
	.rail-section {
		margin-top: 14px;
		border-top: 1px solid var(--border);
		padding-top: 8px;
	}
	.rail-section h2 {
		font-size: 11px;
		font-weight: 600;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		color: var(--fg-muted);
		margin: 0 0 6px 8px;
	}
	.source-row {
		display: flex;
		align-items: center;
		gap: 4px;
		padding: 5px 8px;
		border-radius: 7px;
	}
	.source-row:hover {
		background: var(--bg-hover);
	}
	.source-info {
		flex: 1;
		min-width: 0;
		display: flex;
		flex-direction: column;
		gap: 1px;
	}
	.source-name {
		font-size: 12px;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.source-meta {
		font-size: 10px;
		color: var(--fg-muted);
	}
	.stale {
		color: var(--fg-error);
	}
	.source-remove {
		flex: none;
		width: 20px;
		height: 20px;
		border: none;
		border-radius: 5px;
		background: transparent;
		color: var(--fg-muted);
		cursor: pointer;
		font-size: 14px;
		line-height: 1;
	}
	.source-remove:hover {
		background: var(--bg-main);
		color: var(--fg-error);
	}
	.rail-empty {
		padding: 6px 8px;
		font-size: 11px;
		color: var(--fg-muted);
	}
	/* -- list ---------------------------------------------------------------- */
	.list {
		overflow-y: auto;
		padding: 8px;
		display: flex;
		flex-direction: column;
		gap: 4px;
		align-content: start;
	}
	.empty {
		padding: 24px 16px;
		color: var(--fg-muted);
		font-size: 13px;
		text-align: center;
	}
	.group-block {
		display: flex;
		flex-direction: column;
		gap: 4px;
	}
	.group-heading {
		display: flex;
		align-items: center;
		gap: 6px;
		padding: 6px 8px;
		border: none;
		border-radius: 7px;
		background: transparent;
		color: var(--fg);
		cursor: pointer;
		font-size: 12px;
		font-weight: 600;
		text-align: left;
	}
	.group-heading:hover {
		background: var(--bg-hover);
	}
	.chevron {
		transition: transform 0.12s ease;
	}
	.chevron.collapsed {
		transform: rotate(-90deg);
	}
	.skill-row {
		display: flex;
		align-items: stretch;
		gap: 6px;
		border: 1px solid var(--border);
		border-radius: 8px;
		background: var(--bg-panel);
	}
	.skill-row.selected {
		border-color: var(--accent);
	}
	.skill-select {
		flex: 1;
		min-width: 0;
		display: flex;
		flex-direction: column;
		gap: 3px;
		padding: 8px 10px;
		border: none;
		border-radius: 8px;
		background: transparent;
		color: var(--fg);
		cursor: pointer;
		text-align: left;
	}
	.skill-name {
		font-size: 13px;
		font-weight: 500;
		display: flex;
		align-items: center;
		gap: 6px;
	}
	.badge {
		font-size: 10px;
		font-weight: 400;
		color: var(--fg-muted);
		border: 1px solid var(--border);
		border-radius: 5px;
		padding: 0 5px;
	}
	.skill-desc {
		font-size: 11px;
		color: var(--fg-muted);
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.tags {
		display: flex;
		gap: 4px;
		flex-wrap: wrap;
	}
	.tag {
		font-size: 10px;
		color: var(--fg-muted);
		background: var(--bg-hover);
		border-radius: 5px;
		padding: 1px 6px;
	}
	.skill-toggle {
		flex: none;
		align-self: center;
		margin-right: 8px;
		padding: 4px 9px;
		border: 1px solid var(--border);
		border-radius: 6px;
		background: var(--bg-main);
		color: var(--fg-muted);
		cursor: pointer;
		font-size: 10px;
	}
	.skill-toggle[aria-pressed='true'] {
		color: var(--accent);
		border-color: var(--accent);
	}
	/* -- preview ------------------------------------------------------------- */
	.preview {
		border-left: 1px solid var(--border);
		background: var(--bg-panel);
		overflow-y: auto;
		padding: 14px;
	}
	.preview h2 {
		font-size: 15px;
		font-weight: 600;
		margin: 0 0 6px;
	}
	.preview-meta {
		display: flex;
		align-items: center;
		gap: 6px;
		flex-wrap: wrap;
		font-size: 11px;
		color: var(--fg-muted);
		margin-bottom: 4px;
	}
	.preview-path {
		font-size: 10px;
		color: var(--fg-muted);
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		margin-bottom: 10px;
	}
	.preview-refs {
		margin-bottom: 10px;
	}
	.preview-refs-title {
		display: block;
		font-size: 10px;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		color: var(--fg-muted);
		margin-bottom: 4px;
	}
	.preview-refs-list {
		display: flex;
		flex-wrap: wrap;
		gap: 4px;
	}
	.warn {
		font-size: 11px;
		color: var(--fg-error);
		margin-bottom: 8px;
	}
	.markdown {
		font-size: 12.5px;
		line-height: 1.55;
		overflow-wrap: break-word;
	}
	.markdown :global(h1),
	.markdown :global(h2),
	.markdown :global(h3) {
		font-size: 13px;
		margin: 12px 0 4px;
	}
	.markdown :global(p) {
		margin: 6px 0;
	}
	.markdown :global(pre) {
		background: var(--bg-main);
		border: 1px solid var(--border);
		border-radius: 6px;
		padding: 8px;
		overflow-x: auto;
		font-size: 11.5px;
	}
	.markdown :global(code) {
		font-size: 11.5px;
	}
	.markdown :global(ul),
	.markdown :global(ol) {
		padding-left: 18px;
		margin: 6px 0;
	}
</style>