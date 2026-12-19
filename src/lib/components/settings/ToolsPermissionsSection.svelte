<script lang="ts">
/**
 * Tools & Permissions: the two global opt-outs for what the model may reach
 * outside the conversation. Command tools carry the "Asks every time" badge
 * so the risky one stands out instead of hiding in a hint.
 */
import { settings } from '../../stores/settings.svelte';
import { t } from '../../i18n';
import SettingsSection from './SettingsSection.svelte';
import SettingGroup from './SettingGroup.svelte';
import SettingRow from './SettingRow.svelte';
import Toggle from './Toggle.svelte';
import SearchServices from './SearchServices.svelte';
</script>

<SettingsSection
	title={t('settings.toolsPermissions')}
	subtitle={t('settings.toolsPermissionsHint')}
>
	<SettingGroup>
		<SettingRow label={t('settings.webTools')} hint={t('settings.webToolsHint')}>
			<Toggle
				checked={settings.webTools}
				onchange={(v) => settings.setWebTools(v)}
				label={t('settings.webTools')}
			/>
		</SettingRow>
		<SettingRow label={t('settings.faultsToModel')} hint={t('settings.faultsToModelHint')}>
			<Toggle
				checked={settings.faultsToModel}
				onchange={(v) => settings.setFaultsToModel(v)}
				label={t('settings.faultsToModel')}
			/>
		</SettingRow>
		<SettingRow
			label={t('settings.commandTools')}
			hint={t('settings.commandToolsHint')}
			badge={t('settings.asksEveryTime')}
			badgeTone="warn"
		>
			<Toggle
				checked={settings.commandTools}
				onchange={(v) => settings.setCommandTools(v)}
				label={t('settings.commandTools')}
			/>
		</SettingRow>
		<SettingRow label={t('settings.sshTargets')} hint={t('settings.sshTargetsHint')}>
			<Toggle
				checked={settings.sshTargets}
				onchange={(v) => settings.setSshTargets(v)}
				label={t('settings.sshTargets')}
			/>
		</SettingRow>
	</SettingGroup>
	{#if settings.webTools}
		<SearchServices />
	{/if}
</SettingsSection>