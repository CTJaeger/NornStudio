<script lang="ts">
/**
 * Provider manager dialog: registry CRUD, connection tests, key entry and
 * the vault (master password) controls.
 *
 * Keys are typed here, handed straight to Rust (`key_save`) and never stored
 * in the frontend. When the vault is locked, the store parks the request and
 * the unlock form below retries it automatically.
 */
import { onMount } from 'svelte';
import { t } from '../i18n';
import {
	CLAUDE_FAMILY_MODELS,
	MAX_CONTEXT_WINDOW,
	MAX_SLOTS_TOTAL,
	MIN_CONTEXT_WINDOW,
	chat,
	type Provider
} from '../stores/chat.svelte';
import { probeServer, type ProviderKind } from '../ipc';
import { ui } from '../stores/ui.svelte';
import { tools } from '../stores/tools.svelte';
import Icon from '../components/Icon.svelte';
import { providerIcon } from '../icons';

let {
	onclose,
	editId = null
}: {
	onclose: () => void;
	/** Opens the dialog with this provider's form. */
	editId?: string | null;
} = $props();

/** The dialog takes the focus when it opens, so Escape works at once. */
let backdropEl = $state<HTMLDivElement | null>(null);
/** A click closes the dialog only when it also STARTED on the backdrop: a
 *  text selection that ends outside is not a click on it. */
let downOnBackdrop = false;
onMount(() => {
	backdropEl?.focus();
	const p = editId === null ? undefined : chat.providers.find((x) => x.id === editId);
	if (p) startEdit(p);
});

/** Draft of the provider being added/edited (id assigned on save). */
let draft = $state<Provider | null>(null);
/** The record the open form edits (null for a new one): saveForm compares
 *  the context window against it to tell a manual override from an unchanged
 *  probe cache. */
let editOriginal: Provider | null = null;
/** The providers a connection test is running on. A LIST, not one id: Test is
 *  not disabled while ANOTHER provider's test runs, so two tests can overlap —
 *  a single id would let the first test's `finally` clear the flag while the
 *  second is still in flight, re-enabling Edit for it and letting a probe land
 *  mid-edit that Save then rolls back. The Edit button stays
 *  dark for every provider under test: the form snapshots the record, and a
 *  probe landing mid-edit would be rolled back by Save — the mirror of the
 *  Test-disabled-while-form-open guard. */
let testingIds = $state<string[]>([]);
let keyFor = $state<string | null>(null);
let keyValue = $state('');
/** One result line per provider: two tests can run side by side. */
let testResults = $state<Record<string, { ok: boolean; text: string }>>({});
/** Outcome of the last key save, per provider. */
let keyResults = $state<Record<string, { ok: boolean; text: string }>>({});
let keySaving = $state(false);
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
		context_window: null,
		instructions: ''
	};
	extraModelsText = '';
	editOriginal = null;
}

function startEdit(p: Provider): void {
	// Normalise to '' so the textarea binds to a string, never undefined.
	draft = { ...p, instructions: p.instructions ?? '' };
	extraModelsText = (p.extra_models ?? []).join(', ');
	// Snapshot, not a live reference: a connection test patches the record IN
	// PLACE, and saveForm compares the window against this to tell a manual
	// override from an unchanged probe cache.
	editOriginal = { ...p };
}

