/**
 * Transient UI state: which view is shown, the opened workspace, and editor
 * tabs. Tabs are rebuilt from disk on demand; the recent-folders list and the
 * project registry (workspaces store) persist across sessions.
 */
import {
	closeWindowConfirmed,
	fsCreateDir,
	fsCreateFile,
	fsDelete,
	fsRename,
	listDir,
	readImageFile,
	readTextFile,
	setDirtyTabs,
	fileBackupRestore,
	watchWorkspace,
	writeTextFile,
	type DirEntry
} from '../ipc';
import { listen } from '@tauri-apps/api/event';
import { mimeForName } from '../media';
import { t } from '../i18n';
import { git } from './git.svelte';
import { baseName, dirName, joinPath, pathKey, pathWithin } from '../paths';
import { saveLocal } from './storage';
import { workspaces, MAX_RESTORE_TABS, type ProjectSession } from './workspaces.svelte';
import { allModules, isActive } from '../modules/registry';

/** One open file in the editor. */
export interface EditorTab {
	path: string;
	name: string;
	content: string;
	dirty: boolean;
	/** The disk mtime this tab's content was read with (or last saved at);
	 *  saves compare against it so an external edit is never clobbered (S9).
	 *  Null = unknown (e.g. a tab restored before the mtime existed). */
	baseMtime: number | null;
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

/** A binary file (image) shown in the built-in viewer. */
export interface ImageDoc {
	path: string;
	name: string;
	/** Blob URL; revoked when replaced. */
	url: string;
	size: number;
}

/** How long a transient 'ok' status message stays in the status bar before
 *  it auto-clears (a completed-action note, not something to keep around). */
const OK_STATUS_MS = 6000;
/** A failure stays longer, to be read — but not for good: one that sits
 *  in the bar for an hour says nothing about now. The × closes it sooner. */
const ERROR_STATUS_MS = 20000;

/** Welcome-screen shortcut list: the most recently opened folders. */
const RECENT_FOLDERS_KEY = 'norn.recentFolders';
const MAX_RECENT_FOLDERS = 5;

/** Quiet time after the last workspace-change event before the tree reloads,
 *  and the longest a steady stream of events (a long build) may put it off. */
const WATCH_DEBOUNCE_MS = 400;
const WATCH_MAX_WAIT_MS = 2500;

function loadRecentFolders(): string[] {
	try {
		const raw = JSON.parse(localStorage.getItem(RECENT_FOLDERS_KEY) ?? '[]');
		if (!Array.isArray(raw)) return [];
		return raw.filter((p): p is string => typeof p === 'string').slice(0, MAX_RECENT_FOLDERS);
	} catch {
		return [];
	}
}

class UiStore {
	/** Debounce for workspace-change events: one save fires several, and the
	 *  tree reload walks every expanded directory. */
	private watchDebounce: ReturnType<typeof setTimeout> | null = null;
	/** When the pending reload was first asked for (the max-wait anchor). */
	private watchSince = 0;

	constructor() {
		// Filesystem changes anywhere in the workspace (chat file tools,
		// external editors, scripts) refresh the tree in place. The event names
		// the watched root: events for another project than the open one are
		// dropped (a replaced watcher's stragglers must not reload this tree).
		void listen<string>('workspace://changed', (e) => {
			if (e.payload !== this.workspacePath) return;
			const now = Date.now();
			if (this.watchDebounce) clearTimeout(this.watchDebounce);
			else this.watchSince = now;
			// Every event restarts the quiet time, but never past the max wait:
			// during a long build the tree would otherwise not refresh at all.
			const wait = Math.max(
				0,
				Math.min(WATCH_DEBOUNCE_MS, this.watchSince + WATCH_MAX_WAIT_MS - now)
			);
			this.watchDebounce = setTimeout(() => {
				this.watchDebounce = null;
				void this.reloadWorkspace();
				void this.reloadCleanTabs();
			}, wait);
		}).catch(() => undefined);
		// Rust refuses the window close while a tab is dirty (C6) and asks
		// here; confirming arms the one-shot close on the Rust side.
		void listen('app://confirm-close', () => {
			const reasons: string[] = [];
			if (this.tabs.some((tab) => tab.dirty)) reasons.push(t('app.closeConfirm'));
			if (this.turnRunning) reasons.push(t('app.closeRunningConfirm'));
			if (reasons.length === 0 || window.confirm(reasons.join('\n\n'))) {
				void closeWindowConfirmed().catch(() => undefined);
			}
		}).catch(() => undefined);
	}

