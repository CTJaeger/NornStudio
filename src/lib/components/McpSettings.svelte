<script lang="ts">
/**
 * MCP servers in the settings (0.32.0 rework). The config autosaves
 * debounced — there is no global save button anymore — while secrets keep an
 * explicit per-row save: they never enter mcp.json, they cannot be read back
 * here, so the moment they are typed is the moment they are committed to the
 * key store (`mcp:<name>`).
 */
import { onMount } from 'svelte';
import { invoke } from '@tauri-apps/api/core';
import { keySave, keyDelete, keyPresent } from '../ipc';
import { t } from '../i18n';
import { ui } from '../stores/ui.svelte';
import { settings } from '../stores/settings.svelte';
import Toggle from './settings/Toggle.svelte';
import EmptyState from './settings/EmptyState.svelte';

interface Server {
	name: string;
	enabled: boolean;
	kind: 'stdio' | 'http';
	command: string;
	args: string[];
	url: string;
}
interface Status {
	name: string;
	running: boolean;
	tools: string[];
	error: string | null;
}
interface Row extends Server {
	argsText: string;
	secretsText: string;
	hasSecrets: boolean;
	/** The name the config was loaded with: a renamed row migrates its
	 *  stored secrets from the old key to the new one. */
	origName: string;
	/** Set when the row is removed while a secrets write is still queued:
	 *  the captured row must not resurrect the deleted secrets key. */
	removed?: boolean;
}

/** Mirrors the Rust valid_name: letters, digits, - and _, at most 32. */
function validServerName(name: string): boolean {
	return name.length > 0 && name.length <= 32 && /^[A-Za-z0-9_-]+$/.test(name);
}

let rows = $state<Row[]>([]);
let status = $state<Record<string, Status>>({});
let busy = $state(false);
let message = $state('');
/** The config was read at least once — without it the empty state would
 *  flash for a moment on every visit, and a failed read must not let the
 *  autosave overwrite the config with an empty list. */
let loaded = $state(false);
let saveTimer: ReturnType<typeof setTimeout> | null = null;
/** A text field holds an edit that is not saved yet. Text is saved when the
 *  field is left, not while typing: a save probes the servers, and a
 *  half-typed command or address must not be started or called. */
let typed = false;
/** Every config write goes through one promise chain: an autosave and a
 *  remove() click must never interleave, or the removed server resurrects. */
let writing: Promise<void> = Promise.resolve();
/** Writes queued in the chain or running; the pagehide flush catches them
 *  even when the debounce timer no longer tracks any. */
let outstanding = 0;

/** The single writer: every write (autosave, remove, secrets) is one
 *  serialized chain link with exactly one indicator registration, so two
 *  writers never interleave and the indicator count never bottoms out. */
function writeConfig(): Promise<void> {
	settings.beginExternalWrite();
	outstanding++;
	writing = writing
		.then(() => saveConfig())
		.then((ok) => {
			settings.endExternalWrite(ok);
			outstanding--;
		})
		.catch(() => {
			settings.endExternalWrite(false);
			outstanding--;
		});
	return writing;
}

/** Secrets ride the same chain — and the same indicator accounting as config
 *  writes: a rename queued by an autosave must finish before fresh secrets
 *  land, and the header must not claim 'saved' while one is queued. */
function queueSecrets(row: Row): void {
	settings.beginExternalWrite();
	outstanding++;
	writing = writing
		.then(() => saveSecrets(row))
		.then((ok) => {
			settings.endExternalWrite(ok);
			outstanding--;
		})
		.catch(() => {
			settings.endExternalWrite(false);
			outstanding--;
		});
}

async function load(): Promise<void> {
	try {
		const config = await invoke<{ servers: Server[] }>('mcp_config');
		rows = await Promise.all(
			config.servers.map(async (s) => ({
				...s,
				argsText: s.args.join('\n'),
				secretsText: '',
				hasSecrets: await keyPresent(`mcp:${s.name}`).catch(() => false),
				origName: s.name
			}))
		);
		loaded = true;
		// Probe once on open: the old "Save and connect" button was the only
		// status trigger, so a first visit showed no connection state at all.
		void check().catch(() => {});
	} catch (err) {
		// The retry button is the way back; until the read succeeds nothing
		// is editable and nothing is written.
		message = String(err);
	}
}
onMount(() => {
	void load();
	// Best-effort flush: a window closed inside the debounce window would
	// otherwise drop the last edit (the settings store flushes the same way;
	// the IPC write itself may not finish before the webview goes away).
	const flush = (): void => {
		// A write pending in the debounce timer OR queued/running in the
		// chain: closing the window must not silently drop either.
		if (saveTimer !== null || typed) {
			if (saveTimer !== null) clearTimeout(saveTimer);
			saveTimer = null;
			void writeConfig();
			return;
		}
		if (outstanding > 0) void writeConfig();
	};
	window.addEventListener('pagehide', flush);
	return () => window.removeEventListener('pagehide', flush);
});

