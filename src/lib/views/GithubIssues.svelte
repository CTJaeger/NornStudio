<script lang="ts">
	/**
	 * Issues tab (Phase 2e): the open issues of the origin repository (the
	 * backend already drops the PR entries the issues endpoint mixes in) with
	 * an inline comment box per issue. Failures map to the stable states —
	 * `auth` asks for a reconnect, `rate` says not available — and never retry
	 * on their own.
	 */
	import {
		githubIssueList,
		githubIssueComment,
		asGithubFailure,
		type GithubIssue,
		type GithubApiFailure
	} from '../ipc';
	import { ui } from '../stores/ui.svelte';
	import { t } from '../i18n';
	import Icon from '../components/Icon.svelte';

	let { baseUrl, origin }: { baseUrl: string; origin: string } = $props();
	// Derived, not captured: a repository switch changes the origin prop and
	// the list must follow it.
	const parts = $derived(origin.split('/'));
	const owner = $derived(parts[0] ?? '');
	const repo = $derived(parts[1] ?? '');

	let issues = $state<GithubIssue[]>([]);
	let failure = $state<GithubApiFailure | null>(null);
	let loading = $state(false);
	/** Guards against a slow list landing after a repository switch. */
	let loadToken = 0;

	/** The issue whose comment box is open (by number), null when closed. */
	let openFor = $state<number | null>(null);
	let commentText = $state('');
	let sending = $state(false);

	async function load(): Promise<void> {
		const token = ++loadToken;
		loading = true;
		failure = null;
		openFor = null;
		try {
			const result = await githubIssueList(baseUrl, owner, repo);
			if (token === loadToken) issues = result;
		} catch (err) {
			if (token === loadToken) {
				failure = asGithubFailure(err);
				issues = [];
			}
		} finally {
			if (token === loadToken) loading = false;
		}
	}

	$effect(() => {
		void baseUrl;
		void origin;
		void load();
	});

	function toggleComment(number: number): void {
		if (openFor === number) {
			openFor = null;
		} else {
			openFor = number;
			commentText = '';
		}
	}

	async function sendComment(number: number): Promise<void> {
		if (sending || commentText.trim() === '') return;
		sending = true;
		try {
			await githubIssueComment(baseUrl, owner, repo, number, commentText);
			ui.setStatus(t('git.issueCommented'), 'ok');
			openFor = null;
			commentText = '';
			// The count on the row is local state until the next reload.
			issues = issues.map((i) =>
				i.number === number ? { ...i, comments: i.comments + 1 } : i
			);
		} catch (err) {
			ui.setStatus(asGithubFailure(err).message);
		} finally {
			sending = false;
		}
	}
</script>

<div class="gh">
	<header class="gh-head">
		<span class="gh-title">{t('git.issuesTitle')}</span>
		<button title={t('git.refresh')} onclick={() => void load()}>
			<Icon name="refresh" size={13} />
		</button>
	</header>

	{#if failure?.code === 'auth'}
		<p class="banner">{t('git.ghAuthRejected')}</p>
	{:else if failure?.code === 'rate'}
		<p class="banner">{t('git.ghRateLimited')}</p>
	{:else if failure}
		<p class="error">{failure.message}</p>
	{/if}

	{#if loading && issues.length === 0}
		<p class="hint">{t('github.loading')}</p>
	{:else if issues.length === 0 && !failure}
		<p class="hint">{t('git.issuesEmpty')}</p>
	{:else}
		<ul class="list">
			{#each issues as issue (issue.number)}
				<li>
					<div class="row-line">
						<span class="num mono">#{issue.number}</span>
						<span class="title" title={issue.title}>{issue.title}</span>
						<span class="meta">{issue.author}</span>
						<span class="meta mono">{issue.comments} 💬</span>
						<button title={t('git.issueCommentOpen')} onclick={() => toggleComment(issue.number)}>
							<Icon name="send" size={12} />
						</button>
					</div>
					{#if openFor === issue.number}
						<form
							class="comment-box"
							onsubmit={(e) => {
								e.preventDefault();
								void sendComment(issue.number);
							}}
						>
							<textarea
								bind:value={commentText}
								rows={3}
								placeholder={t('git.issueCommentPlaceholder')}
							></textarea>
							<button type="submit" disabled={sending || commentText.trim() === ''}>
								{sending ? t('git.issueCommentSending') : t('git.issueCommentSend')}
							</button>
						</form>
					{/if}
				</li>
			{/each}
		</ul>
	{/if}
</div>

<style>
	.gh {
		display: flex;
		flex-direction: column;
		height: 100%;
		overflow-y: auto;
		font-size: 12px;
	}
	.gh-head {
		display: flex;
		align-items: center;
		gap: 6px;
		padding: 10px 12px 6px;
		flex: none;
	}
	.gh-title {
		font-weight: 600;
		flex: 1;
	}
	.gh-head button {
		background: none;
		border: none;
		color: inherit;
		cursor: pointer;
		padding: 2px;
		display: flex;
	}
	.banner {
		margin: 0;
		padding: 6px 12px;
		color: var(--fg-warning, #d9a13c);
	}
	.error {
		color: var(--fg-error);
		margin: 0;
		padding: 6px 12px;
		overflow-wrap: anywhere;
	}
	.hint {
		color: var(--fg-muted);
		margin: 0;
		padding: 6px 12px;
	}
	.list {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.list li {
		padding: 6px 12px;
		min-width: 0;
	}
	.list li:hover {
		background: var(--bg-hover);
	}
	.row-line {
		display: flex;
		align-items: center;
		gap: 8px;
		min-width: 0;
	}
	.row-line button {
		background: none;
		border: none;
		color: var(--fg-muted);
		cursor: pointer;
		padding: 2px;
		display: flex;
		flex: none;
	}
	.num {
		flex: none;
		color: var(--fg-muted);
	}
	.mono {
		font-family: monospace;
		font-size: 11px;
	}
	.title {
		flex: 1;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.meta {
		flex: none;
		color: var(--fg-muted);
		max-width: 160px;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.comment-box {
		display: flex;
		flex-direction: column;
		gap: 6px;
		margin-top: 6px;
	}
	.comment-box textarea {
		font: inherit;
		color: inherit;
		background: var(--bg-input, rgba(255, 255, 255, 0.04));
		border: 1px solid var(--border);
		border-radius: 4px;
		padding: 5px 7px;
		resize: vertical;
	}
	.comment-box button {
		align-self: flex-start;
		font: inherit;
		color: inherit;
		background: var(--bg-hover);
		border: 1px solid var(--border);
		border-radius: 4px;
		padding: 4px 12px;
		cursor: pointer;
	}
	.comment-box button:disabled {
		opacity: 0.5;
		cursor: default;
	}
</style>