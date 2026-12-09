/**
 * Project workspaces (Phase 4a). A project IS a folder — the path is the
 * identity, the label is display-only. Next to the registry this store keeps
 * each project's session state (last view, active conversation, editor tab
 * paths), which is what makes "close the app, reopen it, pick the project,
 * land exactly where it was left" possible.
 *
 * Lives in localStorage like the rest of the UI state (conversations, recent
 * folders, settings); the config dir stays for content (memory docs,
 * checkpoints). Per-field validation, like the settings store: one corrupt
 * field falls back alone and never takes the whole document with it.
 */
import { listDir } from '../ipc';

export interface Project {
	/** Absolute folder path — the project's identity. */
	path: string;
	/** Display label; defaults to the folder name, renameable. */
	label: string;
	/** Last opened (epoch ms); the list orders by it, newest first. */
	lastOpenedMs: number;
}

/** What a project remembers about the session it was left in. */
export interface ProjectSession {
	/** Main-surface module id the project was last shown on. */
	lastView: string | null;
	/** Conversation id that was active in this project. */
	activeConversation: string | null;
	/** Open chat tab ids (a project keeps several chats open side by side). */
	chatTabs: string[];
	/** Editor tab paths; restored by re-reading from disk, capped. */
	editorTabs: string[];
	/** Provider/model the project was last used with (4c): recorded whenever
	 *  the strip switches inside the project, applied when it reopens. */
	defaultProvider: string | null;
	defaultModel: string | null;
}

const KEY = 'norn.workspaces.v1';
/** How many editor tabs a project session restores at most. */
export const MAX_RESTORE_TABS = 10;

interface WorkspacesDoc {
	importOffered: boolean;
	projects: Project[];
	currentPath: string | null;
	sessions: Record<string, ProjectSession>;
}

/** Last path segment of an absolute POSIX path. */
function baseName(path: string): string {
	return path.slice(path.lastIndexOf('/') + 1);
}

/** Absolute POSIX path or null — the one shape a project key may have. */
function asPath(v: unknown): string | null {
	return typeof v === 'string' && v.startsWith('/') ? v : null;
}

function emptySession(): ProjectSession {
	return {
		lastView: null,
		activeConversation: null,
		chatTabs: [],
		editorTabs: [],
		defaultProvider: null,
		defaultModel: null
	};
}

/** Reads the registry, validating every field alone: a corrupt entry drops by
 *  itself, the rest of the document survives (C9 pattern). */
function loadDoc(): WorkspacesDoc {
	const fallback: WorkspacesDoc = {
		importOffered: false,
		projects: [],
		currentPath: null,
		sessions: {}
	};
	let raw: unknown;
	try {
		raw = JSON.parse(localStorage.getItem(KEY) ?? 'null');
	} catch {
		return fallback;
	}
	if (raw === null || typeof raw !== 'object') return fallback;
	const obj = raw as Record<string, unknown>;
	const projects: Project[] = [];
	if (Array.isArray(obj.projects)) {
		for (const entry of obj.projects) {
			if (entry === null || typeof entry !== 'object') continue;
			const e = entry as Record<string, unknown>;
			const path = asPath(e.path);
			if (path === null || projects.some((p) => p.path === path)) continue;
			const ms = e.lastOpenedMs;
			projects.push({
				path,
				label: typeof e.label === 'string' && e.label !== '' ? e.label : baseName(path),
				lastOpenedMs: typeof ms === 'number' && Number.isFinite(ms) ? ms : 0
			});
		}
	}
	const sessions: Record<string, ProjectSession> = {};
	if (obj.sessions !== null && typeof obj.sessions === 'object') {
		for (const [key, value] of Object.entries(obj.sessions as Record<string, unknown>)) {
			if (asPath(key) === null || value === null || typeof value !== 'object') continue;
			const s = value as Record<string, unknown>;
			sessions[key] = {
				lastView: typeof s.lastView === 'string' ? s.lastView : null,
				activeConversation:
					typeof s.activeConversation === 'string' ? s.activeConversation : null,
				chatTabs: Array.isArray(s.chatTabs)
					? s.chatTabs.filter((id): id is string => typeof id === 'string')
					: [],
				// No cap here: the cap is a restore-time bound; slicing at load
				// would erase a project's overflow tabs from its memory on the
				// first restore (the note effect writes the list back).
				editorTabs: Array.isArray(s.editorTabs)
					? s.editorTabs.filter((p): p is string => typeof p === 'string')
					: [],
				defaultProvider:
					typeof s.defaultProvider === 'string' && s.defaultProvider !== ''
						? s.defaultProvider
						: null,
				defaultModel: typeof s.defaultModel === 'string' && s.defaultModel !== '' ? s.defaultModel : null
			};
		}
	}
	return {
		importOffered: obj.importOffered === true,
		projects,
		currentPath: asPath(obj.currentPath),
		sessions
	};
}