function add(): void {
	rows.push({
		name: '',
		enabled: true,
		kind: 'stdio',
		command: '',
		args: [],
		url: '',
		argsText: '',
		secretsText: '',
		hasSecrets: false,
		origName: ''
	});
}

/** A header name must be a valid HTTP token, a value printable ASCII —
 *  anything else the backend refuses (and reqwest would silently drop). */
function validSecret(name: string, value: string): boolean {
	return (
		/^[A-Za-z0-9!#$%&'*+\-.^_`|~]{1,128}$/.test(name) &&
		value.length > 0 &&
		value.length <= 8192 &&
		!/[\x00-\x1f\x7f]/.test(value)
	);
}

function parseSecrets(text: string): Record<string, string> | null {
	const map: Record<string, string> = {};
	for (const line of text.split('\n')) {
		const trimmed = line.trim();
		if (!trimmed) continue;
		const sep = trimmed.search(/[=:]/);
		if (sep < 1) return null;
		const name = trimmed.slice(0, sep).trim();
		const value = trimmed.slice(sep + 1).trim();
		if (!validSecret(name, value)) return null;
		map[name] = value;
	}
	return map;
}

/** Debounced config write: leaving a text field or flipping a server queues
 *  one save. Rows without a name are not
 *  servers yet and stay out of the config. */
function queueSave(): void {
	typed = false;
	if (saveTimer) clearTimeout(saveTimer);
	saveTimer = setTimeout(() => {
		saveTimer = null;
		void writeConfig();
	}, 400);
}

async function saveConfig(): Promise<boolean> {
	busy = true;
	message = '';
	let ok = false;
	try {
		// Mirror the backend's name rules: mcp_config_save rejects the whole
		// payload on one invalid or duplicated name, so rows that would poison
		// it stay out of this write instead of blocking every other edited row.
		const seenNames = new Set<string>();
		const written = rows.filter((r) => {
			const name = r.name.trim();
			if (!validServerName(name)) return false;
			const lower = name.toLowerCase();
			if (seenNames.has(lower)) return false;
			seenNames.add(lower);
			return true;
		});
		const servers: Server[] = written.map((r) => ({
			name: r.name.trim(),
			enabled: r.enabled,
			kind: r.kind,
			command: r.command.trim(),
			args: r.argsText
				.split('\n')
				.map((a) => a.trim())
				.filter(Boolean),
			url: r.url.trim()
		}));
		await invoke('mcp_config_save', { config: { servers } });
		// The renames AFTER the config write: a rejected save must not move
		// the secrets keys ahead of the config that would reference them —
		// that left a configured server unauthenticated with orphans behind.
		// A rename moves stored secrets to the new key (the frontend cannot
		// read them to re-save); a missing old key is a no-op. Only rows that
		// were written take part: an emptied name must not rename the stored
		// secrets to the keyless `mcp:`.
		for (const r of written) {
			const name = r.name.trim();
			if (r.origName && r.origName !== name) {
				await invoke('mcp_rename_secrets', {
					from: `mcp:${r.origName}`,
					to: `mcp:${name}`
				});
			}
		}
		for (const r of written) r.origName = r.name.trim();
		ok = true;
	} catch (err) {
		message = String(err);
		// The pane message can be scrolled out of view; the status bar keeps
		// a failed autosave visible app-wide.
		ui.setStatus(String(err));
	} finally {
		busy = false;
	}
	if (ok) {
		// The status probe is best-effort: a failing probe must not report a
		// persisted config as a failed save.
		try {
			await check();
		} catch {
			// keep the previous status
		}
	}
	return ok;
}

/** The one explicit commit for secrets: typed text goes to the key store
 *  and the textarea clears, so a secret is never left in the DOM state.
 *  Resolves to whether the write landed — the indicator follows it. */
async function saveSecrets(row: Row): Promise<boolean> {
	message = '';
	// A Remove click while the write was queued: the captured row is gone,
	// saving its secrets would resurrect the deleted key.
	if (row.removed) return false;
	// Secrets need the name they belong to: saving under the keyless `mcp:`
	// would orphan them — the later rename guard (which needs an origName)
	// could never migrate them onto the server.
	if (!row.name.trim()) {
		message = t('mcp.badSecrets').replace('{name}', row.name);
		return false;
	}
	const secrets = parseSecrets(row.secretsText);
	if (!secrets) {
		message = t('mcp.badSecrets').replace('{name}', row.name);
		return false;
	}
	busy = true;
	try {
		// A rename queued by the config autosave must move FIRST: otherwise
		// the debounced rename overwrites these fresh secrets with the old
		// server's ones (the Rust rename saves over the target unconditionally).
		if (row.origName && row.origName !== row.name.trim()) {
			await invoke('mcp_rename_secrets', {
				from: `mcp:${row.origName}`,
				to: `mcp:${row.name.trim()}`
			});
			row.origName = row.name.trim();
		}
		await keySave(`mcp:${row.name.trim()}`, JSON.stringify(secrets));
		row.secretsText = '';
		row.hasSecrets = true;
		return true;
	} catch (err) {
		message = String(err);
		return false;
	} finally {
		busy = false;
	}
}

async function remove(index: number): Promise<void> {
	// The server goes with its stored secrets and there is no way back: ask,
	// unless the row is still an empty new one.
	const row = rows[index];
	const name = row?.name.trim() ?? '';
	if (
		(name !== '' || row?.hasSecrets) &&
		!window.confirm(t('mcp.removeConfirm').replace('{name}', name))
	) {
		return;
	}
	if (saveTimer) {
		clearTimeout(saveTimer);
		saveTimer = null;
	}
	const [gone] = rows.splice(index, 1);
	// Flag before any await: a secrets write queued earlier may still be in
	// the chain and must not write under a name this click just deleted.
	gone.removed = true;
	if (gone.hasSecrets) {
		// Both names: a rename that was never saved leaves the key under the
		// old one, the saved one under the new.
		await keyDelete(`mcp:${gone.name}`).catch(() => {});
		if (gone.origName && gone.origName !== gone.name) {
			await keyDelete(`mcp:${gone.origName}`).catch(() => {});
		}
	}
	// Through the chain: a remove during an in-flight autosave must serialize
	// behind it, never interleave with it.
	await writeConfig();
}

async function forget(row: Row): Promise<void> {
	await keyDelete(`mcp:${row.name}`).catch(() => {});
	if (row.origName && row.origName !== row.name) {
		await keyDelete(`mcp:${row.origName}`).catch(() => {});
	}
	row.hasSecrets = false;
}

async function restart(name: string): Promise<void> {
	busy = true;
	try {
		const list = await invoke<Status[]>('mcp_restart', { name });
		status = Object.fromEntries(list.map((s) => [s.name, s]));
	} catch (err) {
		ui.setStatus(String(err));
	} finally {
		busy = false;
	}
}

async function check(): Promise<void> {
	busy = true;
	try {
		const list = await invoke<Status[]>('mcp_status');
		status = Object.fromEntries(list.map((s) => [s.name, s]));
	} finally {
		busy = false;
	}
}
</script>

{#if !loaded}
	{#if message}
		<div class="load-failed">
			<p class="bad">{message}</p>
			<button type="button" onclick={() => { message = ''; void load(); }}>
				{t('settings.retry')}
			</button>
		</div>
	{/if}
{:else if rows.length === 0}
	<EmptyState title={t('mcp.emptyTitle')} hint={t('mcp.emptyHint')}>
		<button type="button" onclick={add}>{t('mcp.add')}</button>
	</EmptyState>
{:else}
	{#each rows as row, i (i)}
		<section class="server">
			<div class="head">
				<input
					class="name"
					type="text"
					spellcheck="false"
					placeholder={t('mcp.name')}
					bind:value={row.name}
					oninput={() => (typed = true)}
					onchange={queueSave}
				/>
				<span class="select-wrap">
					<select bind:value={row.kind} onchange={queueSave}>
						<option value="stdio">{t('mcp.kindStdio')}</option>
						<option value="http">{t('mcp.kindHttp')}</option>
					</select>
				</span>
				<Toggle
					checked={row.enabled}
					onchange={(v) => {
						row.enabled = v;
						queueSave();
					}}
					label={row.name.trim() || t('mcp.name')}
				/>
				<button
					type="button"
					class="remove"
					disabled={busy || !row.enabled || !status[row.name]}
					onclick={() => restart(row.name.trim())}>{t('mcp.restart')}</button
				>
				<button type="button" class="remove" onclick={() => remove(i)}>{t('mcp.remove')}</button>
			</div>
			{#if row.name.trim() && !validServerName(row.name.trim())}
				<p class="name-hint">{t('mcp.badName')}</p>
			{/if}
			{#if row.kind === 'stdio'}
				<div class="field">
					<label for="mcp-cmd-{i}">{t('mcp.command')}</label>
					<input
						id="mcp-cmd-{i}"
						type="text"
						spellcheck="false"
						placeholder="npx"
						bind:value={row.command}
						oninput={() => (typed = true)}
						onchange={queueSave}
					/>
				</div>
				<div class="field">
					<label for="mcp-args-{i}">{t('mcp.args')}</label>
					<textarea
						id="mcp-args-{i}"
						rows="2"
						spellcheck="false"
						bind:value={row.argsText}
						oninput={() => (typed = true)}
						onchange={queueSave}></textarea>
				</div>
			{:else}
				<div class="field">
					<label for="mcp-url-{i}">{t('mcp.url')}</label>
					<input
						id="mcp-url-{i}"
						type="text"
						spellcheck="false"
						placeholder="https://"
						bind:value={row.url}
						oninput={() => (typed = true)}
						onchange={queueSave}
					/>
				</div>
			{/if}
			<div class="field">
				<label for="mcp-sec-{i}">{row.kind === 'stdio' ? t('mcp.env') : t('mcp.headers')}</label>
				<textarea
					id="mcp-sec-{i}"
					rows="2"
					spellcheck="false"
					autocomplete="off"
					placeholder={row.hasSecrets ? t('mcp.secretsKept') : 'NAME=…'}
					bind:value={row.secretsText}></textarea>
				<div class="secrets-actions">
					{#if row.secretsText.trim() && row.name.trim()}
						<button type="button" disabled={busy} onclick={() => queueSecrets(row)}>
							{t('mcp.saveSecrets')}
						</button>
					{/if}
					{#if row.hasSecrets}
						<button type="button" class="link" onclick={() => forget(row)}>{t('mcp.forget')}</button>
					{/if}
				</div>
			</div>
			{#if status[row.name]}
				{@const s = status[row.name]}
				<p class="state" class:bad={!!s.error}>
					{#if s.running}
						{t('mcp.running').replace('{n}', String(s.tools.length))}
						{#if s.tools.length}<span class="tools">{s.tools.join(', ')}</span>{/if}
					{:else if s.error}
						{s.error}
					{:else}
						{t('settings.inactive')}
					{/if}
				</p>
			{/if}
		</section>
	{/each}

	<div class="actions">
		<button type="button" onclick={add}>{t('mcp.add')}</button>
		{#if message}<span class="bad">{message}</span>{/if}
	</div>
{/if}

<style>
	.server {
		border: 1px solid var(--border);
		border-radius: 8px;
		padding: 12px;
		margin-bottom: 12px;
		background: var(--bg-panel);
	}
	.head {
		display: flex;
		gap: 8px;
		align-items: center;
		margin-bottom: 10px;
	}
	.name {
		flex: 1;
		min-width: 0;
	}
	.name-hint {
		margin: -6px 0 8px;
		font-size: 11px;
		color: var(--danger, #d9534f);
	}
	.field {
		display: flex;
		flex-direction: column;
		gap: 4px;
		margin-bottom: 10px;
	}
	.field label {
		font-size: 12px;
		color: var(--fg-muted);
	}
	textarea {
		font-family: Consolas, monospace;
		font-size: 12px;
		resize: vertical;
	}
	.secrets-actions {
		display: flex;
		gap: 8px;
		align-items: center;
	}
	.link {
		align-self: flex-start;
		padding: 0;
		border: none;
		background: none;
		font-size: 12px;
		color: var(--accent);
	}
	.state {
		margin: 0;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
		font-size: 12px;
		color: var(--fg-muted);
	}
	.tools {
		display: block;
		margin-top: 2px;
	}
	.bad {
		color: var(--danger, #d9534f);
	}
	.actions {
		display: flex;
		gap: 8px;
		align-items: center;
		margin-bottom: 12px;
	}
	.load-failed {
		display: flex;
		flex-direction: column;
		gap: 8px;
		align-items: flex-start;
		margin-bottom: 12px;
	}
	.load-failed p {
		margin: 0;
	}
</style>