function saveForm(): void {
	if (!draft) return;
	const name = draft.name.trim();
	const model = draft.model.trim();
	if (!name || !model) return;
	const extra = parseModels(extraModelsText).filter((m) => m !== model);
	// A probe-cached window belongs to the target it was probed for: changing
	// the provider's model OR base_url drops it together with its stamp and
	// provenance — kept stamped it would be refused for the new target (window
	// unknown under a contradictory badge), kept unstamped it would overshoot
	// the new target's real window. A base_url re-point is the sharper case:
	// the SAME model can be served from two servers with different real
	// windows, and a kept stamp suppresses the re-probe that would find the
	// new one — the slot formula would then mix the OLD server's window×slots
	// with the NEW server's live /slots measurement. A MANUAL override is the
	// user's decision across targets and stays — so the drop only fires while
	// the value is STILL the cached one; a freshly typed window is a manual
	// decision even though the snapshot's provenance flag still reads true.
	const baseUnchanged =
		(draft.base_url?.trim() || null) === (editOriginal?.base_url ?? null);
	const windowUnchanged = draft.context_window === editOriginal?.context_window;
	const dropWindow =
		(model !== editOriginal?.model || !baseUnchanged) &&
		draft.context_window_probed === true &&
		windowUnchanged;
	// Floor BEFORE the range check: a fractional value like 0.5 passes a raw
	// `> 0` test but floors to 0, which is outside the valid 1..MAX slot bound
	//. Flooring first keeps the check and the stored value
	// consistent with the Rust `sane_slots` bound (>= 1), so a typed 0.5 maps
	// to "unset" instead of a stored 0.
	const slots = Math.floor(draft.slots_total ?? 0);
	const slotsValid = slots >= 1 && slots <= MAX_SLOTS_TOTAL ? slots : null;
	// saveProvider (not addProvider): persists the record and, when this is a
	// local server whose window is still unknown (a model or base_url edit just
	// dropped the probe cache), kicks off a background auto-probe so the real
	// window lands without a manual Test.
	chat.saveProvider({
		...draft,
		name,
		model,
		extra_models: extra.length ? extra : undefined,
		base_url: draft.base_url?.trim() || null,
		// Bounded like the context window below: a value above u32::MAX or
		// fractional would fail serde's Option<u32> on every command carrying
		// the record; `slots` above is already floored and range-checked (0.5 →
		// 0 → unset, never a stored 0).
		// A PROBED slot count belongs to the OLD server when base_url moved:
		// dropping the VALUE (not just the stamp) lets the new server's own
		// probe re-cache it — cacheProbe only overwrites null or probe-stamped
		// values. Only while the value is STILL the cached one, same as the
		// window path: a count typed in the SAME save is a manual decision even
		// though the snapshot's provenance flag still reads true.
		slots_total:
			slotsValid != null &&
			draft.slots_probed &&
			!baseUnchanged &&
			draft.slots_total === editOriginal?.slots_total
				? null
				: slotsValid,
		// Provenance follows the value: a TYPED slots value is a manual
		// decision (the re-test cache must not overwrite it), an unchanged one
		// on an unchanged server keeps its probe flag.
		slots_probed:
			draft.slots_total === editOriginal?.slots_total && baseUnchanged
				? draft.slots_probed
				: false,
		// Context-window override (Phase 1 close-out): drives the auto-
		// compaction trigger. The shared MIN/MAX_CONTEXT_WINDOW bounds (which
		// mirror the Rust sanity bounds): anything outside falls back to
		// "not set" — storing an out-of-range value would be silently
		// discarded by the backend, leaving the badge and the effective
		// window disagreeing.
		context_window: dropWindow
			? null
			: draft.context_window &&
			  draft.context_window >= MIN_CONTEXT_WINDOW &&
			  draft.context_window <= MAX_CONTEXT_WINDOW
				? Math.floor(draft.context_window)
				: null,
		// The probe stamp survives only while the window value is unchanged:
		// a typed override is a user decision that applies to EVERY model
		// (conversations can override the model per conversation), so it must
		// not stay restricted to the probed one; an unchanged value keeps its
		// stamp.
		context_window_model:
			dropWindow || !windowUnchanged ? null : (draft.context_window_model ?? null),
		context_window_probed: dropWindow || !windowUnchanged ? false : draft.context_window_probed,
		// Phase 1e provider scope: standing instructions for this provider.
		// Blank means "no instructions" rather than storing an empty string.
		instructions: draft.instructions?.trim() || undefined,
		// Phase 1g image gate: store null (not undefined) for "auto" so the
		// persisted record and the Rust Option<bool> agree.
		vision_override: draft.vision_override ?? null
	});
	draft = null;
	editOriginal = null;
}