class WorkspacesStore {
	private doc = loadDoc();
	/** Debounce for the session notes: view and tab notes fire on every
	 *  switch, one write per settle is enough. */
	private saveTimer: ReturnType<typeof setTimeout> | null = null;

	projects = $state<Project[]>([...this.doc.projects]);
	currentPath = $state<string | null>(this.doc.currentPath);
	sessions = $state<Record<string, ProjectSession>>(this.doc.sessions);
	importOffered = $state(this.doc.importOffered);

	constructor() {
		// A debounced save must not die with the page: flush whatever is
		// pending when the webview goes away (window close, reload).
		window.addEventListener('pagehide', () => this.flush());
	}

	private persistSoon(): void {
		if (this.saveTimer) clearTimeout(this.saveTimer);
		this.saveTimer = setTimeout(() => {
			this.saveTimer = null;
			this.flush();
		}, 300);
	}

	private flush(): void {
		if (this.saveTimer) {
			clearTimeout(this.saveTimer);
			this.saveTimer = null;
		}
		try {
			localStorage.setItem(
				KEY,
				JSON.stringify({
					importOffered: this.importOffered,
					projects: this.projects,
					currentPath: this.currentPath,
					sessions: this.sessions
				})
			);
		} catch {
			// Storage full or disabled: the session lives in memory until reload.
		}
	}

	/** Newest-first copy for display (registration order stays put). */
	get ordered(): Project[] {
		return [...this.projects].sort((a, b) => b.lastOpenedMs - a.lastOpenedMs);
	}

	project(path: string | null): Project | undefined {
		return path === null ? undefined : this.projects.find((p) => p.path === path);
	}

	sessionFor(path: string): ProjectSession {
		return this.sessions[path] ?? emptySession();
	}

	/** The stored session, creating the entry on first write — the notes
	 *  below mutate it in place, so a missing entry would make them silent.
	 *  Re-reads after assigning: $state hands out proxies, and mutating the
	 *  raw object that went in would never notify. */
	private mutableSession(path: string): ProjectSession {
		if (this.sessions[path] === undefined) {
			this.sessions[path] = emptySession();
		}
		return this.sessions[path];
	}

	/** Makes `path` the current project (registering it on first open) and
	 *  hands back its session for the caller to restore. */
	openProject(path: string): ProjectSession {
		const existing = this.projects.find((p) => p.path === path);
		if (existing) {
			existing.lastOpenedMs = Date.now();
		} else {
			this.projects = [...this.projects, { path, label: baseName(path), lastOpenedMs: Date.now() }];
		}
		this.mutableSession(path);
		this.currentPath = path;
		this.persistSoon();
		return this.sessionFor(path);
	}

	/** Leaves the current project without opening another: the entry and its
	 *  session stay registered, only "current" is cleared. */
	closeProject(): void {
		this.currentPath = null;
		this.persistSoon();
	}

	/** Registers a folder as a project without opening it. False when it is
	 *  already registered. */
	addProject(path: string): boolean {
		if (this.projects.some((p) => p.path === path)) return false;
		this.projects = [...this.projects, { path, label: baseName(path), lastOpenedMs: 0 }];
		this.persistSoon();
		return true;
	}

