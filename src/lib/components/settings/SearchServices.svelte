<script lang="ts">
/**
 * Search services for web_search (user ask 2026-12-19): each one switched
 * on or off on its own, in an order the user sets. A search runs down the
 * switched-on services and takes the first that returns results, so a
 * blocked one falls through to the next (see web_search.rs). Keys go to the
 * keyring/vault under `search:<id>` and never come back to this page.
 */
import { onMount } from 'svelte';
import {
	keyDelete,
	keyPresent,
	keySave,
	searchConfigGet,
	searchConfigSet,
	searchServiceTest,
	type SearchConfig
} from '../../ipc';
import { t } from '../../i18n';
import SettingGroup from './SettingGroup.svelte';
import Toggle from './Toggle.svelte';

const NAMES: Record<string, string> = {
	brave: 'Brave',
	tavily: 'Tavily',
	exa: 'Exa',
	searxng: 'SearXNG',
	duckduckgo: 'DuckDuckGo',
	marginalia: 'Marginalia',
	wikipedia: 'Wikipedia'
};
/** Services that take a key; Marginalia's is optional (a shared one exists). */
const KEYED = ['brave', 'tavily', 'exa', 'marginalia'];

let config = $state<SearchConfig | null>(null);
let hasKey = $state<Record<string, boolean>>({});
let draft = $state<Record<string, string>>({});
let url = $state('');
let result = $state<Record<string, { ok: boolean; text: string }>>({});
let testing = $state<string | null>(null);
/** Why the list could not be loaded; without a list no row can carry it. */
let loadError = $state<string | null>(null);

onMount(async () => {
	try {
		config = await searchConfigGet();
		url = config.searxngUrl;
		for (const id of KEYED) hasKey[id] = await keyPresent(`search:${id}`);
	} catch (e) {
		if (config === null) loadError = String(e);
		else result.duckduckgo = { ok: false, text: String(e) };
	}
});

/** `id`: the service the change was made on; a failure shows on its row. */
async function save(next: SearchConfig, id: string): Promise<void> {
	try {
		config = await searchConfigSet(next);
	} catch (e) {
		result[id] = { ok: false, text: String(e) };
	}
}

function setOn(id: string, on: boolean): void {
	if (!config) return;
	const list = config.on.filter((x) => x !== id);
	void save({ ...config, on: on ? [...list, id] : list }, id);
}

function move(id: string, by: number): void {
	if (!config) return;
	const order = [...config.order];
	const i = order.indexOf(id);
	const j = i + by;
	if (i < 0 || j < 0 || j >= order.length) return;
	[order[i], order[j]] = [order[j], order[i]];
	void save({ ...config, order }, id);
}

async function storeKey(id: string): Promise<void> {
	const secret = (draft[id] ?? '').trim();
	if (!secret) return;
	try {
		await keySave(`search:${id}`, secret);
		hasKey[id] = true;
		draft[id] = '';
		if (config && !config.on.includes(id)) setOn(id, true);
	} catch (e) {
		result[id] = { ok: false, text: String(e) };
	}
}

async function dropKey(id: string): Promise<void> {
	try {
		await keyDelete(`search:${id}`);
		hasKey[id] = false;
	} catch (e) {
		result[id] = { ok: false, text: String(e) };
	}
}

function storeUrl(): void {
	if (!config || url.trim() === config.searxngUrl) return;
	const fresh = config.searxngUrl === '' && !config.on.includes('searxng');
	void save(
		{
			...config,
			searxngUrl: url.trim(),
			on: fresh && url.trim() ? [...config.on, 'searxng'] : config.on
		},
		'searxng'
	);
}

async function test(id: string): Promise<void> {
	testing = id;
	try {
		const n = await searchServiceTest(id);
		result[id] = { ok: true, text: t('settings.searchFound').replace('{n}', String(n)) };
	} catch (e) {
		result[id] = { ok: false, text: String(e) };
	} finally {
		testing = null;
	}
}
</script>

<SettingGroup label={t('settings.searchServices')}>
	{#if config}
		{#each config.order as id, i (id)}
			<div class="svc">
				<div class="line">
					<span class="move">
						<button
							class="arrow"
							disabled={i === 0}
							aria-label={t('settings.searchUp')}
							onclick={() => move(id, -1)}>▲</button
						>
						<button
							class="arrow"
							disabled={i === config.order.length - 1}
							aria-label={t('settings.searchDown')}
							onclick={() => move(id, 1)}>▼</button
						>
					</span>
					<span class="name">{NAMES[id] ?? id}</span>
					<span class="result" class:bad={result[id] && !result[id].ok} title={result[id]?.text}>
						{result[id]?.text ?? ''}
					</span>
					<button class="test" disabled={testing !== null} onclick={() => void test(id)}>
						{testing === id ? '…' : t('settings.searchTest')}
					</button>
					<Toggle
						checked={config.on.includes(id)}
						onchange={(v) => setOn(id, v)}
						label={NAMES[id] ?? id}
					/>
				</div>
				{#if KEYED.includes(id)}
					<div class="extra">
						{#if hasKey[id]}
							<span class="saved">{t('settings.searchKeySaved')}</span>
							<button onclick={() => void dropKey(id)}>{t('settings.searchKeyRemove')}</button>
						{:else}
							<input
								type="password"
								autocomplete="off"
								placeholder={t('settings.searchKeyPlaceholder')}
								bind:value={draft[id]}
								onkeydown={(e) => e.key === 'Enter' && void storeKey(id)}
							/>
							<button disabled={!(draft[id] ?? '').trim()} onclick={() => void storeKey(id)}>
								{t('settings.searchKeySave')}
							</button>
						{/if}
					</div>
				{:else if id === 'searxng'}
					<div class="extra">
						<input
							type="text"
							placeholder="http://…:8080"
							bind:value={url}
							onblur={storeUrl}
							onkeydown={(e) => e.key === 'Enter' && storeUrl()}
						/>
					</div>
				{/if}
			</div>
		{/each}
	{:else if loadError}
		<p class="svc load-error">{loadError}</p>
	{/if}
</SettingGroup>

<style>
	.svc {
		padding: 8px 14px;
		border-top: 1px solid var(--border);
	}
	.line,
	.extra {
		display: flex;
		align-items: center;
		gap: 10px;
	}
	.extra {
		margin: 6px 0 0 52px;
	}
	.move {
		display: flex;
		gap: 2px;
		flex: none;
	}
	.arrow {
		width: 20px;
		height: 20px;
		padding: 0;
		font-size: 9px;
	}
	.name {
		width: 110px;
		flex: none;
		font-size: 13px;
	}
	.result {
		flex: 1;
		min-width: 0;
		font-size: 12px;
		color: var(--fg-success);
		white-space: nowrap;
		overflow: hidden;
		text-overflow: ellipsis;
	}
	.result.bad {
		color: var(--fg-error);
	}
	.load-error {
		margin: 0;
		font-size: 12px;
		color: var(--fg-error);
	}
	.test {
		width: 72px;
		flex: none;
	}
	.extra input {
		width: 280px;
	}
	.saved {
		width: 280px;
		font-size: 12px;
		color: var(--fg-muted);
	}
</style>