	/** Module id shown in the main area; null = welcome screen. */
	mainView = $state<string | null>(null);
	/** Module id shown in the sidebar (activity bar selection). */
	sidebarView = $state<string | null>('core.explorer');
	/** Absolute path of the opened workspace folder. */
	workspacePath = $state<string | null>(null);
	/** Most recently opened folders, newest first (welcome-screen shortcut). */
	recentFolders = $state<string[]>(loadRecentFolders());
	/** Root of the explorer tree; null until a folder is opened. */
	rootNode = $state<TreeNode | null>(null);
	tabs = $state<EditorTab[]>([]);
	activeTabPath = $state<string | null>(null);
	statusMessage = $state<string | null>(null);
	/** Styling for statusMessage: 'error' (the default) renders in the error
	 *  colour and stays for a while; 'ok' is a transient success note that
	 *  renders in the success colour and auto-clears — a success must not
	 *  render as an error, and must not linger in the status bar. */
	statusKind = $state<'error' | 'ok'>('error');
	/** Auto-clear timer for a transient 'ok' status message. */
	private statusTimer: ReturnType<typeof setTimeout> | null = null;
	/** Inline rename in progress (2.5): the row's path and the draft text. */
	renamingPath = $state<string | null>(null);
	renameDraft = $state('');
	/** HTML5 drag & drop (2.5): the dragged row's path and the current drop
	 *  target directory row, for the highlight. */
	dragSource = $state<string | null>(null);
	dragOverPath = $state<string | null>(null);
	/** Right-click context menu (2.5): the row it was opened on plus the
	 *  viewport position; null = closed. ExplorerView renders the menu. */
	contextMenu = $state<{ path: string; x: number; y: number } | null>(null);
	/** Active long-running operations, each with a stable id and the label the
	 *  status bar shows. Non-empty = the app is working; the bar names them so a
	 *  long operation never looks like a freeze. The
	 *  array is reassigned (not mutated) so Svelte observes every change. */
	activities = $state<{ id: string; label: string }[]>([]);
	/** In-flight file reads, keyed by path (duplicate-open guard). */
	private opening = new Map<string, Promise<void>>();
	/** Debounced timer for the dirty-tab sync to Rust (C6). */
	private dirtySyncTimer: ReturnType<typeof setTimeout> | null = null;
	/** Monotonic request counter so the latest open click wins. */
	private openSeq = 0;
	/** Bumped on every project switch: an in-flight file read from the
	 *  previous project must not append into, or steal focus from, the
	 *  session being restored (a project switch is not an open click). */
	private openGen = 0;
	/** Set while openWorkspace swaps a project's session: the shell's
	 *  session-note effects read the LIVE ui state, so recording during the
	 *  swap would write the state being left into the session being
	 *  restored. Reactive: an effect that stopped here runs again after. */
	restoring = $state(false);
	/** Image currently shown in the viewer, if any. */
	image = $state<ImageDoc | null>(null);
	/** The main view shown before the viewer took over — its close button
	 *  returns here (without it the only way back was the activity bar). */
	imageReturnTo: string | null = null;
	/** The main view shown before the editor took over (4a overlay fix):
	 *  closing the last tab returns here, so opening a file overlays the
	 *  chat instead of ending it. Cleared whenever the editor is left by any
	 *  other route (the shell's view-change effect), so the return target is
	 *  always the view the user came from most recently. */
	editorReturnTo: string | null = null;
	/** Pending "open at line" request (Phase 3c findings): the editor host
	 *  consumes it and scrolls CodeMirror to the line. `seq` makes every
	 *  request a new value even for the same line. */
	reveal = $state<{ path: string; line: number; seq: number } | null>(null);
	private revealSeq = 0;

