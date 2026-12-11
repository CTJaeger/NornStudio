/**
 * Built-in modules — registered once at startup, before the shell renders.
 *
 * These follow exactly the same contract a third-party module would use;
 * the only difference is that they ship inside the app bundle. Views are
 * lazy-loaded through the registry, so startup cost stays flat.
 */
import { registerModule } from './registry';

// Activity-bar icon markup: the inner SVG of the Strato set
// (assets/icons/strato/*.svg, 24x24 viewBox). The shell wraps it in an svg
// with the set's stroke defaults; keep new icons in that grammar.
export const ICON_EXPLORER = `<path d="M3 7.2A2.2 2.2 0 0 1 5.2 5h3.6l2.2 2.2h7.8A2.2 2.2 0 0 1 21 9.4v8.4a2.2 2.2 0 0 1-2.2 2.2H5.2A2.2 2.2 0 0 1 3 17.8Z" fill="#6c93ff" fill-opacity="0.32"/>`;
export const ICON_CHAT = `<path d="M21 14.6a2.4 2.4 0 0 1-2.4 2.4H8.2L4 21V5.4A2.4 2.4 0 0 1 6.4 3h12.2A2.4 2.4 0 0 1 21 5.4Z" fill="#6c93ff" fill-opacity="0.32"/><path d="M8.6 9.8h.01M12 9.8h.01M15.4 9.8h.01"/>`;
export const ICON_EDITOR = `<path d="M14.2 3.2H6.6a2.2 2.2 0 0 0-2.2 2.2v13.2a2.2 2.2 0 0 0 2.2 2.2h10.8a2.2 2.2 0 0 0 2.2-2.2V8.8Z" fill="#6c93ff" fill-opacity="0.32"/><path d="M14.2 3.2V8.8h5.6M8.4 13h7.2M8.4 16.4h4.8"/>`;
export const ICON_IMAGE = `<path d="M4 5.4h16v13.2H4Z" fill="#6c93ff" fill-opacity="0.32"/><path d="M4 15.6l4.4-4.4 3.6 3.6 2.8-2.8 5.2 5.2"/><circle cx="9.2" cy="9.2" r="1.4"/>`;
export const ICON_TOOLS = `<path d="M4.6 4h14.8a1.6 1.6 0 0 1 1.6 1.6v3.2a1.6 1.6 0 0 1-1.6 1.6H4.6A1.6 1.6 0 0 1 3 8.8V5.6A1.6 1.6 0 0 1 4.6 4Z" fill="#6c93ff" fill-opacity="0.32"/><path d="M4.6 13.6h14.8a1.6 1.6 0 0 1 1.6 1.6v3.2a1.6 1.6 0 0 1-1.6 1.6H4.6a1.6 1.6 0 0 1-1.6-1.6v-3.2a1.6 1.6 0 0 1 1.6-1.6Z"/><path d="M6.8 7.2h.01M6.8 16.8h.01M10.6 7.2h3.6M10.6 16.8h3.6"/>`;
// Skills: a stack of layers — reusable instruction packs stacked up.
export const ICON_SKILLS = `<path d="M12 3.2 20.6 8 12 12.8 3.4 8Z" fill="#6c93ff" fill-opacity="0.32"/><path d="M3.4 12 12 16.8 20.6 12"/><path d="M3.4 16 12 20.8 20.6 16"/>`;
export const ICON_SETTINGS = `<path d="M10.34 5.82L10.47 2.83L13.53 2.83L13.66 5.82A6.4 6.4 0 0 1 15.2 6.46L15.2 6.46L17.4 4.43L19.57 6.6L17.54 8.8A6.4 6.4 0 0 1 18.18 10.34L18.18 10.34L21.17 10.47L21.17 13.53L18.18 13.66A6.4 6.4 0 0 1 17.54 15.2L17.54 15.2L19.57 17.4L17.4 19.57L15.2 17.54A6.4 6.4 0 0 1 13.66 18.18L13.66 18.18L13.53 21.17L10.47 21.17L10.34 18.18A6.4 6.4 0 0 1 8.8 17.54L8.8 17.54L6.6 19.57L4.43 17.4L6.46 15.2A6.4 6.4 0 0 1 5.82 13.66L5.82 13.66L2.83 13.53L2.83 10.47L5.82 10.34A6.4 6.4 0 0 1 6.46 8.8L6.46 8.8L4.43 6.6L6.6 4.43L8.8 6.46Z"/><circle cx="12" cy="12" r="2.8" fill="#6c93ff" fill-opacity="0.32"/>`;

registerModule({
	id: 'core.explorer',
	name: 'Explorer',
	version: '0.1.0',
	description: 'Workspace file tree with lazy loading; opens files in the editor.',
	surface: 'sidebar',
	icon: ICON_EXPLORER,
	defaultActive: true,
	settingsSchema: [],
	load: async () => ({ component: (await import('../views/ExplorerView.svelte')).default })
});

