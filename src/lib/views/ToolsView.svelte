<script lang="ts">
/**
 * Local AI Tools view (Phase 1b): the scan report (discovered servers with
 * Connected status, models, "Use" for text tools) plus the registration
 * form for user-defined endpoints. Registered as module `core.tools` —
 * a main-surface module with a fixed activity-bar entry (like Chat).
 *
 * Scanning is on-demand (button) and optionally automatic (module settings:
 * scan on open, auto-rescan every minute while open). Everything the scan
 * touches is localhost defaults + registered URLs — see stores/tools.
 */
import { onMount } from 'svelte';
import { t } from '../i18n';
import type { DiscoveredTool } from '../ipc';
import ComfyWorkflows from '../components/tools/ComfyWorkflows.svelte';
import { settings } from '../stores/settings.svelte';
import {
	flavorForTool,
	toolDisplayName,
	tools,
	type RegisteredTool,
	type ToolFlavor
} from '../stores/tools.svelte';

/** Rescan cadence while the view stays open (auto-rescan setting). */
const RESCAN_INTERVAL_MS = 60_000;

onMount(() => {
	if (settings.getModuleValue('core.tools', 'scanOnOpen', true) === true) {
		void tools.scan();
	}
});

// The auto-rescan setting is watched, not read once in onMount: toggling it
// in Settings while the panel is open takes effect immediately. The effect
// cleanup clears the timer on toggle or view destroy.
$effect(() => {
	const auto = settings.getModuleValue('core.tools', 'autoRescan', false) === true;
	if (!auto) return;
	const timer = setInterval(() => void tools.scan(), RESCAN_INTERVAL_MS);
	return () => clearInterval(timer);
});

// -- host scan ---------------------------------------------------------------
let hostInput = $state('');

// -- registration form ------------------------------------------------------
let regName = $state('');
let regUrl = $state('');
let regFlavor = $state<ToolFlavor>('auto');

const FLAVORS: ToolFlavor[] = [
	'auto',
	'ollama',
	'llamacpp',
	'lmstudio',
	'openai',
	'comfyui',
	'a1111',
	'imagination'
];

function flavorLabel(flavor: ToolFlavor): string {
	return flavor === 'auto' ? t('tools.flavor.auto') : toolDisplayName(flavor);
}

function submitRegister(): void {
	if (tools.registerTool(regName, regUrl, regFlavor)) {
		regName = '';
		regUrl = '';
		regFlavor = 'auto';
	}
}

// -- formatting ---------------------------------------------------------------

/** The clock the "x ago" texts read: it ticks every minute, so they stay
 *  true while nothing else on the page changes. */
let now = $state(Date.now());
$effect(() => {
	const timer = setInterval(() => (now = Date.now()), 60_000);
	return () => clearInterval(timer);
});

/** The registration behind a found tool, if it has one. */
function registrationOf(baseUrl: string): RegisteredTool | undefined {
	const lower = baseUrl.toLowerCase();
	return tools.registered.find((r) => r.baseUrl.toLowerCase() === lower);
}

/** Human "x ago" for a timestamp; null passes through (never scanned). */
function ago(ts: number | null): string | null {
	if (ts === null) return null;
	const minutes = Math.max(0, Math.floor((now - ts) / 60_000));
	if (minutes < 1) return t('tools.justNow');
	if (minutes < 60) return t('tools.minAgo').replace('{n}', String(minutes));
	const hours = Math.floor(minutes / 60);
	if (hours < 24) return t('tools.hourAgo').replace('{n}', String(hours));
	return t('tools.dayAgo').replace('{n}', String(Math.floor(hours / 24)));
}

function lastScanInfo(): string {
	if (tools.lastScanAt === null) return t('tools.neverScanned');
	return t('tools.scannedInfo')
		.replace('{n}', String(tools.lastProbed ?? 0))
		.replace('{when}', ago(tools.lastScanAt) ?? '');
}

function offlineBadge(reg: RegisteredTool): string {
	const seen = tools.lastSeen[reg.baseUrl];
	return seen !== undefined
		? t('tools.lastSeen').replace('{when}', ago(seen) ?? '')
		: t('tools.notFound');
}
</script>