	/**
	 * Sets the footer status message. `kind` picks the styling: errors (the
	 * default) render in the error colour and stay until replaced; 'ok' is a
	 * transient success note that auto-clears after a few seconds so it never
	 * lingers across turns or screen changes. Passing null
	 * clears the message.
	 */
	setStatus(msg: string | null, kind: 'error' | 'ok' = 'error'): void {
		if (this.statusTimer !== null) {
			clearTimeout(this.statusTimer);
			this.statusTimer = null;
		}
		this.statusMessage = msg;
		this.statusKind = kind;
		if (msg !== null) {
			this.statusTimer = setTimeout(
				() => {
					this.statusMessage = null;
					this.statusKind = 'error';
					this.statusTimer = null;
				},
				kind === 'ok' ? OK_STATUS_MS : ERROR_STATUS_MS
			);
		}
	}

	/**
	 * Marks an operation running (`label` names it in the status bar) or clears
	 * it (label null). The id matches the set/clear pair, so an operation only
	 * removes its own entry; several can run at once and are shown together.
	 * Callers must clear in a `finally` so no path leaves a stuck "working"
	 * signal — a long operation must never look like a freeze.
	 *
	 * Idempotent on purpose: the array is only reassigned when the entry
	 * actually changes. A no-op reassign would give the array a new identity
	 * on every call, and callers that run inside an $effect (the agents app-bar
	 * signal) track the read below — a fresh identity per run would retrigger
	 * the effect forever (effect_update_depth_exceeded).
	 */
	setActivity(id: string, label: string | null): void {
		const current = this.activities.find((a) => a.id === id);
		if (label === null) {
			if (current === undefined) return;
			this.activities = this.activities.filter((a) => a.id !== id);
		} else {
			if (current !== undefined && current.label === label) return;
			this.activities = [...this.activities.filter((a) => a.id !== id), { id, label }];
		}
	}

	/** Opens an image in the built-in viewer as a blob URL (view images
	 *  in-app, no external application). */
	async openImage(path: string): Promise<void> {
		try {
			const buf = await readImageFile(path);
			const name = path.split(/[/\\]/).pop() ?? path;
			const url = URL.createObjectURL(new Blob([buf], { type: mimeForName(name) }));
			if (this.image) URL.revokeObjectURL(this.image.url);
			this.image = { path, name, url, size: buf.byteLength };
			// Remember where we came from so the viewer's close button can go
			// back (only when entering from another view — replacing an image
			// already in the viewer keeps the current return target).
			if (this.mainView !== 'core.imageviewer') this.imageReturnTo = this.mainView;
			this.mainView = 'core.imageviewer';
		} catch (err) {
			this.setStatus(String(err));
		}
	}

	/** Closes the built-in viewer and returns to the view that opened it. */
	closeImage(): void {
		if (this.image) URL.revokeObjectURL(this.image.url);
		this.image = null;
		this.mainView = this.imageReturnTo;
		this.imageReturnTo = null;
	}

	get activeTab(): EditorTab | undefined {
		return this.tabs.find((tab) => tab.path === this.activeTabPath);
	}

