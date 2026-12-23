<script lang="ts">
	/**
	 * Issues tab (Phase 2e): the open issues of the origin repository (the
	 * backend already drops the PR entries the issues endpoint mixes in). The
	 * row itself opens an inline detail — body + comments + comment box —
	 * because a tiny icon next to the title was hard to hit. Failures map to
	 * the stable states — `auth` asks for a reconnect, `rate` says not
	 * available — and never retry on their own.
	 */
	import {
		githubIssueList,
		githubIssueComments,
		githubIssueComment,
		asGithubFailure,
		type GithubIssue,
		type GithubComment,
		type GithubApiFailure
	} from '../ipc';
	import { ui } from '../stores/ui.svelte';
	import { t } from '../i18n';
	import Icon from '../components/Icon.svelte';

	let {
		baseUrl,
		origin,
		drafts = $bindable()
	}: {
		baseUrl: string;
		origin: string;
		/** Comment drafts per issue number; the page keeps them across tabs. */
		drafts: Record<number, string>;
	} = $props();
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

	/** The issue whose detail is open (by number), null when closed. */
	let openFor = $state<number | null>(null);
	let sending = $state(false);
	/** Comments per issue number, fetched lazily when a row is opened. */
	let commentCache = $state<Record<number, GithubComment[]>>({});
	let commentsLoading = $state(false);
	let commentsFailure = $state<GithubApiFailure | null>(null);
	/** Guards a slow comment list landing after a row switch. */
	let commentsToken = 0;

	async function load(): Promise<void> {
		const token = ++loadToken;
		loading = true;
		failure = null;
		openFor = null;
		commentCache = {};
		commentsFailure = null;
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

	async function loadComments(number: number): Promise<void> {
		// The newest call owns the flag and the failure, also on a cache hit:
		// another issue's failure or spinner must not stand under this one.
		const token = ++commentsToken;
		commentsLoading = false;
		commentsFailure = null;
		if (commentCache[number] !== undefined) return;
		commentsLoading = true;
		const list = loadToken;
		try {
			const result = await githubIssueComments(baseUrl, owner, repo, number);
			// The cache is per issue: an overtaken answer is still right for its
			// own issue, as long as the list was not reloaded.
			if (list === loadToken) commentCache[number] = result;
		} catch (err) {
			if (token === commentsToken) commentsFailure = asGithubFailure(err);
		} finally {
			if (token === commentsToken) commentsLoading = false;
		}
	}

	/** GitHub's ISO time in the reader's own format. */
	function formatWhen(iso: string): string {
		const d = new Date(iso);
		return Number.isNaN(d.getTime()) ? iso : d.toLocaleString();
	}

	function toggleDetail(number: number): void {
		if (openFor === number) {
			openFor = null;
		} else {
			openFor = number;
			void loadComments(number);
		}
	}

	async function sendComment(number: number): Promise<void> {
		const text = drafts[number] ?? '';
		if (sending || text.trim() === '') return;
		sending = true;
		try {
			await githubIssueComment(baseUrl, owner, repo, number, text);
			ui.setStatus(t('git.issueCommented'), 'ok');
			delete drafts[number];
			// The posted comment is part of the open detail: drop the cache
			// entry and refetch so the new comment shows up.
			delete commentCache[number];
			void loadComments(number);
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
					<button
						type="button"
						class="row-line"
						aria-expanded={openFor === issue.number}
						onclick={() => toggleDetail(issue.number)}
					>
						<span class="num mono">#{issue.number}</span>
						<span class="title" title={issue.title}>{issue.title}</span>
						<span class="meta">{issue.author}</span>
						<span class="meta mono">{issue.comments} 💬</span>
					</button>
					{#if openFor === issue.number}
						<div class="detail">
							{#if issue.body.trim() !== ''}
								<p class="issue-body">{issue.body}</p>
							{/if}
							<h4>{t('git.issueComments')}</h4>
							{#if commentsLoading}
								<p class="hint">{t('github.loading')}</p>
							{:else if commentsFailure?.code === 'auth'}
								<p class="banner">{t('git.ghAuthRejected')}</p>
							{:else if commentsFailure?.code === 'rate'}
								<p class="banner">{t('git.ghRateLimited')}</p>
							{:else if commentsFailure}
								<p class="error">{commentsFailure.message}</p>
							{:else if (commentCache[issue.number] ?? []).length === 0}
								<p class="hint">{t('git.issueCommentsEmpty')}</p>
							{:else}
								<ul class="comments">
									{#each commentCache[issue.number] ?? [] as c (c.id)}
										<li>
											<span class="meta">{c.author}</span>
											<span class="meta mono">{formatWhen(c.created_at)}</span>
											<p class="comment-body">{c.body}</p>
										</li>
									{/each}
								</ul>
							{/if}
							<form
								class="comment-box"
								onsubmit={(e) => {
									e.preventDefault();
									void sendComment(issue.number);
								}}
							>
								<textarea
									value={drafts[issue.number] ?? ''}
									oninput={(e) => (drafts[issue.number] = e.currentTarget.value)}
									rows={3}
									placeholder={t('git.issueCommentPlaceholder')}
								></textarea>
								<button
									type="submit"
									disabled={sending || (drafts[issue.number] ?? '').trim() === ''}
								>
									{sending ? t('git.issueCommentSending') : t('git.issueCommentSend')}
								</button>
							</form>
						</div>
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
	/* The whole row is the click target: opening a issue used to mean hitting
	   a tiny icon next to the title. */
	.row-line {
		display: flex;
		align-items: center;
		gap: 8px;
		min-width: 0;
		width: 100%;
		background: none;
		border: none;
		color: inherit;
		font: inherit;
		text-align: left;
		cursor: pointer;
		padding: 2px 0;
	}
	.detail {
		display: flex;
		flex-direction: column;
		gap: 6px;
		margin: 6px 0 4px 14px;
		padding-left: 10px;
		border-left: 2px solid var(--border);
	}
	.detail h4 {
		margin: 0;
		font-size: 11px;
		font-weight: 600;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		color: var(--fg-muted);
	}
	.issue-body,
	.comment-body {
		margin: 0;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
	}
	.comments {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 8px;
	}
	.comments li {
		padding: 0;
		display: flex;
		flex-wrap: wrap;
		gap: 8px;
		align-items: baseline;
	}
	.comments li:hover {
		background: none;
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