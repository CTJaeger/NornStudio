<script lang="ts">
/**
 * General: the appearance selects and the notification switch — the page's
 * "how the app looks and when it gets your attention" half.
 */
import {
	settings,
	type ThemeMode,
	type LanguageMode,
	type ChatTextSize
} from '../../stores/settings.svelte';
import { open, save } from '@tauri-apps/plugin-dialog';
import { t } from '../../i18n';
import { backupRead, backupWrite } from '../../ipc';
import { missingSettings, settingsForBackup } from '../../backup';
import { chat } from '../../stores/chat.svelte';
import { ui } from '../../stores/ui.svelte';
import SettingsSection from './SettingsSection.svelte';
import SettingGroup from './SettingGroup.svelte';
import SettingRow from './SettingRow.svelte';
import Toggle from './Toggle.svelte';

const ZIP = [{ name: 'Norn Studio', extensions: ['zip'] }];
let working = $state(false);

async function backUp(): Promise<void> {
	const day = new Date().toISOString().slice(0, 10);
	const path = await save({ defaultPath: `norn-backup-${day}.zip`, filters: ZIP });
	if (typeof path !== 'string') return;
	working = true;
	try {
		const done = await backupWrite(
			path,
			settingsForBackup((key) => localStorage.getItem(key))
		);
		ui.setStatus(t('settings.backupDone').replace('{n}', () => String(done.conversations)));
	} catch (err) {
		ui.setStatus(`${t('settings.backupFailed')}: ${String(err)}`);
	} finally {
		working = false;
	}
}

/** Only adds: chats the history lacks, files and settings this computer
 *  does not have. Settings are read at start, so new ones need a reload. */
async function addFromBackup(): Promise<void> {
	const path = await open({ multiple: false, filters: ZIP });
	if (typeof path !== 'string') return;
	working = true;
	try {
		const backup = await backupRead(path);
		const chats = await chat.addFromBackup(backup.conversations);
		if (chats === null) {
			ui.setStatus(t('settings.backupFailed'));
			return;
		}
		const settingsNew = missingSettings(
			backup.settings,
			(key) => localStorage.getItem(key) !== null
		);
		for (const [key, value] of settingsNew) localStorage.setItem(key, value);
		ui.setStatus(t('settings.restoreDone').replace('{n}', () => String(chats)));
		if (settingsNew.length > 0 || backup.added > 0) window.location.reload();
	} catch (err) {
		ui.setStatus(`${t('settings.backupFailed')}: ${String(err)}`);
	} finally {
		working = false;
	}
}
</script>

<SettingsSection title={t('settings.general')} subtitle={t('settings.generalHint')}>
	<SettingGroup label={t('settings.appearance')}>
		<SettingRow label={t('settings.theme')}>
			<span class="select-wrap">
				<select
					value={settings.theme}
					onchange={(e) => settings.setTheme(e.currentTarget.value as ThemeMode)}
				>
					<option value="system">{t('settings.theme.system')}</option>
					<option value="light">{t('settings.theme.light')}</option>
					<option value="dark">{t('settings.theme.dark')}</option>
				</select>
			</span>
		</SettingRow>

		<SettingRow label={t('settings.language')}>
			<span class="select-wrap">
				<select
					value={settings.language}
					onchange={(e) => settings.setLanguage(e.currentTarget.value as LanguageMode)}
				>
					<option value="system">{t('settings.language.system')}</option>
					<option value="en">English</option>
					<option value="de">Deutsch</option>
				</select>
			</span>
		</SettingRow>

		<SettingRow label={t('settings.chatTextSize')} hint={t('settings.chatTextSizeHint')}>
			<span class="select-wrap">
				<select
					value={settings.chatTextSize}
					onchange={(e) => settings.setChatTextSize(e.currentTarget.value as ChatTextSize)}
				>
					<option value="small">{t('settings.chatTextSize.small')}</option>
					<option value="normal">{t('settings.chatTextSize.normal')}</option>
					<option value="large">{t('settings.chatTextSize.large')}</option>
					<option value="xl">{t('settings.chatTextSize.xl')}</option>
				</select>
			</span>
		</SettingRow>

		<SettingRow label={t('settings.answerSymbols')} hint={t('settings.answerSymbolsHint')}>
			<Toggle
				checked={settings.answerSymbols}
				onchange={(v) => settings.setAnswerSymbols(v)}
				label={t('settings.answerSymbols')}
			/>
		</SettingRow>

		<SettingRow label={t('settings.chatReading')} hint={t('settings.chatReadingHint')}>
			<Toggle
				checked={settings.chatReading}
				onchange={(v) => settings.setChatReading(v)}
				label={t('settings.chatReading')}
			/>
		</SettingRow>

		<SettingRow label={t('settings.answerFrame')} hint={t('settings.answerFrameHint')}>
			<Toggle
				checked={settings.answerFrame}
				onchange={(v) => settings.setAnswerFrame(v)}
				label={t('settings.answerFrame')}
			/>
		</SettingRow>
	</SettingGroup>

	<SettingGroup label={t('settings.notificationsGroup')}>
		<SettingRow label={t('settings.notifications')} hint={t('settings.notificationsHint')}>
			<Toggle
				checked={settings.notifications}
				onchange={(v) => settings.setNotifications(v)}
				label={t('settings.notifications')}
			/>
		</SettingRow>
	</SettingGroup>

	<SettingGroup label={t('settings.backupGroup')}>
		<SettingRow label={t('settings.backup')}>
			<button type="button" disabled={working} onclick={() => void backUp()}>
				{t('settings.backupSave')}
			</button>
		</SettingRow>
		<!-- Not while an answer runs: its save and the added chats would cross. -->
		<SettingRow label={t('settings.restore')}>
			<button
				type="button"
				disabled={working || chat.runningCount > 0}
				onclick={() => void addFromBackup()}
			>
				{t('settings.restoreOpen')}
			</button>
		</SettingRow>
	</SettingGroup>
</SettingsSection>