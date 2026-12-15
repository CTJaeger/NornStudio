<script lang="ts">
/**
 * App shell — the single page of the studio (v0).
 *
 * Everything visible here is driven by the module registry: the activity bar
 * lists active sidebar modules, the sidebar and main areas render the lazy
 * views of the selected modules. Chat and Settings have fixed activity-bar
 * entry points; all other feature logic stays in modules.
 */
import { onMount, type Component } from 'svelte';
// Side-effect import registers the built-in modules; the icon constants are
// the single source for the fixed chat/tools/skills/settings entries below.
import {
	ICON_AGENTS,
	ICON_CHAT,
	ICON_GIT,
	ICON_JOURNAL,
	ICON_RULES,
	ICON_SETTINGS,
	ICON_SKILLS,
	ICON_TOOLS
} from '../lib/modules/builtin';
import { sidebarModules, allModules, loadView, isActive } from '../lib/modules/registry';
import { ui } from '../lib/stores/ui.svelte';
import { chat } from '../lib/stores/chat.svelte';
import { baseName } from '../lib/paths';
import { workspaces } from '../lib/stores/workspaces.svelte';
import { noteVisit, switchBack } from '../lib/sessions';
import { appInfo, type AppInfo } from '../lib/ipc';
import { preview } from '../lib/stores/preview.svelte';
import { terminal } from '../lib/stores/terminal.svelte';
import PreviewPanel from '../lib/components/PreviewPanel.svelte';
import TerminalPanel from '../lib/components/TerminalPanel.svelte';
import ProjectRail from '../lib/components/ProjectRail.svelte';
import { moduleName } from '../lib/components/settings/settingsSections';
import { t } from '../lib/i18n';

let info = $state<AppInfo | null>(null);
let sidebarComponent = $state<Component | null>(null);
let mainComponent = $state<Component | null>(null);

// Resizable sidebar: width persists across sessions.
const SIDEBAR_WIDTH_KEY = 'ai-studio.sidebar-width';
let sidebarWidth = $state(260);
let dragging = $state(false);
let draggingPreview = $state(false);
let draggingTerminal = $state(false);
let terminalHeight = $state(Number(localStorage.getItem('norn.terminal.height')) || 220);

onMount(async () => {
	const saved = Number(localStorage.getItem(SIDEBAR_WIDTH_KEY));
	if (saved >= 180 && saved <= 720) sidebarWidth = saved;
	void restoreView();
	void terminal.init();
	void preview.init();
	info = await appInfo();
	// No skills scan here: ChatView's mount preload runs the same scan
	// (pruning included) to fill the /name picker — a second scan at startup
	// would just walk every source twice.
});

// The native webview context menu offers "Reload", which reloads the WHOLE
// app: in-memory chat state and every running stream die with the page.
// Suppress it; the explorer carries a pane-only refresh button instead.
// A field one types in keeps its menu: there it is cut, copy and paste, and
// carries no "Reload".
// Marked text gets a menu of its own instead: copy, and nothing else.
let copyMenu = $state<{ x: number; y: number; text: string } | null>(null);
const COPY_MENU_WIDTH = 150;
const COPY_MENU_HEIGHT = 44;
const preventContextMenu = (e: MouseEvent): void => {
	if (e.target instanceof Element && e.target.closest('input, textarea, [contenteditable]')) return;
	// A menu of the app's own (a session, a file) has already answered.
	const answered = e.defaultPrevented;
	e.preventDefault();
	const text = answered ? '' : (window.getSelection()?.toString() ?? '');
	copyMenu = text.trim()
		? {
				x: Math.min(e.clientX, window.innerWidth - COPY_MENU_WIDTH - 8),
				y: Math.min(e.clientY, window.innerHeight - COPY_MENU_HEIGHT - 8),
				text
			}
		: null;
};
function copyMarked(): void {
	const text = copyMenu?.text;
	copyMenu = null;
	if (text) void navigator.clipboard.writeText(text).catch(() => document.execCommand('copy'));
}
onMount(() => {
	const close = (e: Event): void => {
		if (e.target instanceof Element && e.target.closest('.copy-menu')) return;
		copyMenu = null;
	};
	const onKey = (e: KeyboardEvent): void => {
		if (e.key === 'Escape') copyMenu = null;
	};
	document.addEventListener('contextmenu', preventContextMenu);
	document.addEventListener('pointerdown', close, true);
	document.addEventListener('wheel', close, true);
	document.addEventListener('keydown', onKey, true);
	window.addEventListener('blur', close);
	return () => {
		document.removeEventListener('contextmenu', preventContextMenu);
		document.removeEventListener('pointerdown', close, true);
		document.removeEventListener('wheel', close, true);
		document.removeEventListener('keydown', onKey, true);
		window.removeEventListener('blur', close);
	};
});

