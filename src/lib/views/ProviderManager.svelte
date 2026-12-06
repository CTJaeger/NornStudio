<script lang="ts">
/**
 * Provider manager dialog: registry CRUD, connection tests, key entry and
 * the vault (master password) controls.
 *
 * Keys are typed here, handed straight to Rust (`key_save`) and never stored
 * in the frontend. When the vault is locked, the store parks the request and
 * the unlock form below retries it automatically.
 */
import { t } from '../i18n';
import { CLAUDE_FAMILY_MODELS, chat, type Provider } from '../stores/chat.svelte';
import type { ProviderKind } from '../ipc';
import Icon from '../components/Icon.svelte';
import { providerIconName } from '../icons';

let { onclose }: { onclose: () => void } = $props();

/** Draft of the provider being added/edited (id assigned on save). */
let draft = $state<Provider | null>(null);
let keyFor = $state<string | null>(null);
let keyValue = $state('');
let testResult = $state<{ id: string; ok: boolean; text: string } | null>(null);
let unlocking = $state(false);
let pw = $state('');
let pw2 = $state('');
let pwError = $state<string | null>(null);
/** Subscription connect state: provider id being connected + result line. */
let connecting = $state<string | null>(null);
let connectMsg = $state<{ id: string; ok: boolean; text: string } | null>(null);
/** Comma-separated extra models for the draft provider form. */
let extraModelsText = $state('');
/** Secret presence per provider (badge only; values never reach the UI). */
let presence = $state<Record<string, boolean>>({});

const KINDS: ProviderKind[] = ['openai_compat', 'anthropic', 'gemini'];

function parseModels(text: string): string[] {
	const seen = new Set<string>();
	const out: string[] = [];
	for (const raw of text.split(',')) {
		const m = raw.trim();
		if (m && !seen.has(m)) {
			seen.add(m);
			out.push(m);
		}
	}
	return out;
}

function startAdd(): void {
	draft = {
		id: crypto.randomUUID(),
		name: '',
		kind: 'openai_compat',
		model: '',
		base_url: null,
		slots_total: null,
		instructions: ''
	};
	extraModelsText = '';
}

function startEdit(p: Provider): void {
	// Normalise to '' so the textarea binds to a string, never undefined.
	draft = { ...p, instructions: p.instructions ?? '' };
	extraModelsText = (p.extra_models ?? []).join(', ');
}

function saveForm(): void {
	if (!draft) return;
	const name = draft.name.trim();
	const model = draft.model.trim();
	if (!name || !model) return;
	const extra = parseModels(extraModelsText).filter((m) => m !== model);
	chat.addProvider({
		...draft,
		name,
		model,
		extra_models: extra.length ? extra : undefined,
		base_url: draft.base_url?.trim() || null,
		slots_total: draft.slots_total && draft.slots_total > 0 ? draft.slots_total : null,
		// Phase 1e provider scope: standing instructions for this provider.
		// Blank means "no instructions" rather than storing an empty string.
		instructions: draft.instructions?.trim() || undefined
	});
	draft = null;
}

/** Two-step delete: first click arms, second click (within 4 s) confirms
 *  (review finding 13 — provider + stored key are unrecoverable). */
let armedDelete = $state<string | null>(null);
let armTimer: ReturnType<typeof setTimeout> | null = null;

function remove(p: Provider): void {
	if (armedDelete === p.id) {
		if (armTimer) clearTimeout(armTimer);
		armedDelete = null;
		chat.removeProvider(p.id);
		return;
	}
	armedDelete = p.id;
	if (armTimer) clearTimeout(armTimer);
	armTimer = setTimeout(() => (armedDelete = null), 4000);
}

async function test(p: Provider): Promise<void> {
	testResult = { id: p.id, ok: false, text: t('chat.testing') };
	try {
		const models = await chat.testProvider(p);
		// Cache what the backend actually reports: the strip's picker then
		// offers exactly these models, never the settings model twice.
		if (models.length) chat.setApiModels(p.id, models);
		testResult = { id: p.id, ok: true, text: t('chat.testOk').replace('{n}', String(models.length)) };
	} catch (err) {
		testResult = { id: p.id, ok: false, text: `${t('chat.testFail')}: ${String(err)}` };
	}
}

