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

	// The origin identity follows the open repository; a switch clears the old
	// one so a slow fetch from the previous repo can never land here.
	$effect(() => {
		const path = repoPath;
		void path;
		origin = null;
		originLoaded = false;
		connected = false;
		if (!path) return;
		let stale = false;
		void (async () => {
			try {
				const [o, status] = await Promise.all([
					githubRepoOrigin(path, baseUrl),
					githubAuthStatus()
				]);
				if (!stale) {
					origin = o;
					connected = status.token_present;
					originLoaded = true;
				}
			} catch {
				if (!stale) originLoaded = true;
			}
		})();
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
		{:else if !connected}
			<p class="hint">{t('git.ghNotConnected')}</p>
		{:else if !originLoaded}
			<p class="hint">{t('git.graphLoading')}</p>
		{:else if origin === null}
			<p class="hint">{t('git.ghNoOrigin')}</p>
		{:else if tab === 'prs'}
			<GithubPulls {baseUrl} {origin} />
		{:else}
			<GithubIssues {baseUrl} {origin} />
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