// Guard against out-of-order lazy loads when the user switches views fast.
let sidebarToken = 0;
$effect(() => {
	const id = ui.sidebarView;
	const mod = sidebarModules().find((m) => m.id === id);
	const token = ++sidebarToken;
	if (!mod) {
		sidebarComponent = null;
		return;
	}
	void loadView(mod)
		.then((v) => {
			if (token === sidebarToken) sidebarComponent = v.component as Component;
		})
		.catch((err: unknown) => {
			if (token === sidebarToken) {
				sidebarComponent = null;
				ui.setStatus(`${t('app.moduleFailed')}: ${mod.id} — ${String(err)}`);
			}
		});
});

let mainToken = 0;
$effect(() => {
	const id = ui.mainView;
	// Activation applies to main-surface modules too:
	// a deactivated module must not render even if something sets mainView.
	const mod = allModules().find((m) => m.id === id && m.surface === 'main' && isActive(m));
	const token = ++mainToken;
	if (!mod) {
		mainComponent = null;
		return;
	}
	void loadView(mod)
		.then((v) => {
			if (token === mainToken) mainComponent = v.component as Component;
		})
		.catch((err: unknown) => {
			if (token === mainToken) {
				mainComponent = null;
				ui.setStatus(`${t('app.moduleFailed')}: ${mod.id} — ${String(err)}`);
			}
		});
});

// Projects come right below the explorer.
const sidebars = $derived.by(() => {
	const list = sidebarModules().filter((m) => m.id !== 'core.projects');
	const projects = sidebarModules().find((m) => m.id === 'core.projects');
	if (projects) list.splice(list.findIndex((m) => m.id === 'core.explorer') + 1, 0, projects);
	return list;
});

function toggleSidebar(id: string): void {
	ui.sidebarView = ui.sidebarView === id ? null : id;
	// The project tree on the left, the chat beside it.
	if (ui.sidebarView === 'core.projects' && ui.workspacePath) ui.mainView = 'core.chat';
}
// Local AI Tools (Phase 1b): main-surface module with a fixed activity-bar
// entry (like Chat), hidden when the module is deactivated in Settings.
const toolsModule = allModules().find((m) => m.id === 'core.tools');
// Skills library (Phase 1c): same fixed-entry pattern as the tools.
const skillsModule = allModules().find((m) => m.id === 'core.skills');
// Commit graph (Phase 2d): the repository page, same fixed-entry pattern.
const gitModule = allModules().find((m) => m.id === 'core.git');
// Agents follow view (Phase 3b/3c): same fixed-entry pattern — the chat
// strip segment is a shortcut while a task runs, not the only door.
const agentsModule = allModules().find((m) => m.id === 'core.agents');
const journalModule = allModules().find((m) => m.id === 'core.journal');
// Project workspaces (4a): the organisation page, fixed entry above chat.
const projectsModule = allModules().find((m) => m.id === 'core.projects');
// Rules page (Phase 5): every rule source in one view, same fixed entry.
const rulesModule = allModules().find((m) => m.id === 'core.rules');

/** Rail toggle (4a): re-clicking the active entry leaves the module — with a
 *  project open that means its chat surface (the workspace home), without one
 *  the welcome screen. Files and tools overlay the chat, never replace it
 *  with a dead end. */