registerModule({
	id: 'core.chat',
	name: 'Chat',
	version: '0.1.0',
	description: 'Multi-provider AI chat with streaming, key vault and slot governor.',
	// Chat-first core: the conversation lives in the main area, opened from
	// the activity bar (like Settings), not squeezed into the sidebar.
	surface: 'main',
	icon: ICON_CHAT,
	defaultActive: true,
	settingsSchema: [],
	load: async () => ({ component: (await import('../views/ChatView.svelte')).default })
});

/** Projects (4a): the organisation page's entry — a filled folder with list
 *  rows inside (Strato grammar: one fill shape plus stroke paths, 24x24). */
export const ICON_PROJECTS = `<path d="M3 7.2A2.2 2.2 0 0 1 5.2 5h3.6l2.2 2.2h7.8A2.2 2.2 0 0 1 21 9.4v8.4a2.2 2.2 0 0 1-2.2 2.2H5.2A2.2 2.2 0 0 1 3 17.8Z" fill="#6c93ff" fill-opacity="0.32"/><path d="M7.4 12.4h9.2M7.4 15.8h5.6"/>`;

/** Sessions: a tree — one filled project node with its session rows
 *  (Strato grammar: one fill shape plus stroke paths, 24x24). */
export const ICON_SESSIONS = `<path d="M3.5 4h7v4.4h-7Z" fill="#6c93ff" fill-opacity="0.32"/><path d="M6 8.4v10.2h4.5M6 12.8h4.5M13 12.8h7.5M13 18.6h7.5"/>`;

registerModule({
	id: 'core.sessions',
	name: 'Sessions',
	version: '0.1.0',
	description: 'Session tree: every project with its named chat sessions.',
	surface: 'sidebar',
	icon: ICON_SESSIONS,
	defaultActive: true,
	settingsSchema: [],
	load: async () => ({ component: (await import('../views/SessionsView.svelte')).default })
});

registerModule({
	id: 'core.projects',
	name: 'Projects',
	version: '0.1.0',
	description:
		'Project workspaces: register folders, reopen them with their session (chats, tabs, view), assign and find chats.',
	surface: 'main',
	icon: ICON_PROJECTS,
	defaultActive: true,
	settingsSchema: [],
	load: async () => ({ component: (await import('../views/ProjectsView.svelte')).default })
});

/** Rules (5): the rules page's entry — a filled sheet with rule lines
 *  (Strato grammar: one fill shape plus stroke paths, 24x24). */
export const ICON_RULES = `<path d="M6 3.5h9.5L19 7v13.5H6Z" fill="#6c93ff" fill-opacity="0.32"/><path d="M15.5 3.5V7H19M9.2 11h5.6M9.2 14h5.6M9.2 17h3.8"/>`;

registerModule({
	id: 'core.rules',
	name: 'Rules',
	version: '0.1.0',
	description:
		'All rule sources in one page: the global agent rules (~/.agents/AGENTS.md), the project AGENTS.md/NORN.md and the provider instructions — view, create and edit.',
	surface: 'main',
	icon: ICON_RULES,
	defaultActive: true,
	settingsSchema: [],
	load: async () => ({ component: (await import('../views/RulesView.svelte')).default })
});

registerModule({
	id: 'core.editor',
	name: 'Editor',
	version: '0.1.0',
	description: 'CodeMirror 6 editor with syntax highlighting and atomic save.',
	surface: 'main',
	icon: ICON_EDITOR,
	defaultActive: true,
	settingsSchema: [],
	load: async () => ({ component: (await import('../views/EditorHost.svelte')).default })
});

registerModule({
	id: 'core.imageviewer',
	name: 'Image Viewer',
	version: '0.1.0',
	description: 'Built-in image viewer with zoom — opens images from the Explorer in-app.',
	surface: 'main',
	icon: ICON_IMAGE,
	defaultActive: true,
	settingsSchema: [],
	load: async () => ({ component: (await import('../views/ImageViewerView.svelte')).default })
});

registerModule({
	id: 'core.settings',
	name: 'Settings',
	version: '0.1.0',
	description: 'Theme, language, and module management.',
	surface: 'main',
	icon: ICON_SETTINGS,
	defaultActive: true,
	settingsSchema: [],
	load: async () => ({ component: (await import('../views/SettingsView.svelte')).default })
});

registerModule({
	id: 'core.tools',
	name: 'Local AI Tools',
	version: '0.1.0',
	description:
		'Discovers local AI servers (Ollama, llama.cpp, LM Studio, ComfyUI, Stable Diffusion WebUI, Imagination Studio) and registered endpoints; text tools become chat providers.',
	surface: 'main',
	icon: ICON_TOOLS,
	defaultActive: true,
	settingsSchema: [
		{
			key: 'scanOnOpen',
			label: 'Scan when opened',
			type: 'boolean',
			default: true,
			description:
				'Probe the localhost defaults and registered endpoints when the Tools view opens.'
		},
		{
			key: 'autoRescan',
			label: 'Auto-rescan while open',
			type: 'boolean',
			default: false,
			description: 'Re-probe every minute while the Tools view stays open.'
		}
	],
	load: async () => ({ component: (await import('../views/ToolsView.svelte')).default })
});