	/**
	 * Opens (or focuses) a file tab and switches the main area to the editor.
	 *
	 * Race guards: an in-flight map prevents a double
	 * click from starting two reads of the same path and appending duplicate
	 * tabs; a request sequence makes the *latest* click win, so a slow read
	 * for an earlier click cannot steal focus back.
	 */
	async openFile(path: string): Promise<void> {
		// One file, one tab: callers spell the same file differently (`/` or
		// `\`, drive letter case), and a second tab would hold its own content.
		const key = pathKey(path);
		const existing = this.tabs.find((tab) => pathKey(tab.path) === key);
		if (existing) {
			this.activeTabPath = existing.path;
			if (this.mainView !== 'core.editor') this.editorReturnTo = this.mainView;
			this.mainView = 'core.editor';
			return;
		}
		const seq = ++this.openSeq;
		const gen = this.openGen;
		let pending = this.opening.get(key);
		if (!pending) {
			pending = (async () => {
				try {
					const { content, mtime_ms } = await readTextFile(path);
					// Re-check after the await: a concurrent open may have won,
					// and a project switch (openGen) invalidates the whole read —
					// its tab must not land in the session being restored.
					if (gen === this.openGen && !this.tabs.some((tab) => pathKey(tab.path) === key)) {
						const name = path.split(/[/\\]/).pop() ?? path;
						this.tabs = [
							...this.tabs,
							{ path, name, content, dirty: false, baseMtime: mtime_ms }
						];
						this.syncDirtySoon();
					}
					if (gen === this.openGen && seq === this.openSeq) {
						this.activeTabPath =
							this.tabs.find((tab) => pathKey(tab.path) === key)?.path ?? path;
						if (this.mainView !== 'core.editor') this.editorReturnTo = this.mainView;
						this.mainView = 'core.editor';
					}
				} catch (err) {
					this.setStatus(String(err));
				} finally {
					this.opening.delete(key);
				}
			})();
			this.opening.set(key, pending);
		}
		await pending;
	}

	/** Opens `path` in the editor and asks it to scroll to `line` (1-based) —
	 *  the findings list's jump-to-line (Phase 3c). */
	revealLine(path: string, line: number): void {
		this.reveal = { path, line, seq: ++this.revealSeq };
		void this.openFile(path);
	}

	/** A chat turn is running: closing the window asks first. */
	private turnRunning = false;
	setTurnRunning(running: boolean): void {
		if (this.turnRunning === running) return;
		this.turnRunning = running;
		this.syncDirtySoon();
	}

	/** C6: tell Rust whether closing would lose something — a dirty tab or a
	 *  running turn (the window-close guard reads it). Debounced — typing flips dirty on every keystroke and must not
	 *  cost an IPC round per keystroke. */
	private syncDirtySoon(): void {
		if (this.dirtySyncTimer) clearTimeout(this.dirtySyncTimer);
		this.dirtySyncTimer = setTimeout(() => {
			this.dirtySyncTimer = null;
			const dirty = this.turnRunning || this.tabs.some((tab) => tab.dirty);
			void setDirtyTabs(dirty).catch(() => undefined);
		}, 300);
	}

	/** Brings an overwritten version of a file back. An open tab is reopened;
	 *  one with unsaved edits asks first and can call it off. */
	async restoreVersion(path: string, atMs: number): Promise<boolean> {
		const wasOpen = this.tabs.some((tab) => tab.path === path);
		if (wasOpen) this.closeTab(path);
		if (this.tabs.some((tab) => tab.path === path)) return false;
		let done = false;
		try {
			await fileBackupRestore(path, atMs);
			done = true;
			this.setStatus(t('explorer.restored'), 'ok');
		} catch (err) {
			this.setStatus(String(err));
		}
		if (wasOpen) await this.openFile(path);
		return done;
	}

	closeTab(path: string): void {
		const idx = this.tabs.findIndex((tab) => tab.path === path);
		if (idx === -1) return;
		// C6: a dirty tab asks before it goes — closing is the one click that
		// cannot be undone.
		const tab = this.tabs[idx];
		if (tab.dirty && !window.confirm(t('editor.discardTab'))) return;
		this.tabs = this.tabs.filter((tab) => tab.path !== path);
		this.syncDirtySoon();
		if (this.activeTabPath === path) {
			const next = this.tabs[idx] ?? this.tabs[idx - 1];
			this.activeTabPath = next?.path ?? null;
			// Last tab closed: overlay fix (4a) — fall back to the view that
			// opened the editor, then the project's chat surface; the welcome
			// screen only when no project is open.
			if (!this.activeTabPath) {
				this.mainView = this.editorReturnTo ?? (this.workspacePath ? 'core.chat' : null);
			}
		}
	}