	renameProject(path: string, label: string): void {
		const entry = this.projects.find((p) => p.path === path);
		if (!entry) return;
		entry.label = label.trim() === '' ? baseName(path) : label.trim();
		this.persistSoon();
	}

	/** Unregisters a project AND its session. Refuses nothing: the folders
	 *  on disk are untouched, only the studio's record of them goes. */
	removeProject(path: string): void {
		this.projects = this.projects.filter((p) => p.path !== path);
		if (this.sessions[path] !== undefined) delete this.sessions[path];
		if (this.currentPath === path) this.currentPath = null;
		this.persistSoon();
	}

	/** Moves a project (and its session) to a new path after the folder moved
	 *  on disk. False when `to` is already registered under another entry. */
	relinkProject(from: string, to: string): boolean {
		if (from === to) return true;
		if (this.projects.some((p) => p.path === to)) return false;
		const entry = this.projects.find((p) => p.path === from);
		const label = entry?.label ?? baseName(to);
		const session = this.sessions[from];
		this.projects = [...this.projects.filter((p) => p.path !== from), {
			path: to,
			label,
			lastOpenedMs: entry?.lastOpenedMs ?? 0
		}];
		if (session !== undefined) {
			delete this.sessions[from];
			this.sessions[to] = session;
		}
		if (this.currentPath === from) this.currentPath = to;
		this.persistSoon();
		return true;
	}

	/** Session notes — every one idempotent: the caller runs them from
	 *  effects that re-fire on unrelated changes, and a needless write would
	 *  both churn storage and retrigger those effects. */
	noteView(path: string, view: string | null): void {
		const session = this.mutableSession(path);
		if (session.lastView === view) return;
		session.lastView = view;
		this.persistSoon();
	}

	noteEditorTabs(path: string, tabs: string[]): void {
		const session = this.sessions[path];
		if (session === undefined) return;
		// Newline separator: tab paths are POSIX paths, which never contain one.
		if (session.editorTabs.join('\n') === tabs.join('\n')) return;
		session.editorTabs = tabs;
		this.persistSoon();
	}

	noteActiveConversation(path: string, id: string | null): void {
		const session = this.mutableSession(path);
		if (session.activeConversation === id) return;
		session.activeConversation = id;
		this.persistSoon();
	}

	noteChatTabs(path: string, tabs: string[]): void {
		const session = this.mutableSession(path);
		// Newline separator: chat ids are UUIDs, which never contain one.
		if (session.chatTabs.join('\n') === tabs.join('\n')) return;
		session.chatTabs = tabs;
		this.persistSoon();
	}

	/** Remembers the provider/model the project was last used with (4c), so
	 *  reopening it re-picks them. Idempotent: no write when unchanged. */
	noteChatDefaults(path: string, providerId: string | null, modelId: string | null): void {
		const session = this.mutableSession(path);
		if (session.defaultProvider === providerId && session.defaultModel === modelId) return;
		session.defaultProvider = providerId;
		session.defaultModel = modelId;
		this.persistSoon();
	}

	/** One-time offer: the recent-folders list predates projects (4a). Offer
	 *  to import it once, then never ask again (importOffered). */
	markImportOffered(): void {
		this.importOffered = true;
		this.persistSoon();
	}

	/** Registers the given folders, skipping ones already registered; returns
	 *  how many were actually added (the banner reports the real count). */
	importFolders(paths: string[]): number {
		let added = 0;
		for (const path of paths) if (this.addProject(path)) added++;
		this.markImportOffered();
		return added;
	}

	/** True when the path is a readable directory — the startup probe and
	 *  the Projects page's missing-folder flag. */
	async pathExists(path: string): Promise<boolean> {
		try {
			await listDir(path);
			return true;
		} catch {
			return false;
		}
	}

	/** The project to auto-restore at startup: the current one, when its
	 *  folder is still on disk. A missing folder does NOT clear the record —
	 *  the Projects page flags it and offers re-link. */
	async resolveStartup(): Promise<string | null> {
		if (this.currentPath === null) return null;
		return (await this.pathExists(this.currentPath)) ? this.currentPath : null;
	}
}

export const workspaces = new WorkspacesStore();