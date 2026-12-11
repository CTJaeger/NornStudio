<script lang="ts">
/**
 * Settings view: General (theme, language) and Modules (activate/deactivate +
 * schema-driven config forms). The Modules section renders purely from module
 * manifests — adding a module needs zero changes here.
 */
import { settings, type ThemeMode, type LanguageMode, type ChatTextSize } from '../stores/settings.svelte';
import { allModules, isActive } from '../modules/registry';
import type { ModuleSettingSchema } from '../modules/types';
import { t } from '../i18n';

// The settings module is the shell's own entry point and always active,
// so it is not offered as a toggleable module here.
const modules = $derived(allModules().filter((m) => m.id !== 'core.settings'));

function onSettingChange(moduleId: string, schema: ModuleSettingSchema, raw: string): void {
	let value: string | boolean | number = raw;
	if (schema.type === 'boolean') value = raw === 'true';
	if (schema.type === 'number') {
		const n = Number(raw);
		if (Number.isNaN(n)) return; // ignore invalid numeric input until valid
		value = n;
	}
	settings.setModuleValue(moduleId, schema.key, value);
}

function currentValue(moduleId: string, schema: ModuleSettingSchema): string {
	const v = settings.getModuleValue(moduleId, schema.key, schema.default);
	return String(v);
}
</script>

<div class="settings">
	<h2>{t('settings.general')}</h2>

	<div class="field">
		<label for="theme-select">{t('settings.theme')}</label>
		<span class="select-wrap">
			<select
				id="theme-select"
				value={settings.theme}
				onchange={(e) => settings.setTheme(e.currentTarget.value as ThemeMode)}
			>
				<option value="system">{t('settings.theme.system')}</option>
				<option value="light">{t('settings.theme.light')}</option>
				<option value="dark">{t('settings.theme.dark')}</option>
			</select>
		</span>
	</div>

	<div class="field">
		<label for="lang-select">{t('settings.language')}</label>
		<span class="select-wrap">
			<select
				id="lang-select"
				value={settings.language}
				onchange={(e) => settings.setLanguage(e.currentTarget.value as LanguageMode)}
			>
				<option value="system">{t('settings.language.system')}</option>
				<option value="en">English</option>
				<option value="de">Deutsch</option>
			</select>
		</span>
	</div>

	<div class="field">
		<label for="chat-text-size">{t('settings.chatTextSize')}</label>
		<span class="select-wrap">
			<select
				id="chat-text-size"
				value={settings.chatTextSize}
				onchange={(e) => settings.setChatTextSize(e.currentTarget.value as ChatTextSize)}
			>
				<option value="small">{t('settings.chatTextSize.small')}</option>
				<option value="normal">{t('settings.chatTextSize.normal')}</option>
				<option value="large">{t('settings.chatTextSize.large')}</option>
				<option value="xl">{t('settings.chatTextSize.xl')}</option>
			</select>
		</span>
		<p class="hint">{t('settings.chatTextSizeHint')}</p>
	</div>

	<!-- Web tools (Phase 1d): the global opt-out. Off removes web_search/
	     web_fetch from EVERY conversation; the per-conversation toggle in the
	     chat bar can only narrow further. -->
	<div class="field">
		<label class="toggle">
			<input
				type="checkbox"
				checked={settings.webTools}
				onchange={(e) => settings.setWebTools(e.currentTarget.checked)}
			/>
			<span>{t('settings.webTools')}</span>
		</label>
		<p class="hint">{t('settings.webToolsHint')}</p>
	</div>

	<!-- Command tools (Phase 1f): the global opt-out, same narrowing rule as
	     web tools. Off removes run_command from EVERY conversation; the
	     per-conversation toggle in the chat bar can only narrow further. -->
	<div class="field">
		<label class="toggle">
			<input
				type="checkbox"
				checked={settings.commandTools}
				onchange={(e) => settings.setCommandTools(e.currentTarget.checked)}
			/>
			<span>{t('settings.commandTools')}</span>
		</label>
		<p class="hint">{t('settings.commandToolsHint')}</p>
	</div>

	<h2>{t('settings.modules')}</h2>
	<p class="hint">{t('settings.modulesHint')}</p>

	{#each modules as mod (mod.id)}
		<section class="module">
			<header>
				<div>
					<strong>{mod.name}</strong>
					<span class="muted"> v{mod.version}</span>
					<p class="desc">{mod.description}</p>
				</div>
				<label class="toggle">
					<input
						type="checkbox"
						checked={isActive(mod)}
						onchange={(e) => settings.setModuleActive(mod.id, e.currentTarget.checked, mod.defaultActive)}
					/>
					<span>{isActive(mod) ? t('settings.active') : t('settings.inactive')}</span>
				</label>
			</header>

			{#if isActive(mod) && mod.settingsSchema.length > 0}
				<div class="schema">
					{#each mod.settingsSchema as schema (schema.key)}
						<div class="field">
							<label for="cfg-{mod.id}-{schema.key}">{schema.label}</label>
							{#if schema.type === 'boolean'}
								<span class="select-wrap">
									<select
										id="cfg-{mod.id}-{schema.key}"
										value={currentValue(mod.id, schema)}
										onchange={(e) => onSettingChange(mod.id, schema, e.currentTarget.value)}
									>
										<option value="true">true</option>
										<option value="false">false</option>
									</select>
								</span>
						{:else}
								<input
									id="cfg-{mod.id}-{schema.key}"
									type={schema.type === 'number' ? 'number' : 'text'}
									value={currentValue(mod.id, schema)}
									oninput={(e) => onSettingChange(mod.id, schema, e.currentTarget.value)}
								/>
							{/if}
							{#if schema.description}<p class="desc">{schema.description}</p>{/if}
						</div>
					{/each}
				</div>
			{/if}
		</section>
	{/each}
</div>

<style>
	.settings {
		max-width: 720px;
		padding: 24px;
		overflow: auto;
		height: 100%;
	}
	h2 {
		font-size: 15px;
		margin: 24px 0 12px;
	}
	h2:first-child {
		margin-top: 0;
	}
	.field {
		display: flex;
		flex-direction: column;
		gap: 4px;
		margin-bottom: 12px;
	}
	.field label {
		font-size: 12px;
		color: var(--fg-muted);
	}
	/* Selects keep the global baseline (app.css): height, padding and the
	   arrow live there; scoped overrides won and overlapped the arrow. */
	.field input {
		max-width: 260px;
		padding: 6px 8px;
		border: 1px solid var(--border);
		border-radius: 6px;
		background: var(--bg-panel);
		color: var(--fg);
		font-size: 13px;
	}
	.module {
		border: 1px solid var(--border);
		border-radius: 8px;
		padding: 12px 16px;
		margin-bottom: 12px;
		background: var(--bg-panel);
	}
	.module header {
		display: flex;
		justify-content: space-between;
		align-items: flex-start;
		gap: 12px;
	}
	.desc {
		font-size: 12px;
		color: var(--fg-muted);
		margin: 4px 0 0;
	}
	.muted {
		color: var(--fg-muted);
		font-size: 12px;
	}
	.toggle {
		display: flex;
		align-items: center;
		gap: 6px;
		font-size: 12px;
		cursor: pointer;
		flex-shrink: 0;
	}
	.schema {
		margin-top: 12px;
		padding-top: 12px;
		border-top: 1px solid var(--border);
	}
	.hint {
		font-size: 12px;
		color: var(--fg-muted);
		margin: 0 0 12px;
	}
</style>