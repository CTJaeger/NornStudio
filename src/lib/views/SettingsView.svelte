<script lang="ts">
/**
 * Settings view (0.32.0 rework): a sectioned page. Internal nav sidebar with
 * the eight sections, a header holding the search and the single autosave
 * indicator, and one section component per nav entry. Module settings render
 * in the section their manifest declares; the Modules page keeps the
 * on/off switches (see ModulesSection).
 */
import { tick } from 'svelte';
import { settings } from '../stores/settings.svelte';
import { t } from '../i18n';
import { SECTIONS, searchIndex, type SectionId } from '../components/settings/settingsSections';
import GeneralSection from '../components/settings/GeneralSection.svelte';
import AiModelsSection from '../components/settings/AiModelsSection.svelte';
import ToolsPermissionsSection from '../components/settings/ToolsPermissionsSection.svelte';
import IntegrationsSection from '../components/settings/IntegrationsSection.svelte';
import WorkspaceSection from '../components/settings/WorkspaceSection.svelte';
import AgentsRulesSection from '../components/settings/AgentsRulesSection.svelte';
import ModulesSection from '../components/settings/ModulesSection.svelte';
import AboutSection from '../components/settings/AboutSection.svelte';

let active = $state<SectionId>('general');
let query = $state('');

const searching = $derived(query.trim().length > 0);
const results = $derived(
	searching
		? searchIndex().filter((e) => {
				const q = query.trim().toLowerCase();
				return (
					e.label.toLowerCase().includes(q) || (e.hint ?? '').toLowerCase().includes(q)
				);
			})
		: []
);

let contentEl = $state<HTMLDivElement | null>(null);

/** "Saved" is only true once something was saved: an untouched page shows
 *  no state. */
let touched = $state(false);
$effect(() => {
	if (settings.saveState !== 'saved') touched = true;
});

/** `label`: the row a search hit stands for; it scrolls into sight and
 *  lights up briefly, so the section is not all the user gets. */
function goTo(section: SectionId, label?: string): void {
	active = section;
	query = '';
	if (label === undefined) return;
	void tick().then(() => {
		const hit = [...(contentEl?.querySelectorAll('.row .label') ?? [])].find(
			(el) => el.textContent?.trim() === label
		);
		const row = hit?.closest('.row');
		if (!row) return;
		row.scrollIntoView({ block: 'center' });
		try {
			row.animate([{ opacity: 0.35 }, { opacity: 1 }], { duration: 700 });
		} catch {
			// The row is in sight; the flash is only a help.
		}
	});
}
</script>

<div class="settings">
	<header class="top">
		<h1>{t('shell.settings')}</h1>
		<input
			class="search"
			type="search"
			placeholder={t('settings.searchPlaceholder')}
			aria-label={t('settings.searchPlaceholder')}
			bind:value={query}
		/>
		<span class="spacer"></span>
		{#if settings.saveState === 'saving'}
			<span class="save saving">{t('settings.saving')}</span>
		{:else if settings.saveState === 'failed'}
			<span class="save failed">✕ {t('settings.saveFailed')}</span>
		{:else if touched}
			<span class="save ok">✓ {t('settings.saved')}</span>
		{/if}
	</header>

	<div class="panes">
		<nav aria-label={t('shell.settings')}>
			{#each SECTIONS as s (s.id)}
				<button class:active={active === s.id && !searching} onclick={() => goTo(s.id)}>
					{t(s.titleKey)}
				</button>
			{/each}
		</nav>

		<div class="content" bind:this={contentEl}>
			{#if searching}
				{#if results.length === 0}
					<p class="no-results">{t('settings.noResults')}</p>
				{:else}
					<div class="results">
					{#each results as r, i (r.section + '|' + r.label + '|' + i)}
							<button type="button" class="result" onclick={() => goTo(r.section, r.label)}>
								<span class="result-label">{r.label}</span>
								<span class="result-section">{t(r.sectionTitleKey)}</span>
							</button>
						{/each}
					</div>
				{/if}
			{:else if active === 'general'}
				<GeneralSection />
			{:else if active === 'ai'}
				<AiModelsSection />
			{:else if active === 'tools'}
				<ToolsPermissionsSection />
			{:else if active === 'integrations'}
				<IntegrationsSection />
			{:else if active === 'workspace'}
				<WorkspaceSection />
			{:else if active === 'agents'}
				<AgentsRulesSection />
			{:else if active === 'modules'}
				<ModulesSection />
			{:else if active === 'about'}
				<AboutSection />
			{/if}
		</div>
	</div>
</div>

<style>
	.settings {
		display: flex;
		flex-direction: column;
		height: 100%;
		overflow: hidden;
	}
	.top {
		display: flex;
		align-items: center;
		gap: 12px;
		padding: 10px 20px;
		border-bottom: 1px solid var(--border);
		background: var(--bg-activity);
	}
	.top h1 {
		font-size: 14px;
		font-weight: 600;
		margin: 0;
	}
	.search {
		width: min(360px, 40vw);
	}
	.save {
		font-size: 11px;
		white-space: nowrap;
	}
	.save.ok {
		color: var(--fg-success);
	}
	.save.saving {
		color: var(--fg-muted);
	}
	.save.failed {
		color: var(--fg-error);
	}
	.panes {
		display: flex;
		flex: 1;
		min-height: 0;
	}
	nav {
		width: 190px;
		flex: none;
		border-right: 1px solid var(--border);
		padding: 10px 8px;
		display: flex;
		flex-direction: column;
		gap: 2px;
		overflow: auto;
	}
	/* The baseline button style (bordered 28px box) is wrong for nav rows. */
	nav button {
		height: auto;
		border: none;
		background: none;
		border-radius: 6px;
		padding: 7px 10px;
		font-size: 12px;
		text-align: left;
		color: var(--fg-muted);
	}
	nav button:hover {
		background: var(--bg-hover);
		color: var(--fg);
	}
	nav button.active {
		background: var(--bg-hover);
		color: var(--fg);
	}
	.content {
		flex: 1;
		min-width: 0;
		overflow: auto;
		padding: 20px 28px 32px;
	}
	.results {
		display: flex;
		flex-direction: column;
		gap: 4px;
		max-width: 560px;
	}
	.result {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 12px;
		height: auto;
		padding: 8px 12px;
		text-align: left;
	}
	.result-label {
		font-size: 13px;
	}
	.result-section {
		font-size: 11px;
		color: var(--fg-muted);
	}
	.no-results {
		font-size: 13px;
		color: var(--fg-muted);
	}
</style>