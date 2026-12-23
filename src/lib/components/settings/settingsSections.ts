/**
 * The settings page's section list and the header search's flat index. One
 * source for both, so the nav and the search can never disagree about what
 * the sections are. Module-declared settings enter the index through their
 * manifest, so a new module stays searchable without touching this file.
 */
import { t } from '../../i18n';
import { allModules, isActive, isRequired } from '../../modules/registry';
import type { ModuleSettingSchema, ModuleSettingSection } from '../../modules/types';

export type SectionId =
	| 'general'
	| 'ai'
	| 'tools'
	| 'integrations'
	| 'workspace'
	| 'agents'
	| 'modules'
	| 'about';

export interface SectionDef {
	id: SectionId;
	titleKey: string;
}

export const SECTIONS: SectionDef[] = [
	{ id: 'general', titleKey: 'settings.general' },
	{ id: 'ai', titleKey: 'settings.aiModels' },
	{ id: 'tools', titleKey: 'settings.toolsPermissions' },
	{ id: 'integrations', titleKey: 'settings.integrations' },
	{ id: 'workspace', titleKey: 'settings.workspace' },
	{ id: 'agents', titleKey: 'settings.agentsRules' },
	{ id: 'modules', titleKey: 'settings.modules' },
	{ id: 'about', titleKey: 'settings.about' }
];

export interface SearchEntry {
	section: SectionId;
	sectionTitleKey: string;
	label: string;
	hint?: string;
}

export interface SchemaRow {
	moduleId: string;
	schema: ModuleSettingSchema;
}

/** The schema rows of every active module that declares this section — the
 *  rows the section renders and the search indexes, from one source. */
export function sectionSchemas(section: ModuleSettingSection): SchemaRow[] {
	return allModules()
		.filter((m) => isActive(m))
		.flatMap((m) =>
			m.settingsSchema
				.filter((s) => s.section === section)
				.map((s) => ({ moduleId: m.id, schema: s }))
		);
}

/** A module's name in the user's language (same rule as the app shell).
 *  Shared so the Modules page, About table and search index never disagree. */
export function moduleName(mod: { id: string; name: string }): string {
	const key = `module.${mod.id}`;
	const label = t(key);
	return label === key ? mod.name : label;
}

function titleKeyOf(id: SectionId): string {
	return SECTIONS.find((s) => s.id === id)?.titleKey ?? id;
}

/** Flat index over every settings row. Called during render, so a language
 *  switch re-translates the results on the next paint. */
export function searchIndex(): SearchEntry[] {
	const entries: SearchEntry[] = [];
	const add = (section: SectionId, label: string, hint?: string): void => {
		entries.push({ section, sectionTitleKey: titleKeyOf(section), label, hint });
	};

	add('general', t('settings.theme'));
	add('general', t('settings.language'));
	add('general', t('settings.chatTextSize'), t('settings.chatTextSizeHint'));
	add('general', t('settings.answerSymbols'), t('settings.answerSymbolsHint'));
	add('general', t('settings.chatReading'), t('settings.chatReadingHint'));
	add('general', t('settings.answerFrame'), t('settings.answerFrameHint'));
	add('general', t('settings.notifications'), t('settings.notificationsHint'));

	add('tools', t('settings.webTools'), t('settings.webToolsHint'));
	add('tools', t('settings.faultsToModel'), t('settings.faultsToModelHint'));
	add('tools', t('settings.searchServices'));
	add('tools', t('settings.commandTools'), t('settings.commandToolsHint'));
	add('tools', t('settings.sshTargets'), t('settings.sshTargetsHint'));

	add('ai', t('settings.localServers'), t('settings.localServersHint'));
	add('ai', t('settings.providers'), t('settings.providersHint'));
	add('integrations', moduleName({ id: 'core.github', name: 'GitHub' }), t('settings.githubHint'));
	add('integrations', t('mcp.title'));
	add('workspace', t('settings.workBase'), t('settings.workBaseHint'));

	for (const mod of allModules()) {
		// Inactive modules render no schema rows anywhere, so their settings
		// must not appear in search either; their name stays (the Modules
		// page shows the switch for inactive modules too).
		if (isActive(mod)) {
			for (const schema of mod.settingsSchema) {
				// The manifest declares where the row renders; without one it
				// stays on the module's card in the Modules page.
				const section: SectionId =
					schema.section === 'ai' || schema.section === 'integrations'
						? schema.section
						: 'modules';
				add(section, schema.label, schema.description);
			}
		}
		if (!isRequired(mod.id)) add('modules', moduleName(mod));
	}
	return entries;
}