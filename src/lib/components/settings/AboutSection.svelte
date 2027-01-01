<script lang="ts">
/**
 * About: the app version and the per-module version table — the version
 * numbers moved here when Modules became switches-only.
 */
import { onMount } from 'svelte';
import { t } from '../../i18n';
import { appInfo, openExternalUrl, type AppInfo } from '../../ipc';
import { settings } from '../../stores/settings.svelte';
import { update } from '../../stores/update.svelte';
import { progressLabel } from '../../installRules';
import { allModules } from '../../modules/registry';
import { moduleName } from './settingsSections';
import SettingsSection from './SettingsSection.svelte';
import SettingGroup from './SettingGroup.svelte';
import SettingRow from './SettingRow.svelte';
import Toggle from './Toggle.svelte';

let info = $state<AppInfo | null>(null);
onMount(() => {
	appInfo()
		.then((i) => (info = i))
		.catch(() => {});
});

const modules = $derived(allModules());
</script>

<SettingsSection title={t('settings.about')} subtitle={t('settings.aboutHint')}>
	<SettingGroup>
		{#if info}
			<SettingRow label={t('settings.appVersion')}>
				<span class="muted">{info.name} {info.version}</span>
			</SettingRow>
		{/if}
		<SettingRow label={t('settings.updateRow')}>
			{#if update.info?.newer}
				{@const found = update.info}
				<span class="muted">{t('settings.updateAvailable').replace('{v}', () => found.latest)}</span>
				{#if update.phase !== 'idle'}
					<!-- Downloading, or restarting into the new version. -->
					<span class="muted">
						{update.phase === 'downloading' && update.progress
							? progressLabel(update.progress)
							: t('settings.updateRestarting')}
					</span>
					{#if update.phase === 'downloading'}
						<button type="button" onclick={() => update.cancel()}>
							{t('settings.updateCancel')}
						</button>
					{/if}
				{:else if update.mode === 'installable'}
					{@const blocked = update.blockedBy}
					<button
						type="button"
						disabled={blocked !== null}
						title={blocked !== null ? t(blocked) : undefined}
						onclick={() => void update.install()}
					>
						{t('settings.updateInstall').replace('{v}', () => found.latest)}
					</button>
					{#if update.error}
						<span class="muted error">{t(update.error)}</span>
					{/if}
				{/if}
				<button type="button" onclick={() => void openExternalUrl(found.url)}>
					{t('settings.updateOpen')}
				</button>
			{:else}
				{#if update.info}
					<span class="muted">{t('settings.updateNone')}</span>
				{:else if update.failed}
					<span class="muted">{t('settings.updateFailed')}</span>
				{/if}
				<button type="button" disabled={update.checking} onclick={() => void update.check()}>
					{t('settings.updateCheckNow')}
				</button>
			{/if}
		</SettingRow>
		<SettingRow label={t('settings.updateAtStart')}>
			<Toggle
				checked={settings.updateCheck}
				onchange={(v) => settings.setUpdateCheck(v)}
				label={t('settings.updateAtStart')}
			/>
		</SettingRow>
	</SettingGroup>

	<SettingGroup label={t('settings.moduleVersions')}>
		{#each modules as mod (mod.id)}
			<SettingRow label={moduleName(mod)}>
				<span class="muted">v{mod.version}</span>
			</SettingRow>
		{/each}
	</SettingGroup>
</SettingsSection>

<style>
	.muted {
		font-size: 12px;
		color: var(--fg-muted);
	}
	.error {
		color: var(--fg-error);
	}
</style>