function toggleMain(id: string): void {
	ui.mainView = ui.mainView === id ? (ui.workspacePath ? 'core.chat' : null) : id;
}

// Session memory (4a): record the project's last view and tab paths as they
// change, so reopening the project restores them. All notes skip the restore
// window: they read the LIVE ui state, and during a swap that state belongs
// to the project being left, not the one being restored. The view note also
// never records the image viewer (it needs an open image), the projects page
// (the overview is where projects are opened FROM, so recording it would
// land the next open back on the page the user just left) or the rules page
// (project-independent settings, same reason as projects).
$effect(() => {
	const view = ui.mainView;
	const path = ui.workspacePath;
	if (ui.restoring) return;
	if (
		path === null ||
		view === null ||
		view === 'core.imageviewer' ||
		view === 'core.projects' ||
		view === 'core.rules'
	) {
		return;
	}
	workspaces.noteView(path, view);
});

$effect(() => {
	const tabs = ui.tabs;
	const path = ui.workspacePath;
	if (ui.restoring) return;
	if (path === null) return;
	workspaces.noteEditorTabs(path, tabs.map((tab) => tab.path));
});

$effect(() => {
	const tabs = chat.chatTabs;
	const path = ui.workspacePath;
	if (ui.restoring) return;
	if (path === null) return;
	workspaces.noteChatTabs(path, tabs);
});

// Project conversations (4a): switching projects restores the conversation it
// remembers; the active one is recorded back into the session.
$effect(() => {
	chat.applyProjectConversation();
});
// Ctrl+Tab flips between the last two chats, also across projects.
$effect(() => noteVisit(chat.activeId));

// The preview shows a page of one project: another project closes it.
let previewProject: string | null | undefined;
$effect(() => {
	const path = ui.workspacePath;
	if (previewProject !== undefined && path !== previewProject && (preview.shown || preview.state.open)) preview.close();
	previewProject = path;
});
function onShortcut(e: KeyboardEvent): void {
	if (e.key !== 'Tab' || !e.ctrlKey || e.altKey || e.metaKey) return;
	e.preventDefault();
	e.stopPropagation();
	if (!e.repeat) switchBack();
}
// Closing the window mid-turn asks first.
$effect(() => {
	ui.setTurnRunning(chat.runningCount > 0);
});
$effect(() => {
	if (ui.restoring) return;
	chat.noteActiveConversation();
});

// Overlay fix (4a): leaving the editor by any route other than closing its
// last tab retires the return target, so it always names the view the user
// came from most recently.
$effect(() => {
	const view = ui.mainView;
	if (view !== null && view !== 'core.editor') ui.editorReturnTo = null;
});

const projectName = $derived(workspaces.project(ui.workspacePath)?.label ?? null);

// Startup shows what was open when the app closed: the sidebar view, the
// project with its session, and the page on top of it.
const VIEW_KEY = 'norn.view';
let viewRestored = $state(false);

async function restoreView(): Promise<void> {
	try {
		const raw: unknown = JSON.parse(localStorage.getItem(VIEW_KEY) ?? 'null');
		if (raw === null || typeof raw !== 'object') return;
		const { sidebar, main } = raw as { sidebar?: unknown; main?: unknown };
		if (sidebar === null || sidebarModules().some((m) => m.id === sidebar)) {
			ui.sidebarView = sidebar as string | null;
		}
		const path = workspaces.currentPath;
		if (path !== null && (await workspaces.pathExists(path)) && ui.workspacePath === null) {
			chat.init();
			await ui.openWorkspace(path);
		}
		// Editor and image come back with the project's session or not at all.
		const mod = allModules().find((m) => m.id === main && m.surface === 'main');
		if (mod && isActive(mod) && mod.id !== 'core.editor' && mod.id !== 'core.imageviewer') {
			ui.mainView = mod.id;
		}
	} catch {
		// Nothing usable was saved: the welcome screen.
	} finally {
		viewRestored = true;
	}
}

