/**
 * Source-control state (Phase 2c): the changed-file list comes from the git
 * store's status (staged flag included), while diff, commit, branch switch and
 * pull/push live here. Every write op refreshes the status store afterwards so
 * tree markers, the git bar and this list agree again.
 *
 * The GitHub base URL is read here (same narrowing as the GitHub view) because
 * pull/push need it for the host-pinned credential rule on the Rust side.
 */
import {
	gitBranches,
	gitCheckout,
	gitCommit,
	gitDiff,
	gitMergeAbort,
	gitPull,
	gitPush,
	gitDiscard,
	gitStage,
	gitUnstage,
	type GitBranches,
	type GitDiff,
	type GitPullResult,
	type GitStatusEntry
} from '../ipc';
import { git } from './git.svelte';
import { ui } from './ui.svelte';
import { settings } from './settings.svelte';
import { t } from '../i18n';

class ScmStore {
	branches = $state<GitBranches | null>(null);
	/** Repo-relative path shown in the diff viewer. */
	selected = $state<string | null>(null);
	diff = $state<GitDiff | null>(null);
	diffBusy = $state(false);
	commitMsg = $state('');
	/** Label of the write op in flight (null = idle): gates every button. */
	busy = $state<string | null>(null);
	error = $state<string | null>(null);
	/** Conflicted paths from the last pull; null when the last pull was clean. */
	conflicts = $state<string[] | null>(null);

	/** The project the selection, diff and notes below belong to. */
	private owner: string | null = null;

	/** Drops what belongs to another project; the views call it with the
	 *  open one. */
	forWorkspace(path: string | null): void {
		if (path === this.owner) return;
		this.owner = path;
		this.selected = null;
		this.diff = null;
		this.error = null;
		this.lastResult = null;
		this.conflicts = null;
	}

	/** Changed files, staged first: the index side is what the commit takes. */
	get changed(): GitStatusEntry[] {
		const entries = git.status?.entries ?? [];
		return [
			...entries.filter((e) => e.staged),
			...entries.filter((e) => !e.staged)
		];
	}

	get isRepo(): boolean {
		return git.status?.is_repo ?? false;
	}

	private get path(): string | null {
		return ui.workspacePath;
	}

	private githubBaseUrl(): string {
		const v = settings.getModuleValue('core.github', 'baseUrl', 'https://github.com');
		return typeof v === 'string' && v.trim() !== '' ? v : 'https://github.com';
	}

	async refreshBranches(): Promise<void> {
		const p = this.path;
		if (!p || !this.isRepo) {
			this.branches = null;
			return;
		}
		try {
			this.branches = await gitBranches(p);
		} catch {
			// The switcher is optional furniture: a failed list keeps the
			// explorer bar usable, the status refresh still runs.
			this.branches = null;
		}
	}

	/** Latest-wins guard for diff loads: a slow diff of a file clicked
	 *  earlier must not replace the diff of the file selected now. */
	private diffSeq = 0;

	async selectFile(file: string): Promise<void> {
		const p = this.path;
		const seq = ++this.diffSeq;
		this.selected = file;
		this.diff = null;
		this.error = null;
		if (!p) {
			this.diffBusy = false;
			return;
		}
		this.diffBusy = true;
		try {
			const diff = await gitDiff(p, file);
			if (seq === this.diffSeq) this.diff = diff;
		} catch (err) {
			if (seq === this.diffSeq) this.error = String(err);
		} finally {
			if (seq === this.diffSeq) this.diffBusy = false;
		}
	}

	/** After a write op the shown diff is the old one: fetch it again, or drop
	 *  the selection when the file left the changed list (committed away).
	 *  The old diff stays up until the new one is there — no flicker. */
	private async reloadDiff(): Promise<void> {
		const p = this.path;
		const file = this.selected;
		if (!p || file === null) return;
		const seq = ++this.diffSeq;
		if (!this.changed.some((e) => e.path === file)) {
			this.selected = null;
			this.diff = null;
			this.diffBusy = false;
			return;
		}
		try {
			const diff = await gitDiff(p, file);
			if (seq === this.diffSeq) this.diff = diff;
		} catch {
			// The error row belongs to the write op that just ran; the next
			// click on the file reports a diff that still cannot load.
		} finally {
			if (seq === this.diffSeq) this.diffBusy = false;
		}
	}

