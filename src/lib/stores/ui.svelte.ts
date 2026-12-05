/**
 * Transient UI state: which view is shown, the opened workspace, and editor
 * tabs. Not persisted (a future session-restore feature may persist the
 * workspace path; tabs are rebuilt from disk on demand).
 */
import { listDir, readTextFile, writeTextFile, type DirEntry } from '../ipc';

/** One open file in the editor. */
export interface EditorTab {
	path: string;
	name: string;
	content: string;
	dirty: boolean;
}

/**
 * Explorer tree node: a directory entry plus its lazy-load UI state.
 * `children` stays null until the directory is expanded once.
 */
export interface TreeNode {
	entry: DirEntry;
	expanded: boolean;
	children: TreeNode[] | null;
	loading: boolean;
	error: string | null;
}

class UiStore {
	/** Module id shown in the main area; null = welcome screen. */
	mainView = $state<string | null>(null);
	/** Module id shown in the sidebar (activity bar selection). */
	sidebarView = $state<string | null>('core.explorer');
	/** Absolute path of the opened workspace folder. */
	workspacePath = $state<string | null>(null);
	/** Root of the explorer tree; null until a folder is opened. */
	rootNode = $state<TreeNode | null>(null);
	tabs = $state<EditorTab[]>([]);
	activeTabPath = $state<string | null>(null);
	statusMessage = $state<string | null>(null);

	get activeTab(): EditorTab | undefined {
		return this.tabs.find((tab) => tab.path === this.activeTabPath);
	}

	/** Opens (or focuses) a file tab and switches the main area to the editor. */
	async openFile(path: string): Promise<void> {
		const existing = this.tabs.find((tab) => tab.path === path);
		if (existing) {
			this.activeTabPath = path;
			this.mainView = 'core.editor';
			return;
		}
		try {
			const content = await readTextFile(path);
			const name = path.split('/').pop() ?? path;
			this.tabs = [...this.tabs, { path, name, content, dirty: false }];
			this.activeTabPath = path;
			this.mainView = 'core.editor';
		} catch (err) {
			this.statusMessage = String(err);
		}
	}

	closeTab(path: string): void {
		const idx = this.tabs.findIndex((tab) => tab.path === path);
		if (idx === -1) return;
		this.tabs = this.tabs.filter((tab) => tab.path !== path);
		if (this.activeTabPath === path) {
			const next = this.tabs[idx] ?? this.tabs[idx - 1];
			this.activeTabPath = next?.path ?? null;
			if (!this.activeTabPath) this.mainView = null;
		}
	}

	updateTabContent(path: string, content: string): void {
		const tab = this.tabs.find((tab) => tab.path === path);
		if (tab && tab.content !== content) {
			tab.content = content;
			tab.dirty = true;
		}
	}

	/** Saves the active tab through the atomic Rust write. */
	async saveActiveTab(): Promise<boolean> {
		const tab = this.activeTab;
		if (!tab || !tab.dirty) return false;
		try {
			await writeTextFile(tab.path, tab.content);
			tab.dirty = false;
			this.statusMessage = null;
			return true;
		} catch (err) {
			this.statusMessage = String(err);
			return false;
		}
	}

	/** Sets the workspace root and loads its first level. */
	async openWorkspace(path: string): Promise<void> {
		this.workspacePath = path;
		const name = path.split('/').filter(Boolean).pop() ?? path;
		this.rootNode = {
			entry: { name, path, is_dir: true },
			expanded: true,
			children: null,
			loading: true,
			error: null
		};
		await this.loadChildren(this.rootNode);
	}

	/** Loads one directory level into a node (first expansion or refresh). */
	async loadChildren(node: TreeNode): Promise<void> {
		node.loading = true;
		node.error = null;
		try {
			const entries = await listDir(node.entry.path);
			node.children = entries.map((entry) => ({
				entry,
				expanded: false,
				children: null,
				loading: false,
				error: null
			}));
		} catch (err) {
			node.error = String(err);
		}
		node.loading = false;
	}

	/** Toggles a directory node, lazy-loading its children on first expand. */
	async toggleNode(node: TreeNode): Promise<void> {
		if (!node.entry.is_dir) return;
		node.expanded = !node.expanded;
		if (node.expanded && node.children === null) {
			await this.loadChildren(node);
		}
	}
}

export const ui = new UiStore();