	updateTabContent(path: string, content: string): void {
		const tab = this.tabs.find((tab) => tab.path === path);
		if (tab && tab.content !== content) {
			tab.content = content;
			tab.dirty = true;
			this.syncDirtySoon();
		}
	}

	/** Saves the active tab through the atomic Rust write. */
	async saveActiveTab(): Promise<boolean> {
		const tab = this.activeTab;
		if (!tab || !tab.dirty) return false;
		try {
			// S9: hand over the mtime this content came from; a conflict
			// surfaces as an error status and keeps the tab dirty. The fresh
			// mtime becomes the base for the next save.
			const sent = tab.content;
			tab.baseMtime = await writeTextFile(tab.path, sent, tab.baseMtime);
			// Typed on while the write ran: that text is not on disk, so the
			// tab stays dirty and closing it still asks.
			tab.dirty = tab.content !== sent;
			this.syncDirtySoon();
			this.setStatus(null);
			return true;
		} catch (err) {
			this.setStatus(String(err));
			return false;
		}
	}

	/** Opens a folder as a project: sets the root, loads the tree, and
	 *  restores the project's session (tabs, last view) so the app lands
	 *  exactly where the project was left. Switching projects replaces the
	 *  tab set, so unsaved tabs are asked about first — never dropped
	 *  silently. */
	async openWorkspace(path: string): Promise<void> {
		if (this.tabs.some((tab) => tab.dirty) && !window.confirm(t('editor.projectSwitchConfirm'))) {
			return;
		}
		this.restoring = true;
		this.openGen++;
		const gen = this.openGen;
		try {
			this.workspacePath = path;
			const session = workspaces.openProject(path);
			// 2a: the git store keys its status cache off the workspace root.
			git.setWorkspace(path);
			const next = [path, ...this.recentFolders.filter((p) => p !== path)].slice(
				0,
				MAX_RECENT_FOLDERS
			);
			this.recentFolders = next;
			saveLocal(RECENT_FOLDERS_KEY, JSON.stringify(next));
			// Live tree refresh for files that appear while the folder is open.
			void watchWorkspace(path).catch(() => undefined);
			const name = baseName(path);
			const root: TreeNode = {
				entry: { name, path, is_dir: true, is_symlink: false, cyclic: false },
				expanded: true,
				children: null,
				loading: true,
				error: null
			};
			// Load the children BEFORE the node enters the tree: $state wraps the
			// assigned object in a proxy, and mutating the raw object does not
			// notify — the tree would render empty until a collapse/expand
			// re-render happens to re-read the loaded children.
			await this.loadChildren(root);
			// A later switch superseded this one while the listing ran: its tree
			// must not land under the project that is open now.
			if (gen !== this.openGen) return;
			this.rootNode = root;
			await this.restoreSession(session, gen);
		} finally {
			// A later switch superseded this one: it owns the flag now.
			if (gen === this.openGen) this.restoring = false;
		}
	}

