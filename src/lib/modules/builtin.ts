/**
 * Built-in modules — registered once at startup, before the shell renders.
 *
 * These follow exactly the same contract a third-party module would use;
 * the only difference is that they ship inside the app bundle. Views are
 * lazy-loaded through the registry, so startup cost stays flat.
 */
import { registerModule } from './registry';

// Activity-bar icon path data (24x24 viewBox, stroke style).
const ICON_EXPLORER =
	'M3 6a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6z';
const ICON_CHAT = 'M4 4h16v12H8l-4 4V4z';
const ICON_EDITOR = 'M8 6l-6 6 6 6M16 6l6 6-6 6';
const ICON_IMAGE = 'M4 5h16v14H4V5zm0 10l4-4 4 4 3-3 5 5';
const ICON_SETTINGS =
	'M12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8zm8.9 4a8.9 8.9 0 0 0-.1-1.2l2-1.6-2-3.4-2.4 1a9 9 0 0 0-2-1.2L16 3h-4l-.4 2.6a9 9 0 0 0-2 1.2l-2.4-1-2 3.4 2 1.6a8.9 8.9 0 0 0 0 2.4l-2 1.6 2 3.4 2.4-1a9 9 0 0 0 2 1.2L12 21h4l.4-2.6a9 9 0 0 0 2-1.2l2.4 1 2-3.4-2-1.6c.1-.4.1-.8.1-1.2z';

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