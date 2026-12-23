<script lang="ts">
	/**
	 * Repository page (Phase 2e): tabs over the commit graph plus the GitHub
	 * REST views (pull requests, issues). The GitHub context — the origin
	 * identity, the connection state and the base URL — is fetched once here
	 * so no tab repeats it.
	 */
	import GitGraphView from './GitGraphView.svelte';
	import GithubPulls from './GithubPulls.svelte';
	import GithubIssues from './GithubIssues.svelte';
	import { githubRepoOrigin, githubAuthStatus } from '../ipc';
	import { git } from '../stores/git.svelte';
	import { settings } from '../stores/settings.svelte';
	import { t } from '../i18n';

	type Tab = 'graph' | 'prs' | 'issues';
	let tab = $state<Tab>('graph');

	const repoPath = $derived(git.status?.repo_root ?? null);
	const baseUrl = $derived.by(() => {
		const v = settings.getModuleValue('core.github', 'baseUrl', 'https://github.com');
		return typeof v === 'string' && v.trim() !== '' ? v : 'https://github.com';
	});

	let origin = $state<string | null>(null);
	let originLoaded = $state(false);
	let connected = $state(false);

	/** Half-written text of the GitHub tabs. It lives here because a tab is
	 *  taken down when another one shows: looking something up in the graph
	 *  must not cost the pull request being written. */
	let prDraft = $state({ open: false, title: '', body: '' });
	let issueDrafts = $state<Record<number, string>>({});

	// The origin identity follows the open repository; a switch clears the old
	// one so a slow fetch from the previous repo can never land here.
	$effect(() => {
		const path = repoPath;
		void path;
		origin = null;
		originLoaded = false;
		connected = false;
		// Drafts belong to the repository they were written for.
		prDraft = { open: false, title: '', body: '' };
		issueDrafts = {};
		if (!path) return;
		let stale = false;
		void (async () => {
			// Each on its own: a repository without a readable origin must not
			// hide that a token is connected.
			const [o, status] = await Promise.allSettled([
				githubRepoOrigin(path, baseUrl),
				githubAuthStatus()
			]);
			if (stale) return;
			origin = o.status === 'fulfilled' ? o.value : null;
			if (status.status === 'fulfilled') connected = status.value.token_present;
			originLoaded = true;
		})();
		return () => {
			stale = true;
		};
	});

	// Connecting or disconnecting happens in the GitHub sidebar while this page
	// stays open: every tab change asks again.
	$effect(() => {
		void tab;
		if (!originLoaded) return;
		let stale = false;
		githubAuthStatus()
			.then((status) => {
				if (!stale) connected = status.token_present;
			})
			.catch(() => undefined);
		return () => {
			stale = true;
		};
	});
</script>

<div class="repo">
	<nav class="tabs">
		<button class:active={tab === 'graph'} onclick={() => (tab = 'graph')}>
			{t('git.tabGraph')}
		</button>
		<button class:active={tab === 'prs'} onclick={() => (tab = 'prs')}>
			{t('git.tabPulls')}
		</button>
		<button class:active={tab === 'issues'} onclick={() => (tab = 'issues')}>
			{t('git.tabIssues')}
		</button>
	</nav>

	<div class="body">
		{#if tab === 'graph'}
			<GitGraphView {origin} {connected} {baseUrl} onOpenPulls={() => (tab = 'prs')} />
		{:else if repoPath === null}
			<p class="hint">{t('git.graphNoRepo')}</p>
		{:else if !originLoaded}
			<p class="hint">{t('git.graphLoading')}</p>
		{:else if !connected}
			<p class="hint">{t('git.ghNotConnected')}</p>
		{:else if origin === null}
			<p class="hint">{t('git.ghNoOrigin')}</p>
		{:else if tab === 'prs'}
			<GithubPulls {baseUrl} {origin} bind:draft={prDraft} />
		{:else}
			<GithubIssues {baseUrl} {origin} bind:drafts={issueDrafts} />
		{/if}
	</div>
</div>

<style>
	.repo {
		display: flex;
		flex-direction: column;
		height: 100%;
		overflow: hidden;
	}
	.tabs {
		display: flex;
		gap: 2px;
		padding: 6px 10px 0;
		border-bottom: 1px solid var(--border);
		flex: none;
	}
	.tabs button {
		background: none;
		border: none;
		border-bottom: 2px solid transparent;
		color: var(--fg-muted);
		font: inherit;
		font-size: 12px;
		padding: 6px 10px;
		cursor: pointer;
	}
	.tabs button.active {
		color: inherit;
		border-bottom-color: var(--accent, #6c93ff);
	}
	.tabs button:hover {
		color: inherit;
	}
	.body {
		flex: 1;
		min-height: 0;
		display: flex;
		flex-direction: column;
	}
	.hint {
		color: var(--fg-muted);
		margin: 0;
		padding: 12px;
		font-size: 12px;
	}
</style>