	/** Rebuilds the editor tabs a project session remembered — the paths are
	 *  re-read from disk (capped), a vanished file is skipped with one status
	 *  note rather than restored as a phantom tab — and shows the view the
	 *  project was last on (its chat surface when never opened before). */
	private async restoreSession(session: ProjectSession, gen: number): Promise<void> {
		const paths = session.editorTabs.slice(0, MAX_RESTORE_TABS);
		// Parallel reads: the cap bounds the batch, and the cost of the batch
		// is the slowest read, not the sum of all of them.
		const reads = await Promise.allSettled(paths.map((p) => readTextFile(p)));
		// A later project switch superseded this restore: its reads are
		// wasted, but its tabs/view must not land under this project.
		if (gen !== this.openGen) return;
		const restored: EditorTab[] = [];
		let missing = 0;
		for (let i = 0; i < paths.length; i++) {
			const read = reads[i];
			if (read.status === 'fulfilled') {
				restored.push({
					path: paths[i],
					name: baseName(paths[i]),
					content: read.value.content,
					dirty: false,
					baseMtime: read.value.mtime_ms
				});
			} else {
				missing++;
			}
		}
		this.tabs = restored;
		this.activeTabPath = restored[0]?.path ?? null;
		// C6: the tab set was replaced without any edit — tell Rust again so
		// the window-close guard does not keep refusing on a stale flag.
		this.syncDirtySoon();
		if (missing > 0) {
			this.setStatus(t('shell.restoredTabsMissing').replace('{n}', String(missing)), 'ok');
		}
		// A recorded overview page is normalized away: landing back on the
		// projects page after clicking Open would keep the user stuck there.
		const view = session.lastView === 'core.projects' ? null : session.lastView;
		// A module deactivated since the session was written must not open to
		// a blank area — the chat surface is the fallback.
		const target = view ?? 'core.chat';
		const mod = allModules().find((m) => m.id === target);
		this.mainView = mod !== undefined && isActive(mod) ? target : 'core.chat';
	}

	/** Leaves the current project without opening another: welcome screen,
	 *  tree and tabs gone. The registry entry and its session stay — leaving
	 *  a project is not removing it (that is the Projects page's decision). */
	closeProject(): void {
		if (this.tabs.some((tab) => tab.dirty) && !window.confirm(t('editor.closeProjectConfirm'))) {
			return;
		}
		workspaces.closeProject();
		this.workspacePath = null;
		this.rootNode = null;
		this.tabs = [];
		this.activeTabPath = null;
		this.editorReturnTo = null;
		// The viewer's blob URL and return slot belong to the open session.
		if (this.image) {
			URL.revokeObjectURL(this.image.url);
			this.image = null;
		}
		this.imageReturnTo = null;
		this.syncDirtySoon();
		this.mainView = null;
		git.setWorkspace(null);
		this.setStatus(null);
	}

	/** Reloads the opened workspace tree IN PLACE (expansion state kept):
	 *  new or removed files appear without collapsing and re-expanding by
	 *  hand. Expanded directories are reloaded recursively; collapsed ones
	 *  keep their lazy children until they are expanded again. */
	async reloadWorkspace(): Promise<void> {
		if (this.rootNode) await this.reloadNode(this.rootNode);
	}

	/** Open tabs follow the disk: a tab without unsaved edits whose file was
	 *  changed elsewhere (the model's file tools, another editor, a branch
	 *  switch) takes the new content. A tab with edits is left alone — its
	 *  save reports the conflict. */
	private async reloadCleanTabs(): Promise<void> {
		const gen = this.openGen;
		for (const path of this.tabs.filter((tab) => !tab.dirty).map((tab) => tab.path)) {
			let read;
			try {
				read = await readTextFile(path);
			} catch {
				// Gone or unreadable now: the tab keeps what it shows.
				continue;
			}
			if (gen !== this.openGen) return;
			// Looked up again after the await: the tab may be closed, renamed
			// or typed into by now.
			const tab = this.tabs.find((tab) => tab.path === path);
			if (!tab || tab.dirty || read.mtime_ms === tab.baseMtime) continue;
			if (tab.content !== read.content) tab.content = read.content;
			tab.baseMtime = read.mtime_ms;
		}
	}