	/** One gated wrapper for every write op: clears the previous error, runs
	 *  the op, refreshes status so all views agree. Null = refused or failed. */
	private async run<T>(label: string, fn: (path: string) => Promise<T>): Promise<T | null> {
		const p = this.path;
		if (!p || this.busy !== null) return null;
		this.busy = label;
		this.error = null;
		this.lastResult = null;
		try {
			return await fn(p);
		} catch (err) {
			this.error = String(err);
			// The push/pull buttons live in the explorer's git bar, so the
			// SCM pane's error row is not always on screen — the status bar
			// is. Errors stay until replaced (no auto-clear for 'error').
			ui.setStatus(String(err));
			return null;
		} finally {
			this.busy = null;
			await git.refresh();
			await this.reloadDiff();
		}
	}

	/** The last successful write op's note, rendered inline in the SCM pane:
	 *  the bottom status bar auto-clears after a few seconds, this row stays
	 *  until the next op runs. */
	lastResult = $state<string | null>(null);

	async stage(file: string): Promise<void> {
		await this.run('stage', (p) => gitStage(p, [file]));
	}

	/** Stages every unstaged file in one go (the backend takes 500 a call). */
	async stageAll(files: string[]): Promise<void> {
		if (files.length === 0) return;
		await this.run('stage', (p) => gitStage(p, files.slice(0, 500)));
	}

	/** Drops a file's unstaged changes; the caller has asked the user. */
	async discard(file: string): Promise<void> {
		const ok = await this.run('discard', (p) => gitDiscard(p, [file]));
		if (ok !== null && this.selected === file) {
			this.selected = null;
			this.diff = null;
		}
	}

	async unstage(file: string): Promise<void> {
		await this.run('unstage', (p) => gitUnstage(p, [file]));
	}

	async commit(): Promise<void> {
		const msg = this.commitMsg.trim();
		if (!msg) return;
		const sha = await this.run('commit', (p) => gitCommit(p, msg));
		if (sha !== null) {
			this.commitMsg = '';
			this.conflicts = null;
			const note = t('scm.committed').replace('{sha}', sha);
			ui.setStatus(note, 'ok');
			this.lastResult = note;
		}
	}

	/** Takes the open merge back. */
	async abortMerge(): Promise<void> {
		const ok = await this.run('abort', (p) => gitMergeAbort(p));
		if (ok !== null) {
			this.conflicts = null;
			this.selected = null;
			this.diff = null;
			ui.setStatus(t('scm.mergeAborted'), 'ok');
			this.lastResult = t('scm.mergeAborted');
		}
	}

	async checkout(branch: string): Promise<void> {
		const ok = await this.run('checkout', (p) => gitCheckout(p, branch));
		if (ok !== null) {
			this.selected = null;
			this.diff = null;
			await this.refreshBranches();
			this.lastResult = t('scm.checkedOut').replace('{branch}', branch);
		}
	}

	async pull(): Promise<void> {
		const res = await this.run('pull', (p) => gitPull(p, this.githubBaseUrl()));
		if (res === null) return;
		this.conflicts = res.outcome === 'conflicts' ? res.conflicts : null;
		if (res.outcome === 'up-to-date') {
			ui.setStatus(t('scm.upToDate'), 'ok');
			this.lastResult = t('scm.upToDate');
		} else if (res.outcome === 'merged') {
			ui.setStatus(t('scm.pulled'), 'ok');
			this.lastResult = t('scm.pulled');
		}
	}

	async push(): Promise<void> {
		const branch = await this.run('push', (p) => gitPush(p, this.githubBaseUrl()));
		if (branch !== null) {
			const note = t('scm.pushed').replace('{branch}', branch);
			ui.setStatus(note, 'ok');
			this.lastResult = note;
		}
	}
}

export const scm = new ScmStore();