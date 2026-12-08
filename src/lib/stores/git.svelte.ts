/**
 * Git status cache for the open workspace (Phase 2a): one status per
 * workspace path, refreshed on workspace open, on filesystem changes (the
 * same watcher channel the explorer tree rides) and on demand. Read-only —
 * commit/push/pull arrive with 2c.
 *
 * Lookups are exposed as Maps keyed by REPO-RELATIVE path (the Rust side
 * emits them relative to `repo_root`, and the workspace may be a subfolder
 * of the repo), so a tree row resolves its marker in O(1).
 */
import { gitStatus, type GitStatus } from '../ipc';
import { listen } from '@tauri-apps/api/event';

/** Git status costs more than a directory listing (it walks the worktree),
 *  so watcher-driven refreshes coalesce on their own, longer debounce than
 *  the tree's 400 ms. */
const REFRESH_DEBOUNCE_MS = 800;

class GitStore {
	status = $state<GitStatus | null>(null);

	/** Last refresh failure, if any. The best-effort contract keeps the last
	 *  status on failure, which once hid a vanished `.git` behind a stale git
	 *  bar; the explorer shows this so the silence is never silent. */
	refreshError = $state<string | null>(null);

	/** Repo-relative file status, for exact-path tree rows. */
	entryStatus = $derived.by(
		() =>
			new Map<string, string>(
				(this.status?.entries ?? []).map((e) => [e.path, e.status] as const)
			)
	);
	/** Repo-relative dir status (worst inside), for rolled-up dir rows. */
	dirStatus = $derived.by(
		() =>
			new Map<string, string>(
				(this.status?.dir_rollup ?? []).map((r) => [r.dir, r.status] as const)
			)
	);

	private workspacePath: string | null = null;
	/** Latest-wins guard: a slow status must not overwrite a newer one. */
	private seq = 0;
	private timer: ReturnType<typeof setTimeout> | null = null;

	constructor() {
		// Filesystem changes anywhere in the workspace also change git
		// status; the explorer reloads on the same event (400 ms) — git
		// rides its own coarser debounce.
		void listen('workspace://changed', () => this.refreshSoon()).catch(() => undefined);
	}

	/** Points the store at a workspace (called by the ui store on open):
	 *  resets the cached status and starts the first refresh. */
	setWorkspace(path: string | null): void {
		this.workspacePath = path;
		this.status = null;
		if (path) void this.refresh();
	}

	/** Coalesced refresh for watcher-driven updates. */
	refreshSoon(): void {
		if (this.timer) clearTimeout(this.timer);
		this.timer = setTimeout(() => {
			this.timer = null;
			void this.refresh();
		}, REFRESH_DEBOUNCE_MS);
	}

	/** Best-effort by contract: a failed refresh keeps the last status (a
	 *  stale marker beats an error storm on every watcher tick). */
	async refresh(): Promise<void> {
		const path = this.workspacePath;
		if (!path) return;
		const seq = ++this.seq;
		try {
			const next = await gitStatus(path);
			if (seq === this.seq) {
				this.status = next;
				this.refreshError = null;
			}
		} catch (err) {
			// Status keeps its last value (stale markers beat an error storm),
			// but the failure is recorded for the UI to show.
			this.refreshError = String(err);
		}
	}
}

export const git = new GitStore();