	private async reloadNode(node: TreeNode): Promise<void> {
		const previous = new Map(
			(node.children ?? []).map((child) => [child.entry.path, child])
		);
		node.loading = true;
		node.error = null;
		try {
			const { entries, truncated } = await listDir(node.entry.path);
			// Existing paths keep their node (with expansion state and loaded
			// children); the recursion below refreshes those anyway, so a
			// carried-over node never shows stale content for long.
			node.children = entries.map((entry) => {
				const old = previous.get(entry.path);
				if (old) {
					old.entry = entry;
					return old;
				}
				return { entry, expanded: false, children: null, loading: false, error: null };
			});
			if (truncated) {
				this.setStatus(t('explorer.truncated').replace('{path}', node.entry.path));
			}
		} catch (err) {
			node.loading = false;
			node.error = String(err);
			return;
		}
		node.loading = false;
		for (const child of node.children ?? []) {
			if (child.expanded) await this.reloadNode(child);
		}
	}

	/** Loads one directory level into a node (first expansion or refresh). */
	async loadChildren(node: TreeNode): Promise<void> {
		node.loading = true;
		node.error = null;
		try {
			const { entries, truncated } = await listDir(node.entry.path);
			node.children = entries.map((entry) => ({
				entry,
				expanded: false,
				children: null,
				loading: false,
				error: null
			}));
			if (truncated) {
				this.setStatus(t('explorer.truncated').replace('{path}', node.entry.path));
			}
		} catch (err) {
			node.error = String(err);
		}
		node.loading = false;
	}

	/** Toggles a directory node, lazy-loading its children on first expand. */
	async toggleNode(node: TreeNode): Promise<void> {
		if (!node.entry.is_dir) return;
		// S7: a symlink resolving into its own ancestor would grow an infinite
		// tree — the node stays collapsed and says why.
		if (node.entry.cyclic) {
			this.setStatus(t('explorer.cyclicLink'));
			return;
		}
		node.expanded = !node.expanded;
		if (node.expanded && node.children === null) {
			await this.loadChildren(node);
		}
	}

	/** Finds the tree node for an absolute path, or null when the path is
	 *  under a collapsed ancestor (the tree is lazy, so it may not exist). */
	private findNode(path: string): TreeNode | null {
		const walk = (node: TreeNode): TreeNode | null => {
			if (node.entry.path === path) return node;
			for (const child of node.children ?? []) {
				const hit = walk(child);
				if (hit) return hit;
			}
			return null;
		};
		return this.rootNode ? walk(this.rootNode) : null;
	}

	/** Reloads one directory node in place; falls back to the full reload when
	 *  the directory is not in the loaded tree (collapsed ancestors). */
	private async refreshNode(path: string): Promise<void> {
		const node = this.findNode(path);
		if (node) await this.reloadNode(node);
		else await this.reloadWorkspace();
	}

	/** Explorer file management (2.5): create a file or folder in a directory.
	 *  The child name is validated and refused twice by Rust (already exists,
	 *  in-flight); here it only guards the empty/separator-free name. */
	async createEntry(parentPath: string, name: string, isDir: boolean): Promise<void> {
		if (name === '' || /[\\/]/.test(name)) {
			this.setStatus(t('explorer.invalidName'));
			return;
		}
		try {
			if (isDir) await fsCreateDir(joinPath(parentPath, name));
			else await fsCreateFile(joinPath(parentPath, name));
		} catch (err) {
			this.setStatus(String(err));
			return;
		}
		this.setStatus(t('explorer.created').replace('{name}', name), 'ok');
		await this.refreshNode(parentPath);
		void git.refresh();
	}

	private isWorkspaceRoot(path: string): boolean {
		return this.workspacePath !== null && pathWithin(this.workspacePath, path) === '';
	}

