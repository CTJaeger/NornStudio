<script lang="ts">
/**
 * Rules page (Phase 5): every rule source on one page — the global agent
 * rules (~/.agents/AGENTS.md), the opened workspace's AGENTS.md/NORN.md and
 * each provider's instructions. File rows show what they contribute (chars,
 * truncation, read errors) and can be opened in the editor, created when
 * missing, and toggled per scope; provider instructions open the provider
 * manager (the single editor for the record).
 */
import { onMount } from 'svelte';
import { t } from '../i18n';
import {
	fsCreateFile,
	listDir,
	readTextFile,
	rulesGlobalEnsure,
	rulesGlobalPath,
	type RuleScopeReport
} from '../ipc';
import { chat } from '../stores/chat.svelte';
import { rules } from '../stores/rules.svelte';
import { ui } from '../stores/ui.svelte';
import { baseName, dirName, joinPath } from '../paths';
import ProviderManager from './ProviderManager.svelte';

/** Paths probed on mount that do not exist yet. */
let missing = $state<Set<string>>(new Set());
/** The global rules file path (from Rust; survives report failures). */
let globalPath = $state<string | null>(null);
let showProviders = $state(false);
/** The provider whose form the manager opens with. */
let editProviderId = $state<string | null>(null);

onMount(() => {
	chat.init();
	void init();
});

async function init(): Promise<void> {
	rulesGlobalPath()
		.then((p) => {
			globalPath = p;
			void probe([p]);
		})
		.catch(() => undefined);
}

// The project files are probed per project: the page stays open across a
// project switch.
$effect(() => {
	void probe(projectRulePaths());
});

// The page shows the report's numbers, so it loads the report itself: on
// mount (back from editing a rule file), on a project switch and on every
// toggle. Same inputs as the chat view sends.
$effect(() => {
	const instructions = rules.enabled.provider
		? (chat.activeProvider?.instructions ?? null)
		: null;
	void rules.refresh(ui.workspacePath, instructions);
});

/** The two project rule names, as direct children of the opened root. */
function projectRulePaths(): string[] {
	if (ui.workspacePath === null) return [];
	return [joinPath(ui.workspacePath, 'AGENTS.md'), joinPath(ui.workspacePath, 'NORN.md')];
}

/** Whether the file is there. The folder listing answers that; a file that
 *  exists but cannot be read as text is not "missing". Where the folder
 *  cannot be listed, reading the file decides. */
async function exists(path: string): Promise<boolean> {
	try {
		const listing = await listDir(dirName(path));
		const name = baseName(path);
		if (listing.entries.some((e) => !e.is_dir && e.name === name)) return true;
		// A complete listing without the name is the answer.
		if (!listing.truncated) return false;
	} catch {
		// Fall through to the read.
	}
	return readTextFile(path).then(
		() => true,
		() => false
	);
}

/** Probes the files; the report (chars/errors) is reactive separately. */
async function probe(paths: string[]): Promise<void> {
	if (paths.length === 0) return;
	const results = await Promise.all(paths.map(async (p) => ((await exists(p)) ? null : p)));
	const gone = results.filter((p): p is string => p !== null);
	missing = new Set([...[...missing].filter((p) => !paths.includes(p)), ...gone]);
}

function scopeReport(scope: 'global' | 'project' | 'provider'): RuleScopeReport | undefined {
	return rules.report?.scopes.find((s) => s.scope === scope);
}

async function openRule(path: string): Promise<void> {
	await ui.openFile(path);
}

/** Creates the file empty (race-free) and opens it; an already-existing
 *  file just opens. The global file goes through Rust's ensure, which also
 *  creates its folder: `~/.agents` is usually missing on a fresh machine,
 *  and a plain file create there failed, so the open that followed showed
 *  "cannot resolve path" (user report 2026-12-18). A create that really
 *  failed is shown instead of swallowed. */
async function createAndOpen(path: string): Promise<void> {
	try {
		const target =
			path === globalPath
				? await rulesGlobalEnsure()
				: await fsCreateFile(path).then(
						() => path,
						async (err: unknown) => {
							if (await readTextFile(path).then(() => true, () => false)) return path;
							throw err;
						}
					);
		missing = new Set([...missing].filter((p) => p !== path));
		await openRule(target);
	} catch (err) {
		ui.setStatus(String(err));
	}
}
</script>