<div class="tools">
	<!-- One tool row — shared by the scan list and the host-scan results
	     (2026-12-07: host scan lists what it found for one-click Register). -->
	{#snippet toolRow(tool: DiscoveredTool)}
		{@const reg = registrationOf(tool.base_url)}
		<div class="row">
			<div class="row-main">
				<div class="row-title">
					<span class="name">{toolDisplayName(tool.tool)}</span>
					<span class="badge connected">{t('tools.connected')}</span>
					{#if tool.capability === 'image'}
						<span class="badge">{t('tools.imageTool')}</span>
					{/if}
					{#if tool.auth_required}
						<span class="badge auth">{t('tools.authRequired')}</span>
					{/if}
				</div>
				<div class="url">{tool.base_url}</div>
				{#if tool.detail}
					<div class="detail">{tool.detail}</div>
				{/if}
				{#if tool.capability === 'text'}
					<div class="models">
						{#if tool.models.length > 0}
							{#each tool.models.slice(0, 6) as model (model)}
								<span class="chip">{model}</span>
							{/each}
							{#if tool.models.length > 6}
								<span class="chip">+{tool.models.length - 6}</span>
							{/if}
						{:else}
							<span class="muted">{t('tools.noModels')}</span>
						{/if}
					</div>
				{:else if tool.models.length > 0}
					<div class="models">
						{#each tool.models.slice(0, 6) as model (model)}
							<span class="chip" title={model}>{model}</span>
						{/each}
						{#if tool.models.length > 6}
							<span class="chip" title={tool.models.slice(6).join('\n')}
								>+{tool.models.length - 6}</span
							>
						{/if}
					</div>
				{/if}
				{#if tool.tool === 'comfyui' && !tool.auth_required}
					<ComfyWorkflows base={tool.base_url} />
				{/if}
			</div>
			<div class="row-actions">
				<!-- Registering a discovered tool persists it: the scan
				     keeps probing it and an offline row (with last-seen)
				     replaces it when the tool dies. Hidden once it is in
				     the list. -->
				{#if reg}
					<!-- A registered tool can go while it answers too, not only
					     once it is offline. -->
					<button class="remove" onclick={() => tools.removeTool(reg.id)}>
						{t('tools.remove')}
					</button>
				{:else}
					<button
						class="keep"
						onclick={() =>
							tools.registerTool(
								toolDisplayName(tool.tool),
								tool.base_url,
								flavorForTool(tool.tool)
							)}
					>
						{t('tools.register')}
					</button>
				{/if}
				{#if tool.capability === 'text'}
					{#if tools.isInChat(tool)}
						<!-- Already a provider: the row must say so instead of
						     offering "Use" again. -->
						<button class="use" disabled title={t('tools.inChatHint')}>
							{t('tools.inChat')}
						</button>
					{:else}
						<!-- A text tool without models would create a provider
						     with an empty model — the row already shows why the
						     button is disabled. -->
						<button
							class="use"
							disabled={tool.models.length === 0}
							title={tool.models.length === 0 ? t('tools.noModels') : undefined}
							onclick={() => void tools.useTool(tool)}
						>
							{t('tools.use')}
						</button>
					{/if}
				{/if}
			</div>
		</div>
	{/snippet}

	<header class="head">
		<div class="head-text">
			<h1>{t('tools.title')}</h1>
			<p class="sub">{lastScanInfo()}</p>
		</div>
		<button onclick={() => void tools.scan()} disabled={tools.scanning}>
			{tools.scanning ? t('tools.scanning') : t('tools.rescan')}
		</button>
	</header>

	<div class="list">
		{#each tools.tools as tool (tool.base_url)}
			{@render toolRow(tool)}
		{/each}

		{#each tools.offlineRegistered as reg (reg.id)}
			<div class="row offline">
				<div class="row-main">
					<div class="row-title">
						<span class="name">{reg.name}</span>
						<span class="badge off">{offlineBadge(reg)}</span>
					</div>
					<div class="url">{reg.baseUrl}</div>
				</div>
				<button class="remove" onclick={() => tools.removeTool(reg.id)}>{t('tools.remove')}</button>
			</div>
		{/each}

		{#if tools.tools.length === 0 && tools.offlineRegistered.length === 0}
			<p class="hint">
				{t('tools.empty')}<br />{t('tools.emptyHint')}
			</p>
		{/if}
	</div>

	<section class="hostscan">
		<h2>{t('tools.scanHost')}</h2>
		<p class="hint">{t('tools.scanHostHint')}</p>
		<form
			onsubmit={(e) => {
				e.preventDefault();
				void tools.scanHost(hostInput);
			}}
		>
			<label class="field">
				<input
					type="text"
					bind:value={hostInput}
					placeholder={t('tools.hostPlaceholder')}
					maxlength="256"
				/>
			</label>
			<button type="submit" disabled={tools.scanningHost}>
				{tools.scanningHost ? t('tools.scanning') : t('tools.hostScan')}
			</button>
		</form>
		{#if tools.hostScannedFor !== null}
			<p class="hint">
				{tools.hostResults.length > 0
					? t('tools.hostFound').replace('{host}', tools.hostScannedFor)
					: t('tools.hostNone').replace('{host}', tools.hostScannedFor)}
			</p>
			{#each tools.hostResults as tool (tool.base_url)}
				<div class="host-row">
					{@render toolRow(tool)}
				</div>
			{/each}
		{/if}
	</section>

	<section class="register">
		<h2>{t('tools.register')}</h2>
		<p class="hint">{t('tools.registerHint')}</p>
		<form
			onsubmit={(e) => {
				e.preventDefault();
				submitRegister();
			}}
		>
			<label class="field">
				<span>{t('tools.toolName')}</span>
				<input type="text" bind:value={regName} maxlength="64" />
			</label>
			<label class="field">
				<span>{t('tools.toolUrl')}</span>
				<input type="text" bind:value={regUrl} placeholder="http://192.168.1.10:11434" />
			</label>
			<label class="field">
				<span>{t('tools.toolFlavor')}</span>
				<select bind:value={regFlavor}>
					{#each FLAVORS as flavor (flavor)}
						<option value={flavor}>{flavorLabel(flavor)}</option>
					{/each}
				</select>
			</label>
			<button type="submit">{t('tools.register')}</button>
		</form>
	</section>
</div>

<style>
	.tools {
		display: flex;
		flex-direction: column;
		height: 100%;
		overflow: hidden;
	}
	.head {
		display: flex;
		align-items: center;
		gap: 12px;
		padding: 12px 16px;
		border-bottom: 1px solid var(--border);
	}
	.head-text {
		flex: 1;
		min-width: 0;
	}
	.head h1 {
		margin: 0;
		font-size: 16px;
		font-weight: 600;
	}
	.sub {
		margin: 2px 0 0;
		font-size: 12px;
		color: var(--fg-muted);
	}
	.list {
		flex: 1;
		overflow: auto;
		padding: 8px 16px;
		display: flex;
		flex-direction: column;
		gap: 8px;
	}
	.row {
		display: flex;
		align-items: center;
		gap: 12px;
		padding: 10px 12px;
		border: 1px solid var(--border);
		border-radius: 8px;
		background: var(--bg-panel);
	}
	.row.offline {
		opacity: 0.75;
	}
	.row-main {
		flex: 1;
		min-width: 0;
		display: flex;
		flex-direction: column;
		gap: 4px;
	}
	.row-title {
		display: flex;
		align-items: center;
		gap: 8px;
		flex-wrap: wrap;
	}
	.name {
		font-weight: 600;
		font-size: 13px;
	}
	.badge {
		font-size: 10px;
		padding: 1px 7px;
		border-radius: 999px;
		border: 1px solid var(--border);
		color: var(--fg-muted);
		white-space: nowrap;
	}
	.badge.connected {
		color: var(--fg-success);
		border-color: var(--fg-success);
	}
	.badge.auth {
		color: var(--fg-error);
		border-color: var(--fg-error);
	}
	.badge.off {
		color: var(--fg-muted);
	}
	.url {
		font-family: var(--mono, monospace);
		font-size: 11px;
		color: var(--fg-muted);
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.detail {
		font-size: 11px;
		color: var(--fg-muted);
	}
	.models {
		display: flex;
		flex-wrap: wrap;
		gap: 4px;
	}
	.chip {
		font-size: 10px;
		font-family: var(--mono, monospace);
		padding: 1px 6px;
		border-radius: 4px;
		background: var(--bg-hover);
		color: var(--fg);
		max-width: 220px;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.muted {
		font-size: 11px;
		color: var(--fg-muted);
	}
	.row-actions {
		display: flex;
		align-items: center;
		gap: 8px;
		flex-shrink: 0;
	}
	.use,
	.keep,
	.remove {
		flex-shrink: 0;
		font-size: 12px;
	}
	.hint {
		color: var(--fg-muted);
		font-size: 12px;
		margin: 4px 0;
	}
	.register,
	.hostscan {
		border-top: 1px solid var(--border);
		padding: 12px 16px;
	}
	.register h2,
	.hostscan h2 {
		margin: 0 0 4px;
		font-size: 13px;
		font-weight: 600;
	}
	.host-row {
		margin-top: 8px;
	}
	.register form,
	.hostscan form {
		display: flex;
		align-items: flex-end;
		gap: 8px;
		flex-wrap: wrap;
		margin-top: 8px;
	}
	.field {
		display: flex;
		flex-direction: column;
		gap: 3px;
		font-size: 11px;
		color: var(--fg-muted);
		min-width: 160px;
		flex: 1;
	}
	.field input,
	.field select {
		width: 100%;
	}
</style>