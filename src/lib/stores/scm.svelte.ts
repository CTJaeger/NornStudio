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
	gitPull,
	gitPush,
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

	async selectFile(file: string): Promise<void> {
		const p = this.path;
		this.selected = file;
		this.diff = null;
		this.error = null;
		if (!p) return;
		this.diffBusy = true;
		try {
			this.diff = await gitDiff(p, file);
		} catch (err) {
			this.error = String(err);
		} finally {
			this.diffBusy = false;
		}
	}

	/** One gated wrapper for every write op: clears the previous error, runs
	 *  the op, refreshes status so all views agree. Null = refused or failed. */
	private async run<T>(label: string, fn: (path: string) => Promise<T>): Promise<T | null> {
		const p = this.path;
		if (!p || this.busy !== null) return null;
		this.busy = label;
		this.error = null;
		try {
			return await fn(p);
		} catch (err) {
			this.error = String(err);
			return null;
		} finally {
			this.busy = null;
			await git.refresh();
		}
	}

	async stage(file: string): Promise<void> {
		await this.run('stage', (p) => gitStage(p, [file]));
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
			ui.setStatus(t('scm.committed').replace('{sha}', sha), 'ok');
		}
	}

	async checkout(branch: string): Promise<void> {
		const ok = await this.run('checkout', (p) => gitCheckout(p, branch));
		if (ok !== null) {
			this.selected = null;
			this.diff = null;
			await this.refreshBranches();
		}
	}

	async pull(): Promise<void> {
		const res = await this.run('pull', (p) => gitPull(p, this.githubBaseUrl()));
		if (res === null) return;
		this.conflicts = res.outcome === 'conflicts' ? res.conflicts : null;
		if (res.outcome === 'up-to-date') {
			ui.setStatus(t('scm.upToDate'), 'ok');
		} else if (res.outcome === 'merged') {
			ui.setStatus(t('scm.pulled'), 'ok');
		}
	}

	async push(): Promise<void> {
		const branch = await this.run('push', (p) => gitPush(p, this.githubBaseUrl()));
		if (branch !== null) {
			ui.setStatus(t('scm.pushed').replace('{branch}', branch), 'ok');
		}
	}
}

export const scm = new ScmStore();