<div class="rules">
	<header class="rules-head">
		<h1>{t('rules.title')}</h1>
	</header>
	<p class="rules-hint">{t('rules.hint')}</p>

	<!-- Global ---------------------------------------------------------------->
	<section class="scope">
		<h2>
			{t('chat.rules.scope.global')}
			<label class="scope-toggle">
				<input
					type="checkbox"
					checked={rules.enabled.global}
					onchange={(e) => rules.setScope('global', e.currentTarget.checked)}
				/>
				{t('rules.scopeOn')}
			</label>
			{#if rules.report && !rules.enabled.global}
				<span class="chip chip-off">{t('rules.scopeOff')}</span>
			{/if}
		</h2>
		{#if globalPath === null}
			<p class="row-error">{t('rules.pathUnknown')}</p>
		{:else}
			<div class="file-row">
				<span class="file-name">{globalPath}</span>
				{#if missing.has(globalPath)}
					<span class="chip chip-missing">{t('rules.missing')}</span>
					<button type="button" onclick={() => void createAndOpen(globalPath ?? '')}>
						{t('rules.create')}
					</button>
				{:else}
					<span class="file-state">
						{scopeReport('global')?.chars ?? 0} {t('rules.chars')}
						{#if scopeReport('global')?.truncated}
							<span class="chip chip-trunc">{t('chat.rules.truncated')}</span>
						{/if}
					</span>
					<button type="button" onclick={() => void openRule(globalPath ?? '')}>
						{t('rules.open')}
					</button>
				{/if}
				{#if scopeReport('global')?.error}
					<span class="row-error">{scopeReport('global')?.error}</span>
				{/if}
			</div>
		{/if}
	</section>

	<!-- Project --------------------------------------------------------------->
	<section class="scope">
		<h2>
			{t('chat.rules.scope.project')}
			<label class="scope-toggle">
				<input
					type="checkbox"
					checked={rules.enabled.project}
					onchange={(e) => rules.setScope('project', e.currentTarget.checked)}
				/>
				{t('rules.scopeOn')}
			</label>
			{#if rules.report && !rules.enabled.project}
				<span class="chip chip-off">{t('rules.scopeOff')}</span>
			{/if}
		</h2>
		{#if ui.workspacePath === null}
			<p class="rules-hint">{t('rules.noWorkspace')}</p>
		{:else}
			{#each projectRulePaths() as p (p)}
				{@const name = baseName(p)}
				<div class="file-row">
					<span class="file-name">{name}</span>
					<span class="file-path">{p}</span>
					{#if missing.has(p)}
						<span class="chip chip-missing">{t('rules.missing')}</span>
						<button type="button" onclick={() => void createAndOpen(p)}>{t('rules.create')}</button>
					{:else}
						<button type="button" onclick={() => void openRule(p)}>{t('rules.open')}</button>
					{/if}
				</div>
			{/each}
			{#if scopeReport('project')?.error}
				<p class="row-error">{scopeReport('project')?.error}</p>
			{/if}
		{/if}
	</section>

	<!-- Provider --------------------------------------------------------------->
	<section class="scope">
		<h2>
			{t('chat.rules.scope.provider')}
			<label class="scope-toggle">
				<input
					type="checkbox"
					checked={rules.enabled.provider}
					onchange={(e) => rules.setScope('provider', e.currentTarget.checked)}
				/>
				{t('rules.scopeOn')}
			</label>
			{#if rules.report && !rules.enabled.provider}
				<span class="chip chip-off">{t('rules.scopeOff')}</span>
			{/if}
		</h2>
		{#if chat.providers.length === 0}
			<p class="rules-hint">{t('chat.noProviders')}</p>
		{:else}
			{#each chat.providers as p (p.id)}
				<div class="file-row">
					<span class="file-name">{p.name}</span>
					<span class="file-state">
						{p.instructions?.trim() ? p.instructions.trim().slice(0, 90) : t('rules.noInstructions')}
					</span>
					<button
						type="button"
						onclick={() => {
							editProviderId = p.id;
							showProviders = true;
						}}>{t('rules.edit')}</button
					>
				</div>
			{/each}
		{/if}
	</section>
</div>

{#if showProviders}
	<ProviderManager editId={editProviderId} onclose={() => (showProviders = false)} />
{/if}

<style>
	.rules {
		height: 100%;
		overflow: auto;
		padding: 20px 24px;
		color: var(--fg);
	}
	.rules-head h1 {
		margin: 0;
		font-size: 18px;
		font-weight: 600;
	}
	.rules-hint {
		margin: 6px 0 0;
		font-size: 12px;
		color: var(--fg-muted);
		max-width: 640px;
	}
	.scope {
		margin-top: 22px;
		max-width: 760px;
	}
	.scope h2 {
		display: flex;
		align-items: center;
		gap: 10px;
		font-size: 13px;
		font-weight: 600;
		margin: 0 0 8px;
	}
	.scope-toggle {
		display: flex;
		align-items: center;
		gap: 5px;
		font-size: 11px;
		font-weight: 400;
		color: var(--fg-muted);
	}
	.file-row {
		display: flex;
		align-items: center;
		gap: 8px;
		padding: 6px 10px;
		border: 1px solid var(--border);
		border-radius: 8px;
		background: var(--bg-panel);
		margin-bottom: 6px;
		font-size: 12px;
		flex-wrap: wrap;
	}
	.file-name {
		font-weight: 500;
	}
	.file-path {
		color: var(--fg-muted);
		font-size: 11px;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		max-width: 320px;
	}
	.file-state {
		color: var(--fg-muted);
		font-size: 11px;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		max-width: 320px;
	}
	.file-row button {
		border: 1px solid var(--border);
		border-radius: 8px;
		background: var(--bg-panel);
		color: var(--fg);
		padding: 4px 9px;
		font-size: 11px;
		cursor: pointer;
	}
	.file-row button:hover {
		background: var(--bg-hover);
	}
	.chip {
		border: 1px solid var(--border);
		border-radius: 999px;
		padding: 2px 8px;
		font-size: 10px;
		color: var(--fg-muted);
		white-space: nowrap;
	}
	.chip-missing {
		color: var(--fg-error);
		border-color: var(--fg-error);
	}
	.chip-trunc {
		color: #e8b34b;
		border-color: #e8b34b;
	}
	.chip-off {
		opacity: 0.7;
	}
	.row-error {
		color: var(--fg-error);
		font-size: 11px;
		width: 100%;
	}
</style>