/** Refreshes the subscription badge for every Anthropic provider. */
async function refreshPresence(): Promise<void> {
	for (const p of chat.providers) {
		if (p.kind === 'anthropic') presence[p.id] = await chat.keyPresent(p.id);
	}
}
refreshPresence();

/** Claude subscription connect (claude CLI setup-token → keyring/vault). */
async function connect(p: Provider): Promise<void> {
	connecting = p.id;
	connectMsg = null;
	try {
		await chat.connectSubscription(p.id);
		presence[p.id] = true;
		connectMsg = { id: p.id, ok: true, text: t('chat.subscriptionConnected') };
		// The token is stored now: fetch the API's model list so the picker
		// shows the subscription's models right away (best effort — a failed
		// fetch leaves the Claude family list in place).
		const models = await chat.testProvider(p).catch(() => [] as string[]);
		if (models.length) chat.setApiModels(p.id, models);
	} catch (err) {
		connectMsg = { id: p.id, ok: false, text: `${t('chat.connectFail')}: ${String(err)}` };
	} finally {
		connecting = null;
	}
}

function submitKey(): void {
	const id = keyFor;
	if (!id || !keyValue) return;
	void chat.setKey(id, keyValue);
	keyValue = '';
	keyFor = null;
}

function submitUnlock(): void {
	if (!pw) return;
	if (!chat.keys?.vault_exists && pw !== pw2) {
		pwError = t('chat.passwordMismatch');
		return;
	}
	pwError = null;
	void chat.unlockVault(pw);
	pw = '';
	pw2 = '';
	unlocking = false;
}
</script>

<div
	class="backdrop"
	role="dialog"
	aria-modal="true"
	aria-label={t('chat.providers')}
	onclick={(e) => {
		if (e.target === e.currentTarget) onclose();
	}}
	onkeydown={(e) => {
		if (e.key === 'Escape') onclose();
	}}
	tabindex="-1"