$effect(() => {
	const view = { sidebar: ui.sidebarView, main: ui.mainView };
	if (viewRestored) localStorage.setItem(VIEW_KEY, JSON.stringify(view));
});

// Module names come from the shared helper (settingsSections) so the
// activity bar and the settings pages can never disagree on a name.
</script>

<svelte:window onkeydowncapture={onShortcut} />

<div
	class="shell"
	style:grid-template-columns={ui.sidebarView && sidebarComponent
		? `44px ${sidebarWidth}px 5px 1fr`
		: '44px 0 0 1fr'}
>
	<nav class="activity" aria-label={t('app.activityBar')}>
		{#each sidebars as mod (mod.id)}
			<button
				class:active={ui.sidebarView === mod.id}
				data-tip={moduleName(mod)}
				aria-label={moduleName(mod)}
				onclick={() => toggleSidebar(mod.id)}
			>
				<svg
					viewBox="0 0 24 24"
					width="20"
					height="20"
					fill="none"
					stroke="currentColor"
					stroke-width="1.75"
					stroke-linecap="round"
					stroke-linejoin="round"
				>
					<!-- Strato-set inner markup (assets/icons/strato). -->
					{@html mod.icon}
				</svg>
			</button>
		{/each}
		<span class="spacer"></span>
		<!-- Chat-first core: chat is a main-surface module with a fixed entry
		     point in the activity bar (same pattern as Settings). -->
		<button
			class:active={ui.mainView === 'core.chat'}
			data-tip={t('chat.title')}
			aria-label={t('chat.title')}
			onclick={() => toggleMain('core.chat')}
		>
			<svg
				viewBox="0 0 24 24"
				width="20"
				height="20"
				fill="none"
				stroke="currentColor"
				stroke-width="1.75"
				stroke-linecap="round"
				stroke-linejoin="round"
			>
				<!-- Strato-set inner markup (assets/icons/strato). -->
				{@html ICON_CHAT}
			</svg>
		</button>
		<!-- Rules (Phase 5): all rule sources on one page, below Projects. -->
		{#if rulesModule && isActive(rulesModule)}
			<button
				class:active={ui.mainView === 'core.rules'}
				data-tip={moduleName(rulesModule)}
				aria-label={moduleName(rulesModule)}
				onclick={() => toggleMain('core.rules')}
			>
				<svg
					viewBox="0 0 24 24"
					width="20"
					height="20"
					fill="none"
					stroke="currentColor"
					stroke-width="1.75"
					stroke-linecap="round"
					stroke-linejoin="round"
				>
					<!-- Strato-set inner markup (assets/icons/strato). -->
					{@html ICON_RULES}
				</svg>
			</button>
		{/if}
		{#if agentsModule && isActive(agentsModule)}
			<button
				class:active={ui.mainView === 'core.agents'}
				data-tip={moduleName(agentsModule)}
				aria-label={moduleName(agentsModule)}
				onclick={() => toggleMain('core.agents')}
			>
				<svg
					viewBox="0 0 24 24"
					width="20"
					height="20"
					fill="none"
					stroke="currentColor"
					stroke-width="1.75"
					stroke-linecap="round"
					stroke-linejoin="round"
				>
					<!-- Strato-set inner markup (assets/icons/strato). -->
					{@html ICON_AGENTS}
				</svg>
			</button>
		{/if}
		{#if journalModule && isActive(journalModule)}
			<button
				class:active={ui.mainView === 'core.journal'}
				data-tip={moduleName(journalModule)}
				aria-label={moduleName(journalModule)}
				onclick={() => toggleMain('core.journal')}
			>
				<svg
					viewBox="0 0 24 24"
					width="20"
					height="20"
					fill="none"
					stroke="currentColor"
					stroke-width="1.75"
					stroke-linecap="round"
					stroke-linejoin="round"
				>
					<!-- Strato-set inner markup (assets/icons/strato). -->
					{@html ICON_JOURNAL}
				</svg>
			</button>
		{/if}
		{#if toolsModule && isActive(toolsModule)}
			<button
				class:active={ui.mainView === 'core.tools'}
				data-tip={moduleName(toolsModule)}
				aria-label={moduleName(toolsModule)}
				onclick={() => toggleMain('core.tools')}
			>
				<svg
					viewBox="0 0 24 24"
					width="20"
					height="20"
					fill="none"
					stroke="currentColor"
					stroke-width="1.75"
					stroke-linecap="round"
					stroke-linejoin="round"
				>
					<!-- Strato-set inner markup (assets/icons/strato). -->
					{@html ICON_TOOLS}
				</svg>
			</button>
		{/if}
		{#if skillsModule && isActive(skillsModule)}
			<button
				class:active={ui.mainView === 'core.skills'}
				data-tip={moduleName(skillsModule)}
				aria-label={moduleName(skillsModule)}
				onclick={() => toggleMain('core.skills')}
			>
				<svg
					viewBox="0 0 24 24"
					width="20"
					height="20"
					fill="none"
					stroke="currentColor"
					stroke-width="1.75"
					stroke-linecap="round"
					stroke-linejoin="round"
				>
					<!-- Strato-set inner markup (assets/icons/strato). -->
					{@html ICON_SKILLS}
				</svg>
			</button>
		{/if}
		{#if gitModule && isActive(gitModule)}
			<button
				class:active={ui.mainView === 'core.git'}
				data-tip={moduleName(gitModule)}
				aria-label={moduleName(gitModule)}
				onclick={() => toggleMain('core.git')}
			>
				<svg
					viewBox="0 0 24 24"
					width="20"
					height="20"
					fill="none"
					stroke="currentColor"
					stroke-width="1.75"
					stroke-linecap="round"
					stroke-linejoin="round"
				>
					<!-- Strato-set inner markup (assets/icons/strato). -->
					{@html ICON_GIT}
				</svg>
			</button>
		{/if}
		<button
			class:active={ui.mainView === 'core.settings'}
			data-tip={t('shell.settings')}
			aria-label={t('shell.settings')}
			onclick={() => toggleMain('core.settings')}
		>
			<svg
				viewBox="0 0 24 24"
				width="20"
				height="20"
				fill="none"
				stroke="currentColor"
				stroke-width="1.75"
				stroke-linecap="round"
				stroke-linejoin="round"
			>
				<!-- Strato-set inner markup (assets/icons/strato). -->
				{@html ICON_SETTINGS}
			</svg>
		</button>
	</nav>

	{#if ui.sidebarView && sidebarComponent}
		{@const Sidebar = sidebarComponent}
		<aside class="sidebar">
			<Sidebar />
		</aside>
		<div
			class="splitter"
			class:dragging
			role="separator"
			aria-orientation="vertical"
			aria-label={t('shell.resizeSidebar')}
			tabindex="-1"
			onpointerdown={(e) => {
				(e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
				dragging = true;
			}}
			onpointermove={(e) => {
				if (!dragging) return;
				sidebarWidth = Math.min(720, Math.max(180, sidebarWidth + e.movementX));
			}}
			onlostpointercapture={() => {
				dragging = false;
				localStorage.setItem(SIDEBAR_WIDTH_KEY, String(Math.round(sidebarWidth)));
			}}
		></div>
	{/if}

	<main class="main">
		<div class="work">
		<div class="work-main">
		{#if mainComponent}
			{@const Main = mainComponent}
			<Main />
		{:else}
			<div class="welcome">
				<img class="logo" src="/favicon.png" alt="" width="96" height="96" />
				<h1>{t('shell.welcome')}</h1>
				<p>{t('shell.welcomeHint')}</p>
				{#if ui.recentFolders.length > 0}
					<div class="recent">
						<h2>{t('shell.recentFolders')}</h2>
						{#each ui.recentFolders as path (path)}
							{@const name = baseName(path)}
							<!-- role=button, not <button>: the webview's button UA style
								collapses/mis-sizes a flex or overflow-hidden stack (the
								path line was invisible inside it); a div lays out predictably. -->
							<div
								role="button"
								tabindex="0"
								class="recent-item"
								onclick={() => void ui.openWorkspace(path)}
								onkeydown={(e) => {
									if (e.key === 'Enter' || e.key === ' ') void ui.openWorkspace(path);
								}}
							>
								<span class="recent-name">{name}</span>
								<span class="recent-path">{path}</span>
							</div>
						{/each}
					</div>
				{/if}
			</div>
		{/if}
		</div>
		{#if preview.shown}
			<div
				class="splitter-v"
				class:dragging={draggingPreview}
				role="separator"
				aria-orientation="vertical"
				aria-label={t('preview.resize')}
				tabindex="-1"
				onpointerdown={(e) => {
					(e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
					draggingPreview = true;
				}}
				onpointermove={(e) => {
					if (!draggingPreview) return;
					preview.width = Math.min(window.innerWidth - 420, Math.max(320, preview.width - e.movementX));
				}}
				onlostpointercapture={() => {
					draggingPreview = false;
					preview.saveWidth();
				}}
			></div>
			<div class="work-side" style:width="{preview.width}px">
				<PreviewPanel />
			</div>
		{/if}
		{#if ui.sidebarView === 'core.projects'}
			<!-- The summary rail belongs to the projects page: the overview of
			     what the model wrote and what steers it, beside the tree
			     (user ask 2026-12-12). -->
			<div class="work-side changes-side">
				<ProjectRail />
			</div>
		{/if}
		</div>
		{#if terminal.open}
			<div
				class="splitter-h"
				class:dragging={draggingTerminal}
				role="separator"
				aria-orientation="horizontal"
				aria-label={t('terminal.resize')}
				tabindex="-1"
				onpointerdown={(e) => {
					(e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
					draggingTerminal = true;
				}}
				onpointermove={(e) => {
					if (!draggingTerminal) return;
					terminalHeight = Math.min(window.innerHeight - 200, Math.max(100, terminalHeight - e.movementY));
				}}
				onlostpointercapture={() => {
					draggingTerminal = false;
					localStorage.setItem('norn.terminal.height', String(Math.round(terminalHeight)));
				}}
			></div>
			<TerminalPanel height={terminalHeight} />
		{/if}
	</main>

	<footer class="statusbar">
		<!-- Project name (4a) doubles as the quick switcher: clicking opens
		     the projects page; without a project the folder shows as before. -->
		<span
			class="status-project"
			title={t('shell.projectSwitch')}
			role="button"
			tabindex="0"
			onclick={() => {
				if (projectsModule && isActive(projectsModule)) ui.sidebarView = 'core.projects';
			}}
			onkeydown={(e) => {
				if ((e.key === 'Enter' || e.key === ' ') && projectsModule && isActive(projectsModule)) {
					ui.sidebarView = 'core.projects';
				}
			}}
		>
			{projectName ?? ui.workspacePath ?? t('shell.noFolder')}
		</span>
		{#if chat.runningCount > 0}
			<!-- 4c: parallel turns — the strip names how many run at once. -->
			<span class="status-running" title={t('chat.runningTurnsHint')}>
				{t('chat.runningTurns').replace('{n}', String(chat.runningCount))}
			</span>
		{/if}
		{#if ui.activities.length > 0}
			<!-- "Working" signal: a long operation must
			     never look like a freeze. Names what is running (compaction,
			     streaming, provider test); several can run at once. -->
			<span class="status-activity">
				<span class="activity-spinner" aria-hidden="true"></span>
				<span class="activity-label">{ui.activities.map((a) => a.label).join(' · ')}</span>
			</span>
		{/if}
		{#if ui.statusMessage}
			<span class={ui.statusKind === 'ok' ? 'status-ok' : 'status-error'}>{ui.statusMessage}</span>
			<!-- C11: errors stay until replaced — give the user the dismiss
			     click instead of a message they cannot clear. -->
			<button
				type="button"
				class="status-dismiss"
				title={t('shell.dismissStatus')}
				aria-label={t('shell.dismissStatus')}
				onclick={() => ui.setStatus(null)}>×</button
			>
		{/if}
		<span class="spacer"></span>
		<button
			type="button"
			class="status-toggle"
			class:on={terminal.open}
			onclick={() => (terminal.open = !terminal.open)}
		>
			{terminal.running > 0
				? t('terminal.runningCount').replace('{n}', String(terminal.running))
				: t('terminal.title')}
		</button>
		<button
			type="button"
			class="status-toggle"
			class:on={preview.shown}
			onclick={() => (preview.shown = !preview.shown)}>{t('preview.title')}</button
		>
		{#if info}<span>{info.name} {info.version}</span>{/if}
	</footer>
</div>

{#if copyMenu}
	<div class="copy-menu" style:left="{copyMenu.x}px" style:top="{copyMenu.y}px">
		<button onmousedown={(e) => e.preventDefault()} onclick={copyMarked}>{t('common.copy')}</button>
	</div>
{/if}

<style>
	.copy-menu {
		position: fixed;
		z-index: 60;
		display: flex;
		flex-direction: column;
		width: 150px;
		padding: 5px;
		border: 1px solid var(--border);
		border-radius: 10px;
		background: var(--bg-main);
		box-shadow: 0 8px 24px rgba(0, 0, 0, 0.16);
	}
	.copy-menu button {
		border: none;
		background: transparent;
		font-size: 13px;
		text-align: left;
	}
	.copy-menu button:hover {
		background: var(--bg-hover);
	}
	.shell {
		display: grid;
		grid-template-rows: 1fr 24px;
		grid-template-areas:
			'activity sidebar split main'
			'status status status status';
		height: 100vh;
		width: 100vw;
		overflow: hidden;
		background: var(--bg-main);
		color: var(--fg);
	}
	.activity {
		grid-area: activity;
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 4px;
		padding: 8px 0;
		background: var(--bg-activity);
		border-right: 1px solid var(--border);
	}
	.activity button {
		position: relative;
		width: 36px;
		height: 36px;
		display: grid;
		place-items: center;
		border: none;
		border-radius: 8px;
		background: transparent;
		color: var(--fg-muted);
		cursor: pointer;
	}
	.activity button::after {
		content: attr(data-tip);
		position: absolute;
		left: calc(100% + 8px);
		top: 50%;
		transform: translateY(-50%);
		z-index: 60;
		padding: 4px 9px;
		border: 1px solid var(--border);
		border-radius: 6px;
		background: var(--bg-main);
		color: var(--fg);
		font-size: 12px;
		white-space: nowrap;
		box-shadow: 0 4px 12px rgba(0, 0, 0, 0.14);
		pointer-events: none;
		opacity: 0;
		visibility: hidden;
	}
	.activity button:hover::after,
	.activity button:focus-visible::after {
		opacity: 1;
		visibility: visible;
		transition: opacity 0.1s 0.3s;
	}
	.activity button:hover {
		background: var(--bg-hover);
		color: var(--fg);
	}
	.activity button.active {
		color: var(--accent);
		background: var(--bg-hover);
	}
	.sidebar {
		grid-area: sidebar;
		width: 100%;
		overflow: hidden;
		background: var(--bg-panel);
		border-right: 1px solid var(--border);
	}
	.splitter {
		grid-area: split;
		cursor: col-resize;
		background: transparent;
		touch-action: none;
	}
	.splitter:hover,
	.splitter.dragging {
		background: var(--accent);
	}
	.main {
		grid-area: main;
		display: flex;
		flex-direction: column;
		min-width: 0;
		min-height: 0;
		overflow: hidden;
	}
	.work {
		display: flex;
		flex: 1;
		min-height: 0;
	}
	.work-main {
		flex: 1;
		min-width: 0;
		min-height: 0;
		overflow: hidden;
	}
	.work-side {
		flex: none;
		min-width: 0;
		border-left: 1px solid var(--border);
	}
	.changes-side {
		width: 320px;
		display: flex;
		flex-direction: column;
		min-height: 0;
		overflow: hidden;
	}
	.splitter-v {
		flex: none;
		width: 5px;
		margin-right: -5px;
		position: relative;
		z-index: 5;
		cursor: col-resize;
		touch-action: none;
	}
	.splitter-v:hover,
	.splitter-v.dragging {
		background: var(--accent);
	}
	.splitter-h {
		flex: none;
		height: 5px;
		margin-bottom: -5px;
		position: relative;
		z-index: 5;
		cursor: row-resize;
		touch-action: none;
	}
	.splitter-h:hover,
	.splitter-h.dragging {
		background: var(--accent);
	}
	.status-toggle {
		height: 18px;
		padding: 0 8px;
		border: none;
		border-radius: 4px;
		background: none;
		font-size: 11px;
		color: var(--fg-muted);
	}
	.status-toggle:hover {
		background: var(--bg-hover);
		color: var(--fg);
	}
	.status-toggle.on {
		color: var(--fg);
	}
	.welcome {
		display: grid;
		place-content: center;
		height: 100%;
		text-align: center;
		color: var(--fg-muted);
	}
	.welcome .logo {
		margin: 0 auto 12px;
		border-radius: 18px;
		display: block;
	}
	.welcome h1 {
		font-size: 20px;
		font-weight: 600;
		color: var(--fg);
	}
	.recent {
		margin-top: 28px;
		display: flex;
		flex-direction: column;
		gap: 6px;
		align-items: stretch;
		width: min(420px, 80%);
		margin-inline: auto;
		text-align: left;
	}
	.recent h2 {
		font-size: 11px;
		font-weight: 600;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		color: var(--fg-muted);
		margin: 0 0 2px;
		text-align: center;
	}
	/* Block layout, NOT flex: a flex item with overflow:hidden (the ellipsis
	   below) collapses to zero height inside a <button> — the path line was
	   invisible because of it. Block spans ellipsize the same way. */
	.recent-item {
		display: block;
		padding: 8px 12px;
		border: 1px solid var(--border);
		border-radius: 8px;
		background: var(--bg-panel);
		color: var(--fg);
		cursor: pointer;
		text-align: left;
	}
	.recent-item:hover {
		background: var(--bg-hover);
	}
	.recent-name {
		display: block;
		font-size: 13px;
		font-weight: 500;
	}
	.recent-path {
		display: block;
		margin-top: 2px;
		font-size: 11px;
		color: var(--fg-muted);
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.statusbar {
		grid-area: status;
		display: flex;
		align-items: center;
		gap: 12px;
		padding: 0 10px;
		font-size: 11px;
		color: var(--fg-muted);
		background: var(--bg-activity);
		border-top: 1px solid var(--border);
		overflow: hidden;
		white-space: nowrap;
	}
	.status-project {
		cursor: pointer;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.status-project:hover {
		color: var(--fg);
		text-decoration: underline;
	}
	.status-running {
		color: var(--accent);
		flex-shrink: 0;
	}
	.status-error {
		color: var(--fg-error);
		overflow: hidden;
		text-overflow: ellipsis;
	}
	.status-ok {
		color: var(--fg-success);
		overflow: hidden;
		text-overflow: ellipsis;
	}
	.status-dismiss {
		border: none;
		background: transparent;
		color: var(--fg-muted);
		cursor: pointer;
		padding: 0 2px;
		font-size: 12px;
		line-height: 1;
	}
	.status-dismiss:hover {
		color: var(--fg);
	}
	.status-activity {
		display: inline-flex;
		align-items: center;
		gap: 6px;
		color: var(--fg-muted);
		min-width: 0;
	}
	.activity-label {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.activity-spinner {
		width: 10px;
		height: 10px;
		flex-shrink: 0;
		border: 2px solid var(--border);
		border-top-color: var(--accent);
		border-radius: 50%;
		animation: activity-spin 0.8s linear infinite;
	}
	@keyframes activity-spin {
		to {
			transform: rotate(360deg);
		}
	}
	@media (prefers-reduced-motion: reduce) {
		.activity-spinner {
			animation: none;
		}
	}
	.spacer {
		flex: 1;
	}
</style>