registerModule({
	id: 'core.skills',
	name: 'Skills',
	version: '0.1.0',
	description:
		'Skill library: Markdown instruction documents from user-managed sources; invoked in chat with /name and delivered as a system section.',
	surface: 'main',
	icon: ICON_SKILLS,
	defaultActive: true,
	settingsSchema: [],
	load: async () => ({ component: (await import('../views/SkillsView.svelte')).default })
});

// Agents: a task tree in the Strato grammar — one filled root node, two
// satellite nodes, stroked connectors (24x24).
export const ICON_AGENTS = `<circle cx="5.5" cy="12" r="2.8" fill="#6c93ff" fill-opacity="0.32"/><circle cx="18.5" cy="6.5" r="2.4"/><circle cx="18.5" cy="17.5" r="2.4"/><path d="M8.3 12h4.4l3.5-4.5M8.3 12h4.4l3.5 4.5"/>`;

registerModule({
	id: 'core.agents',
	name: 'Agents',
	version: '0.1.0',
	description:
		'Follow view for agent work: the live task tree (conversation → task → tool steps) with status, elapsed, live detail and per-task stop.',
	surface: 'main',
	icon: ICON_AGENTS,
	defaultActive: true,
	settingsSchema: [],
	load: async () => ({ component: (await import('../views/AgentsView.svelte')).default })
});

// Journal: a page with its entries ticked off (24x24).
export const ICON_JOURNAL = `<path d="M5 3.4h14v17.2H5Z" fill="#6c93ff" fill-opacity="0.32"/><path d="M8 8.2l1 1 1.8-2M8 14.6l1 1 1.8-2M13.2 8.4h3M13.2 14.8h3"/>`;

registerModule({
	id: 'core.journal',
	name: 'Journal',
	version: '0.1.0',
	description: 'Every command, file and web access of the model, with who allowed it.',
	surface: 'main',
	icon: ICON_JOURNAL,
	defaultActive: true,
	settingsSchema: [],
	load: async () => ({ component: (await import('../views/JournalView.svelte')).default })
});
// GitHub: a hub mark — one filled core node with spokes to satellite nodes
// (Strato grammar: a single fill shape plus stroke paths, 24x24).
export const ICON_GITHUB = `<circle cx="12" cy="12" r="2.7" fill="#6c93ff" fill-opacity="0.32"/><path d="M12 9.3V4.6M12 14.7v4.7M9.6 10.6 5.6 8.3M14.4 10.6l4-2.3M9.6 13.4l-4 2.3M14.4 13.4l4 2.3"/>`;

registerModule({
	id: 'core.github',
	name: 'GitHub',
	version: '0.1.0',
	description:
		'GitHub connection: token vault, gh credential import, repository list and one-click clone into the open workspace.',
	surface: 'sidebar',
	icon: ICON_GITHUB,
	defaultActive: true,
	settingsSchema: [
		{
			key: 'baseUrl',
			label: 'API base URL',
			type: 'string',
			default: 'https://github.com',
			description:
				'github.com, or the base URL of your GitHub Enterprise server; /api/v3 is appended when the base does not name an API path.'
		}
	],
	load: async () => ({ component: (await import('../views/GitHubView.svelte')).default })
});

/** Source control (2c): a changes page with a plus badge — the activity-bar
 *  counterpart of the explorer's git bar. */
export const ICON_SOURCE_CONTROL = `<path d="M14 3.5H7a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V9.5Z" fill="#6c93ff" fill-opacity="0.32"/><path d="M14 3.5v6h5M8.5 13h7M8.5 16.5h4"/><circle cx="17" cy="17" r="3.2" fill="#6c93ff" fill-opacity="0.32"/><path d="M17 15.4v3.2M15.4 17h3.2"/>`;

registerModule({
	id: 'core.scm',
	name: 'Source Control',
	version: '0.1.0',
	description:
		'Source control: changed files with stage/unstage, diff viewer, commit box, branch switcher and pull/push for the open workspace.',
	surface: 'sidebar',
	icon: ICON_SOURCE_CONTROL,
	defaultActive: true,
	settingsSchema: [],
	load: async () => ({ component: (await import('../views/SourceControlView.svelte')).default })
});

/** Repository graph (2d): the Strato git mark — a trunk with a side branch —
 *  reused as the activity-bar entry for the commit-graph page. */
export const ICON_GIT = `<circle cx="6.5" cy="5" r="2.1" fill="#6c93ff" fill-opacity="0.32"/><circle cx="6.5" cy="19" r="2.1" fill="#6c93ff" fill-opacity="0.32"/><circle cx="17.5" cy="9.5" r="2.1" fill="#6c93ff" fill-opacity="0.32"/><path d="M6.5 7.1v9.8"/><path d="M17.5 11.6c0 3.2-2.6 4.6-5.6 5-1.9.3-3.2 1-4.1 1.9"/>`;

registerModule({
	id: 'core.git',
	name: 'Repository',
	version: '0.2.0',
	description:
		'Repository page: commit graph with lanes and merge curves, plus the GitHub pull requests and issues of the origin remote with comments.',
	surface: 'main',
	icon: ICON_GIT,
	defaultActive: true,
	settingsSchema: [],
	load: async () => ({ component: (await import('../views/RepositoryView.svelte')).default })
});