>
	<div class="dialog">
		<header>
			<h2>{t('chat.providers')}</h2>
			<button class="primary" onclick={startAdd}>{t('chat.addProvider')}</button>
		</header>

		{#if draft}
			<form
				class="form"
				onsubmit={(e) => {
					e.preventDefault();
					saveForm();
				}}
			>
				<h3>{chat.providers.some((p) => p.id === draft?.id) ? t('chat.editProvider') : t('chat.addProvider')}</h3>
				<label>
					<span>{t('chat.providerName')}</span>
					<input type="text" bind:value={draft.name} required />
				</label>
				<label>
					<span>{t('chat.kind')}</span>
					<span class="select-wrap">
						<select
							bind:value={draft.kind}
							onchange={(e) => {
								const k = (e.currentTarget as HTMLSelectElement).value;
								if (k === 'anthropic' && !extraModelsText.trim()) {
									extraModelsText = CLAUDE_FAMILY_MODELS.join(', ');
								}
							}}
						>
							{#each KINDS as kind}
								<option value={kind}>{t(`chat.kind.${kind}`)}</option>
							{/each}
						</select>
					</span>
				</label>
				<label>
					<span>{t('chat.model')}</span>
					<input type="text" bind:value={draft.model} required placeholder="e.g. claude-sonnet-5-5" />
				</label>
				<label>
					<span>{t('chat.extraModels')}</span>
					<input
						type="text"
						bind:value={extraModelsText}
						placeholder="claude-opus-5-5, claude-sonnet-5-5, …"
					/>
				</label>
				<label>
					<span>{t('chat.baseUrl')}</span>
					<input type="text" bind:value={draft.base_url} placeholder="http://host:port/v1" />
				</label>
				<label>
					<span>{t('chat.slotsTotal')}</span>
					<input type="number" min="0" bind:value={draft.slots_total} />
				</label>
				<label>
					<span>{t('chat.providerInstructions')}</span>
					<textarea
						rows="3"
						bind:value={draft.instructions}
						placeholder={t('chat.providerInstructionsHint')}
					></textarea>
				</label>
				<div class="row">
					<button type="submit" class="primary">{t('chat.save')}</button>
					<button
						type="button"
						onclick={() => (draft = null)}>{t('chat.cancel')}</button
					>
				</div>
			</form>
		{/if}

		<ul class="list">
			{#each chat.providers as p (p.id)}
				<li>
					<div class="row-main">
						<Icon name={providerIconName(p.kind)} size={16} />
						<strong>{p.name}</strong>
						<span class="badge">{t(`chat.kind.${p.kind}`)}</span>
						<span class="model">{p.model}</span>
						{#if p.slots_total}
							<span class="badge">{p.slots_total} slots</span>
						{/if}
						{#if p.instructions}
							<span class="badge" title={t('chat.providerInstructionsHint')}>
								{t('chat.rules')}
							</span>
						{/if}
					</div>
					<div class="row">
						<button onclick={() => test(p)}>{t('chat.test')}</button>
						<button onclick={() => (keyFor = keyFor === p.id ? null : p.id)}>
							{t('chat.apiKey')}
						</button>
						{#if p.kind === 'anthropic'}
							<!-- Connected means the secret is in the keyring:
							     connecting again would just overwrite it, so the
							     button goes dark (user request 2026-12-06). -->
							<button
								onclick={() => void connect(p)}
								disabled={connecting === p.id || !!presence[p.id]}
								title={presence[p.id] ? t('chat.subscriptionConnected') : undefined}
							>
								{connecting === p.id
									? t('chat.connectingSubscription')
									: t('chat.connectSubscription')}
							</button>
							{#if presence[p.id]}
								<span class="badge ok">{t('chat.subscriptionConnected')}</span>
							{/if}
						{/if}
						<button onclick={() => startEdit(p)} title={t('chat.editProvider')}>✎</button>
						<button
							class="danger"
							onclick={() => remove(p)}
							title={armedDelete === p.id ? t('chat.deleteConfirm') : t('chat.delete')}>{armedDelete === p.id ? t('chat.deleteConfirm') : t('chat.delete')}</button
						>
					</div>
					{#if testResult?.id === p.id}
						<p class:ok={testResult.ok} class:bad={!testResult.ok}>{testResult.text}</p>
					{/if}
					{#if connectMsg?.id === p.id}
						<p class:ok={connectMsg.ok} class:bad={!connectMsg.ok}>{connectMsg.text}</p>
					{/if}
					{#if keyFor === p.id}
						<form
							class="form inline"
							onsubmit={(e) => {
								e.preventDefault();
								submitKey();
							}}
						>
							<input type="password" bind:value={keyValue} placeholder={t('chat.apiKey')} autocomplete="off" />
							<button type="submit" class="primary">{t('chat.setKey')}</button>
						</form>
					{/if}
				</li>
			{:else}
				<li class="empty">{t('chat.noProviders')}</li>
			{/each}
		</ul>

		{#if chat.pendingKey}
			<p class="notice">{t('chat.vault')} — {t('chat.unlock')}</p>
		{/if}

		<section class="vault">
			<h3>{t('chat.vault')}</h3>
			{#if chat.keys}
				<p>
					{t(`chat.vaultMode.${chat.keys.mode}`)}
					{#if chat.keys.mode === 'vaultfile'}
						— {chat.keys.vault_unlocked ? t('chat.vaultUnlocked') : chat.keys.vault_exists ? t('chat.vaultLocked') : t('chat.noProviders')}
					{/if}
				</p>
				{#if chat.keys.mode === 'vaultfile'}
					{#if chat.keys.vault_unlocked}
						<button onclick={() => void chat.lockVault()}>{t('chat.lock')}</button>
					{:else if unlocking}
						<form
							class="form inline"
							onsubmit={(e) => {
								e.preventDefault();
								submitUnlock();
							}}
						>
							<input type="password" bind:value={pw} placeholder={t('chat.masterPassword')} autocomplete="off" />
							{#if !chat.keys?.vault_exists}
								<input type="password" bind:value={pw2} placeholder={t('chat.confirmPassword')} autocomplete="off" />
							{/if}
							<button type="submit" class="primary">{t('chat.unlock')}</button>
							{#if pwError}<span class="bad">{pwError}</span>{/if}
						</form>
					{:else}
						<button onclick={() => (unlocking = true)}>{t('chat.unlock')}</button>
					{/if}
				{/if}
			{/if}
		</section>
	</div>
</div>

<style>
	.backdrop {
		position: fixed;
		inset: 0;
		background: rgba(0, 0, 0, 0.45);
		display: grid;
		place-items: center;
		z-index: 40;
	}
	.dialog {
		width: min(560px, 92vw);
		max-height: 84vh;
		overflow-y: auto;
		background: var(--bg-panel);
		border: 1px solid var(--border);
		border-radius: 10px;
		padding: 16px;
		display: flex;
		flex-direction: column;
		gap: 14px;
	}
	header {
		display: flex;
		justify-content: space-between;
		align-items: center;
	}
	h2 {
		font-size: 16px;
		margin: 0;
	}
	h3 {
		font-size: 13px;
		margin: 0 0 8px;
		color: var(--fg-muted);
	}
	.form {
		display: flex;
		flex-direction: column;
		gap: 8px;
		border: 1px solid var(--border);
		border-radius: 8px;
		padding: 10px;
	}
	.form.inline {
		flex-direction: row;
		flex-wrap: wrap;
		align-items: center;
	}
	.form label {
		display: flex;
		flex-direction: column;
		gap: 3px;
		font-size: 12px;
		color: var(--fg-muted);
	}
	/* Selects keep the global baseline from app.css (height + arrow space);
	   a scoped padding override here would sit under the arrow. */
	input,
	textarea {
		background: var(--bg-main);
		color: var(--fg);
		border: 1px solid var(--border);
		border-radius: 6px;
		padding: 6px 8px;
		font-size: 13px;
		font-family: inherit;
	}
	textarea {
		resize: vertical;
	}
	button {
		background: var(--bg-hover);
		color: var(--fg);
		border: 1px solid var(--border);
		border-radius: 6px;
		padding: 5px 10px;
		font-size: 12px;
		cursor: pointer;
	}
	button.primary {
		background: var(--accent);
		border-color: var(--accent);
		color: #fff;
	}
	button.danger {
		color: var(--fg-error);
	}
	.row {
		display: flex;
		gap: 6px;
		align-items: center;
		flex-wrap: wrap;
	}
	.list {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 8px;
	}
	.list li {
		border: 1px solid var(--border);
		border-radius: 8px;
		padding: 8px 10px;
		display: flex;
		flex-direction: column;
		gap: 6px;
	}
	.list li.empty {
		color: var(--fg-muted);
		font-size: 12px;
		border-style: dashed;
	}
	.row-main {
		display: flex;
		gap: 8px;
		align-items: center;
		flex-wrap: wrap;
		font-size: 13px;
	}
	.badge {
		font-size: 10px;
		border: 1px solid var(--border);
		border-radius: 999px;
		padding: 1px 8px;
		color: var(--fg-muted);
	}
	.model {
		font-family: monospace;
		font-size: 12px;
		color: var(--fg-muted);
	}
	.ok {
		color: var(--fg-success, #2e7d32);
		font-size: 12px;
		margin: 0;
	}
	.bad {
		color: var(--fg-error);
		font-size: 12px;
		margin: 0;
	}
	.notice {
		font-size: 12px;
		color: var(--fg-warning, #b26a00);
		margin: 0;
	}
	.vault {
		border-top: 1px solid var(--border);
		padding-top: 10px;
		display: flex;
		flex-direction: column;
		gap: 8px;
		font-size: 12px;
	}
	.vault p {
		margin: 0;
		color: var(--fg-muted);
	}
</style>