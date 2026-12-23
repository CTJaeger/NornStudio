<script lang="ts">
/**
 * Modules: the on/off switches only (0.32.0 rework). Grouped by the
 * manifest's group; versions live on About. Schema rows whose manifest did
 * not declare a section fall back to the module's card here, so third-party
 * manifests keep a home for their settings.
 */
import { settings } from '../../stores/settings.svelte';
import { allModules, isActive, isRequired } from '../../modules/registry';
import type { ModuleGroup, ModuleSettingSchema } from '../../modules/types';
import { t } from '../../i18n';
import { moduleName } from './settingsSections';
import SettingsSection from './SettingsSection.svelte';
import SettingGroup from './SettingGroup.svelte';
import SettingRow from './SettingRow.svelte';
import SchemaSetting from './SchemaSetting.svelte';
import Toggle from './Toggle.svelte';
import EmptyState from './EmptyState.svelte';

const GROUP_ORDER: ModuleGroup[] = ['core', 'workspace', 'agents', 'integrations'];
const GROUP_LABELS: Record<ModuleGroup, string> = {
	core: 'settings.groupCore',
	workspace: 'settings.groupWorkspace',
	agents: 'settings.groupAgents',
	integrations: 'settings.groupIntegrations'
};

function inlineSchemas(mod: { settingsSchema: ModuleSettingSchema[] }): ModuleSettingSchema[] {
	// Rows without a section — or with one this build does not know (a
	// hand-written manifest) — stay on the module's card, the same fallback
	// the search index uses.
	return mod.settingsSchema.filter((s) => s.section !== 'ai' && s.section !== 'integrations');
}

/** A manifest with a group outside the four known values (hand-written JS)
 *  must still render — unknown falls back to 'core' instead of vanishing. */
function groupOf(mod: { group?: ModuleGroup }): ModuleGroup {
	return mod.group !== undefined && GROUP_ORDER.includes(mod.group) ? mod.group : 'core';
}

const modules = $derived(allModules().filter((m) => !isRequired(m.id)));
const groups = $derived(
	GROUP_ORDER.map((group) => ({
		group,
		mods: modules.filter((m) => groupOf(m) === group)
	})).filter((g) => g.mods.length > 0)
);
</script>

<SettingsSection title={t('settings.modules')} subtitle={t('settings.modulesHint')}>
	{#if modules.length === 0}
		<EmptyState title={t('settings.modulesEmpty')} />
	{:else}
		{#each groups as g (g.group)}
			<SettingGroup label={t(GROUP_LABELS[g.group])}>
				{#each g.mods as mod (mod.id)}
					{@const schemas = isActive(mod) ? inlineSchemas(mod) : []}
					<SettingRow label={moduleName(mod)} hint={mod.description}>
						<Toggle
							checked={isActive(mod)}
							onchange={(v) => settings.setModuleActive(mod.id, v, mod.defaultActive)}
							label={moduleName(mod)}
						/>
					</SettingRow>
					{#each schemas as schema (schema.key)}
						<SchemaSetting moduleId={mod.id} {schema} />
					{/each}
				{/each}
			</SettingGroup>
		{/each}
	{/if}
</SettingsSection>