<script lang="ts">
/**
 * Main-area editor host: tab bar over a CodeMirror document. Registered as
 * module `core.editor`. Tab switching remounts the editor via {#key} so each
 * file gets a fresh CM6 state.
 */
import { onMount } from 'svelte';
import { listen } from '@tauri-apps/api/event';
import { readTextFile } from '../ipc';
import { ui } from '../stores/ui.svelte';
import CodeEditor from '../components/CodeEditor.svelte';
import { t } from '../i18n';

const active = $derived(ui.activeTab);

/** Open tabs without edits follow the disk: the model (or another program)
 *  writes a file that is open here, and the tab would keep showing the old
 *  text until a save runs into the changed-on-disk refusal. A tab with
 *  unsaved edits is never touched. */
async function followDisk(): Promise<void> {
	for (const path of ui.tabs.filter((tab) => !tab.dirty).map((tab) => tab.path)) {
		try {
			const { content, mtime_ms } = await readTextFile(path);
			// Looked up again after the read: the user may have typed meanwhile.
			const tab = ui.tabs.find((x) => x.path === path);
			if (!tab || tab.dirty || tab.baseMtime === mtime_ms) continue;
			tab.baseMtime = mtime_ms;
			if (tab.content !== content) tab.content = content;
		} catch {
			// Deleted or unreadable: the tab keeps what it shows.
		}
	}
}

onMount(() => {
	let timer: ReturnType<typeof setTimeout> | null = null;
	const unlisten = listen<string>('workspace://changed', (e) => {
		if (e.payload !== ui.workspacePath) return;
		// One save fires several events.
		if (timer) clearTimeout(timer);
		timer = setTimeout(() => void followDisk(), 500);
	});
	return () => {
		if (timer) clearTimeout(timer);
		void unlisten.then((off) => off()).catch(() => undefined);
	};
});
</script>

<div class="editor-host">
	{#if ui.tabs.length > 0}
		<div class="tabbar" role="tablist">
			{#each ui.tabs as tab (tab.path)}
				<div class:active={tab.path === ui.activeTabPath} role="tab" class="tab">
					<button
						type="button"
						class="tab-select"
						onclick={() => (ui.activeTabPath = tab.path)}
					>
						<span class:dirty={tab.dirty}>{tab.name}</span>
					</button>
					<button
						type="button"
						class="close"
						title={tab.dirty ? t('editor.closeTabDirty') : t('editor.closeTab')}
						onclick={() => ui.closeTab(tab.path)}>×</button
					>
				</div>
			{/each}
		</div>

		{#if active}
			<div class="doc">
				{#key active.path}
					<CodeEditor
						doc={active.content}
						filename={active.name}
						reveal={ui.reveal && ui.reveal.path === active.path ? ui.reveal : null}
						onRevealConsumed={() => (ui.reveal = null)}
						onChange={(doc) => ui.updateTabContent(active.path, doc)}
						onSave={() => void ui.saveActiveTab()}
					/>
				{/key}
			</div>
		{/if}
	{:else}
		<p class="hint">{t('shell.welcomeHint')}</p>
	{/if}
</div>

<style>
	.editor-host {
		display: flex;
		flex-direction: column;
		height: 100%;
	}
	.tabbar {
		display: flex;
		overflow-x: auto;
		border-bottom: 1px solid var(--border);
		background: var(--bg-panel);
		flex-shrink: 0;
	}
	.tab {
		display: flex;
		align-items: center;
		border-right: 1px solid var(--border);
		color: var(--fg-muted);
		font-size: 12px;
		white-space: nowrap;
	}
	.tab.active {
		background: var(--bg-main);
		color: var(--fg);
		box-shadow: inset 0 2px 0 var(--accent);
	}
	.tab .tab-select {
		border: none;
		background: transparent;
		color: inherit;
		font: inherit;
		padding: 6px 4px 6px 10px;
		cursor: pointer;
	}
	.tab .close {
		border: none;
		background: transparent;
		color: inherit;
		padding: 0 8px 0 4px;
		cursor: pointer;
		opacity: 0.5;
	}
	.tab .close:hover {
		opacity: 1;
	}
	.tab .dirty {
		font-style: italic;
	}
	.doc {
		flex: 1;
		min-height: 0;
	}
	.hint {
		color: var(--fg-muted);
		padding: 16px;
		font-size: 13px;
	}
</style>