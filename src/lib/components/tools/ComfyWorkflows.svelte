<script lang="ts">
/**
 * ComfyUI's official templates that run on one server: checked on demand
 * (the server's template list against the model files it holds), each one
 * switched on or off for the model's `run_comfy_workflow` tool.
 */
import { onMount } from 'svelte';
import { t } from '../../i18n';
import {
	comfyWorkflowsGet,
	comfyWorkflowsScan,
	comfyWorkflowSwitch,
	type ComfyCatalog
} from '../../ipc';

let { base }: { base: string } = $props();

let catalog = $state<ComfyCatalog | null>(null);
let checking = $state(false);
let error = $state<string | null>(null);

const onCount = $derived(
	catalog ? catalog.workflows.filter((w) => !catalog!.off.includes(w.name)).length : 0
);

onMount(async () => {
	try {
		catalog = await comfyWorkflowsGet(base);
	} catch {
		catalog = null;
	}
});

async function check(): Promise<void> {
	checking = true;
	error = null;
	try {
		catalog = await comfyWorkflowsScan(base);
	} catch (e) {
		error = String(e);
	} finally {
		checking = false;
	}
}

async function toggle(name: string): Promise<void> {
	if (!catalog) return;
	try {
		catalog = await comfyWorkflowSwitch(base, name, catalog.off.includes(name));
	} catch (e) {
		error = String(e);
	}
}

function hint(w: ComfyCatalog['workflows'][number]): string {
	const fields = [...w.params.map((p) => p.label), ...w.files.map((f) => `${f.label} (${f.kind})`)];
	return `${w.title}\n${fields.join(', ')}`;
}
</script>

<div class="flows">
	<div class="head">
		<span class="label">{t('tools.workflows')}</span>
		{#if catalog}
			<span class="count">
				{catalog.workflows.length === 0
					? t('tools.workflowsNone')
					: t('tools.workflowsCount')
							.replace('{n}', String(catalog.workflows.length))
							.replace('{on}', String(onCount))}
			</span>
		{/if}
		<button class="check" onclick={() => void check()} disabled={checking}>
			{checking ? t('tools.workflowsChecking') : t('tools.workflowsCheck')}
		</button>
	</div>
	{#if error}
		<div class="error" title={error}>{error}</div>
	{/if}
	{#if catalog && catalog.workflows.length > 0}
		<div class="list">
			{#each catalog.workflows as w (w.name)}
				<button
					class="flow"
					class:off={catalog.off.includes(w.name)}
					title={hint(w)}
					onclick={() => void toggle(w.name)}
				>
					<span class="media">{w.media}</span>{w.title}
				</button>
			{/each}
		</div>
	{/if}
</div>

<style>
	.flows {
		display: flex;
		flex-direction: column;
		gap: 4px;
		margin-top: 2px;
	}
	.head {
		display: flex;
		align-items: center;
		gap: 8px;
	}
	.label {
		font-size: 11px;
		font-weight: 600;
	}
	.count {
		font-size: 11px;
		color: var(--fg-muted);
	}
	.check {
		font-size: 11px;
		min-width: 112px;
	}
	.error {
		font-size: 11px;
		color: var(--fg-error);
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.list {
		display: flex;
		flex-wrap: wrap;
		gap: 4px;
	}
	.flow {
		font-size: 10px;
		padding: 1px 6px;
		border-radius: 4px;
		border: 1px solid var(--border);
		background: var(--bg-hover);
		color: var(--fg);
		max-width: 260px;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.flow.off {
		background: transparent;
		color: var(--fg-muted);
		text-decoration: line-through;
	}
	.media {
		color: var(--fg-muted);
		margin-right: 4px;
		text-transform: uppercase;
		font-size: 9px;
	}
</style>