/** Two-step delete: first click arms, second click (within 4 s) confirms
 * . */
let armedDelete = $state<string | null>(null);
let armTimer: ReturnType<typeof setTimeout> | null = null;

/** Marks the provider as the fallback for new chats / first open and
 *  confirms visibly. */
function setDefault(p: Provider): void {
	chat.setDefaultProvider(p.id);
	ui.setStatus(t('chat.defaultSet').replace('{name}', p.name), 'ok');
}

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
	testResults[p.id] = { ok: false, text: t('chat.testing') };
	testingIds = [...testingIds, p.id];
	// Status-bar "working" signal naming the provider under test; the finally
	// below retires it on every exit (success, failure, throw) — and several
	// tests can run at once, each with its own id.
	ui.setActivity(`test:${p.id}`, t('chat.status.testing').replace('{name}', p.name));
	try {
		// The model list and the local-server probe are independent: run
		// them together instead of two sequential awaits. Each half settles
		// ON ITS OWN: a failing probe never fails the test, and a failing
		// model list (wrong key) must not discard a succeeding probe's
		// findings either (Promise.all would).
		const [modelsResult, probe] = await Promise.all([
			chat
				.testProvider(p)
				.then(
					(models) => ({ ok: true as const, models }),
					(err: unknown) => ({ ok: false as const, err })
				),
			p.kind === 'openai_compat' ? probeServer(p).catch(() => null) : Promise.resolve(null)
		]);
		// Cache what the backend actually reports: the strip's picker then
		// offers exactly these models, never the settings model twice.
		if (modelsResult.ok && modelsResult.models.length)
			chat.setApiModels(p.id, modelsResult.models);
		let ok = true;
		let text: string;
		if (modelsResult.ok) {
			text = t('chat.testOk').replace('{n}', String(modelsResult.models.length));
		} else {
			ok = false;
			text = `${t('chat.testFail')}: ${String(modelsResult.err)}`;
		}
		// Local-server probe (Phase 1 close-out): llama.cpp /props or Ollama
		// /api/show may expose the context window and slot count. Detected
		// values are cached onto the record when the user has not set their
		// own, and always reported — a silent cache would be invisible until
		// compaction fired. Rust skips the probe for cloud kinds and the
		// official OpenAI host (no /props, no /api/show there): then no
		// result line is shown rather than a misleading "found nothing".
		if (probe && !probe.skipped) {
			const found: string[] = [];
			if (probe.context_window != null) {
				const w = probe.context_window.toLocaleString();
				// A declared-only window (no runtime num_ctx) is the model's
				// maximum, not what the server serves — say so instead of
				// reporting it as fact.
				found.push(
					probe.context_window_runtime
						? `${w} ${t('chat.probeWindow')}`
						: `${w} ${t('chat.probeWindow')} — ${t('chat.probeDeclared')}`
				);
			}
			if (probe.slots_total != null) found.push(`${probe.slots_total} ${t('chat.probeSlots')}`);
			if (found.length) {
				text += ` — ${t('chat.probeFound')}: ${found.join(' · ')}`;
				// The provenance rules live in the store so every probe path
				// (this test and the Tools panel's "Use") follows one rule.
				chat.cacheProbe(p, probe);
			} else if (probe.unrecognized_response) {
				// The server ANSWERED but with a shape the probe does not
				// recognize — saying "found nothing" would be a false statement.
				text += ` — ${t('chat.probeFound')}: ${t('chat.probeUnrecognized')}`;
			} else {
				text += ` — ${t('chat.probeFound')}: ${t('chat.probeNone')}`;
			}
		}
		testResults[p.id] = { ok, text };
	} catch (err) {
		testResults[p.id] = { ok: false, text: `${t('chat.testFail')}: ${String(err)}` };
	} finally {
		// Remove ONLY this test's id: another provider's test may still be
		// running (testingIds is a list), and clearing the whole flag there
		// would re-enable its Edit button mid-probe.
		testingIds = testingIds.filter((id) => id !== p.id);
		ui.setActivity(`test:${p.id}`, null);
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

/** Runs a store call that reports its failure through `chat.error` and
 *  hands that failure back: the dialog covers the chat view (or the chat
 *  view is not mounted at all), so the message has to appear here. */
async function failureOf(call: () => Promise<void>): Promise<string | null> {
	const before = chat.error;
	chat.error = null;
	await call();
	const failure = chat.error;
	chat.error = before;
	return failure;
}

async function submitKey(): Promise<void> {
	const id = keyFor;
	const value = keyValue;
	if (!id || !value || keySaving) return;
	keySaving = true;
	delete keyResults[id];
	const failure = await failureOf(() => chat.setKey(id, value));
	keySaving = false;
	if (failure !== null) {
		// The form stays open with the typed key: nothing was stored.
		keyResults[id] = { ok: false, text: failure };
		return;
	}
	keyValue = '';
	keyFor = null;
	if (chat.pendingKey) {
		// Parked until the vault is open: ask for the password right away.
		unlocking = true;
		return;
	}
	keyResults[id] = { ok: true, text: t('chat.keySaved') };
	void refreshPresence();
}

async function submitUnlock(): Promise<void> {
	if (!pw) return;
	if (!chat.keys?.vault_exists && pw !== pw2) {
		pwError = t('chat.passwordMismatch');
		return;
	}
	pwError = null;
	const password = pw;
	const parked = chat.pendingKey?.providerId ?? null;
	pw = '';
	pw2 = '';
	const failure = await failureOf(() => chat.unlockVault(password));
	if (failure !== null) {
		// Wrong password: the form stays open and says so.
		pwError = failure;
		return;
	}
	unlocking = false;
	if (parked !== null && chat.pendingKey === null) {
		keyResults[parked] = { ok: true, text: t('chat.keySaved') };
		void refreshPresence();
	}
}
</script>

<div
	class="backdrop"
	role="dialog"
	aria-modal="true"
	aria-label={t('chat.providers')}
	bind:this={backdropEl}
	onpointerdown={(e) => {
		downOnBackdrop = e.target === e.currentTarget;
	}}
	onclick={(e) => {
		// An open form holds unsaved input: only Cancel or Save leave it.
		if (e.target === e.currentTarget && downOnBackdrop && draft === null) onclose();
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
					<!-- min=1 matches the save floor: 0 maps to "unset"
					     (unlimited), so inviting it here would silently
					     discard the typed value. -->
					<input
						type="number"
						min="1"
						max={String(MAX_SLOTS_TOTAL)}
						step="1"
						bind:value={draft.slots_total}
					/>
				</label>
				<label>
					<span>{t('chat.contextWindow')}</span>
					<!-- min/max are the shared MIN/MAX_CONTEXT_WINDOW bounds (which
					     mirror the Rust sanity bounds): native validation blocks a
					     mistyped outlier that would silently disable
					     auto-compaction. -->
					<input
						type="number"
						min={String(MIN_CONTEXT_WINDOW)}
						max={String(MAX_CONTEXT_WINDOW)}
						step="1"
						bind:value={draft.context_window}
					/>
					<small>{t('chat.contextWindowHint')}</small>
				</label>
				<label>
					<span>{t('chat.visionOverride')}</span>
					<!-- Phase 1g image gate override: the model-id table decides
					     by default; local servers whose vision the id does not
					     reveal (e.g. a qwen4 build) can force it on/off. -->
					<select
						value={draft.vision_override === true
							? 'yes'
							: draft.vision_override === false
								? 'no'
								: 'auto'}
						onchange={(e) => {
							const v = (e.currentTarget as HTMLSelectElement).value;
							const d = draft;
							if (!d) return;
							d.vision_override = v === 'yes' ? true : v === 'no' ? false : null;
						}}
					>
						<option value="auto">{t('chat.visionAuto')}</option>
						<option value="yes">{t('chat.visionAllowed')}</option>
						<option value="no">{t('chat.visionBlocked')}</option>
					</select>
					<small>{t('chat.visionOverrideHint')}</small>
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
						<Icon name={providerIcon({ kind: p.kind, tool_flavor: p.tool_flavor ?? tools.flavorForProviderId(p.id) })} size={16} />
						<strong>{p.name}</strong>
						<span class="badge">{t(`chat.kind.${p.kind}`)}</span>
						<span class="model">{p.model}</span>
						{#if p.slots_total}
							<span class="badge">{p.slots_total} slots</span>
						{/if}
						{#if p.context_window}
							<span class="badge" title={t('chat.contextWindowHint')}>
								{p.context_window.toLocaleString()} ctx
							</span>
						{/if}
						{#if p.instructions}
							<span class="badge" title={t('chat.providerInstructionsHint')}>
								{t('chat.rules')}
							</span>
						{/if}
					</div>
					<div class="row">
						<!-- Test/Connect patch the record in place (probe cache,
						     model list). With the edit form open for THIS row,
						     saving would spread a stale draft over those cached
						     values and roll them back — the buttons stay dark
						     until the form closes. Test also stays dark while
						     THIS row's own test runs, so a double-click cannot
						     put two of its ids in testingIds (the first one's
						     cleanup would then drop the still-running second). -->
						<button
							onclick={() => test(p)}
							disabled={draft?.id === p.id || testingIds.includes(p.id)}
							title={draft?.id === p.id ? t('chat.editOpenHint') : undefined}
							>{t('chat.test')}</button
						>
						<button onclick={() => (keyFor = keyFor === p.id ? null : p.id)}>
							{t('chat.apiKey')}
						</button>
						{#if p.kind === 'anthropic'}
							<!-- Connected means the secret is in the keyring:
							     connecting again would just overwrite it, so the
							     button goes dark. -->
							<button
								onclick={() => void connect(p)}
								disabled={connecting === p.id || !!presence[p.id] || draft?.id === p.id}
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
						{#if chat.defaultProviderId === p.id}
							<span class="badge ok">{t('chat.isDefault')}</span>
						{:else}
							<button
								onclick={() => setDefault(p)}
								title={t('chat.setDefaultHint')}>{t('chat.setDefault')}</button
							>
						{/if}
						<!-- Edit stays dark while a test runs: the form snapshots
						     the record, and a probe landing mid-edit would be
						     rolled back by Save (the mirror of the Test guard
						     above). -->
						<button
							onclick={() => startEdit(p)}
							disabled={testingIds.includes(p.id)}
							title={testingIds.includes(p.id) ? t('chat.testRunningHint') : t('chat.editProvider')}
							>✎</button
						>
						<button
							class="danger"
							onclick={() => remove(p)}
							title={armedDelete === p.id ? t('chat.deleteConfirm') : t('chat.delete')}>{armedDelete === p.id ? t('chat.deleteConfirm') : t('chat.delete')}</button
						>
					</div>
					{#if testResults[p.id]}
						<p class:ok={testResults[p.id].ok} class:bad={!testResults[p.id].ok}>
							{testResults[p.id].text}
						</p>
					{/if}
					{#if keyResults[p.id]}
						<p class:ok={keyResults[p.id].ok} class:bad={!keyResults[p.id].ok}>
							{keyResults[p.id].text}
						</p>
					{/if}
					{#if connectMsg?.id === p.id}
						<p class:ok={connectMsg.ok} class:bad={!connectMsg.ok}>{connectMsg.text}</p>
					{/if}
					{#if keyFor === p.id}
						<form
							class="form inline"
							onsubmit={(e) => {
								e.preventDefault();
								void submitKey();
							}}
						>
							<input type="password" bind:value={keyValue} placeholder={t('chat.apiKey')} autocomplete="off" />
							<button type="submit" class="primary" disabled={keySaving}>{t('chat.setKey')}</button>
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
						— {chat.keys.vault_unlocked ? t('chat.vaultUnlocked') : chat.keys.vault_exists ? t('chat.vaultLocked') : t('chat.vaultMissing')}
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
								void submitUnlock();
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
		/* Focused on open for Escape; it is not a control to mark. */
		outline: none;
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