	/** Renames a tree entry to `newName` in the same directory; open tabs that
	 *  point at the entry — or, for a folder, at anything inside it — follow
	 *  the new path so saving keeps working. */
	async renameEntry(oldPath: string, newName: string): Promise<void> {
		if (newName === '' || /[\\/]/.test(newName)) {
			this.setStatus(t('explorer.invalidName'));
			return;
		}
		// Not the project folder itself: every stored path would go stale.
		if (this.isWorkspaceRoot(oldPath)) return;
		const parentPath = dirName(oldPath);
		const target = joinPath(parentPath, newName);
		try {
			await fsRename(oldPath, target);
		} catch (err) {
			this.setStatus(String(err));
			return;
		}
		const moved = (path: string): string => {
			const rel = pathWithin(oldPath, path);
			if (rel === null) return path;
			return rel === '' ? target : target + path.slice(oldPath.length);
		};
		this.tabs = this.tabs.map((tab) => {
			const path = moved(tab.path);
			return path === tab.path ? tab : { ...tab, path, name: baseName(path) };
		});
		if (this.activeTabPath) this.activeTabPath = moved(this.activeTabPath);
		this.setStatus(t('explorer.renamed').replace('{name}', newName), 'ok');
		await this.refreshNode(parentPath);
		void git.refresh();
	}

	/** Moves an entry into another directory (drag & drop). Own-subtree moves
	 *  are refused client-side and again by Rust; tabs under the moved entry
	 *  are rewritten to keep their editor state. */
	async moveEntry(sourcePath: string, targetDir: string): Promise<void> {
		const name = baseName(sourcePath);
		const target = joinPath(targetDir, name);
		if (this.isWorkspaceRoot(sourcePath)) return;
		if (pathWithin(sourcePath, targetDir) !== null) {
			this.setStatus(t('explorer.moveIntoSelf'));
			return;
		}
		const oldParent = dirName(sourcePath);
		try {
			await fsRename(sourcePath, target);
		} catch (err) {
			this.setStatus(String(err));
			return;
		}
		const moved = (path: string): string => {
			const rel = pathWithin(sourcePath, path);
			if (rel === null) return path;
			return rel === '' ? target : target + path.slice(sourcePath.length);
		};
		this.tabs = this.tabs.map((tab) => ({ ...tab, path: moved(tab.path) }));
		if (this.activeTabPath) this.activeTabPath = moved(this.activeTabPath);
		this.setStatus(t('explorer.moved').replace('{name}', name), 'ok');
		await this.refreshNode(targetDir);
		if (oldParent !== targetDir) await this.refreshNode(oldParent);
		void git.refresh();
	}

	/** Deletes a tree entry: into the system trash, or — asked again — for
	 *  good where that fails. Directories go with everything inside; open tabs
	 *  in the subtree are closed first, after the usual dirty-tab confirm. */
	async deleteEntry(path: string): Promise<boolean> {
		if (this.isWorkspaceRoot(path)) return false;
		const name = baseName(path);
		if (!window.confirm(t('explorer.trashConfirm').replace('{name}', name))) return false;
		const doomed = this.tabs.filter((tab) => pathWithin(path, tab.path) !== null);
		if (doomed.some((tab) => tab.dirty) && !window.confirm(t('editor.discardTabsConfirm'))) {
			return false;
		}
		try {
			await fsDelete(path);
		} catch {
			// No trash there (a network drive): for good, if that is wanted.
			if (!window.confirm(t('explorer.deleteConfirm').replace('{name}', name))) return false;
			try {
				await fsDelete(path, true);
			} catch (err) {
				this.setStatus(String(err));
				return false;
			}
		}
		this.tabs = this.tabs.filter((tab) => !doomed.includes(tab));
		this.syncDirtySoon();
		if (this.activeTabPath && doomed.some((tab) => tab.path === this.activeTabPath)) {
			this.activeTabPath = this.tabs[this.tabs.length - 1]?.path ?? null;
			if (!this.activeTabPath) {
				this.mainView = this.editorReturnTo ?? (this.workspacePath ? 'core.chat' : null);
			}
		}
		const parentPath = dirName(path);
		const parent = this.findNode(parentPath);
		if (parent?.children) {
			parent.children = parent.children.filter((c) => c.entry.path !== path);
		} else {
			await this.reloadWorkspace();
		}
		this.setStatus(t('explorer.deleted').replace('{name}', name), 'ok');
		void git.refresh();
		return true;
	}
}

export const ui = new UiStore();