<script lang="ts">
	/**
	 * Pull requests tab (Phase 2e): the open PRs of the target repository —
	 * origin, or the repository origin was forked from — and a create card
	 * (head defaults to the current branch, which may live in a fork). Failures map to the
	 * stable states — `auth` asks for a reconnect, `rate` says not available —
	 * and never retry on their own.
	 */
	import {
		githubPrList,
		githubBranchList,
		githubRepoInfo,
		githubRepoRemotes,
		githubPrCreate,
		githubIssueComments,
		githubIssueComment,
		openExternalUrl,
		asGithubFailure,
		type GithubPull,
		type GithubRepoInfo,
		type GithubRemote,
		type GithubComment,
		type GithubApiFailure
	} from '../ipc';
	import { git } from '../stores/git.svelte';
	import { ui } from '../stores/ui.svelte';
	import { t } from '../i18n';
	import Icon from '../components/Icon.svelte';

	let {
		baseUrl,
		origin,
		draft = $bindable()
	}: {
		baseUrl: string;
		origin: string;
		/** The create card's text; the page keeps it across tabs. */
		draft: { open: boolean; title: string; body: string };
	} = $props();
	// Derived, not captured: a repository switch changes the origin prop and
	// the list must follow it.
	let info = $state<GithubRepoInfo | null>(null);
	/** Origin's identity is settled: only then is the target known. */
	let ready = $state(false);
	let infoToken = 0;
	let remotes = $state<GithubRemote[]>([]);
	let remotesToken = 0;

	/** Where PRs are listed and opened; a fork offers its parent first. */
	const targets = $derived([...new Set([info?.parent ?? origin, origin])]);
	let chosenTarget = $state('');
	const target = $derived(targets.includes(chosenTarget) ? chosenTarget : targets[0]);
	/** Where the PR's branch lives: by default the remote the current branch
	 *  is pushed to. */
	const sources = $derived([...new Set([origin, ...remotes.map((r) => r.slug)])]);
	let chosenSource = $state('');
	const source = $derived(
		sources.includes(chosenSource)
			? chosenSource
			: (remotes.find((r) => r.tracked)?.slug ?? origin)
	);
	const sameRepo = $derived(source === target);

	const repoRoot = $derived(git.status?.repo_root ?? null);
	const currentBranch = $derived(git.status?.branch ?? '');

	const parts = $derived(target.split('/'));
	const owner = $derived(parts[0] ?? '');
	const repo = $derived(parts[1] ?? '');

	let pulls = $state<GithubPull[]>([]);
	let failure = $state<GithubApiFailure | null>(null);
	let loading = $state(false);
	/** Guards against a slow list landing after a repository switch. */
	let loadToken = 0;

	/** The PR whose detail is open (by number), null when closed. */
	let openFor = $state<number | null>(null);
	/** Comments per PR number (the issue-comments endpoint answers for PRs
	 *  too), fetched lazily when a row is opened. */
	let commentCache = $state<Record<number, GithubComment[]>>({});
	let commentsLoading = $state(false);
	let commentsFailure = $state<GithubApiFailure | null>(null);
	let commentsToken = 0;

	async function loadComments(number: number): Promise<void> {
		// The newest call owns the flag and the failure, also on a cache hit:
		// another PR's failure or spinner must not stand under this one.
		const token = ++commentsToken;
		commentsLoading = false;
		commentsFailure = null;
		if (commentCache[number] !== undefined) return;
		commentsLoading = true;
		const list = loadToken;
		try {
			const result = await githubIssueComments(baseUrl, owner, repo, number);
			// The cache is per PR: an overtaken answer is still right for its
			// own PR, as long as the list was not reloaded.
			if (list === loadToken) commentCache[number] = result;
		} catch (err) {
			if (token === commentsToken) commentsFailure = asGithubFailure(err);
		} finally {
			if (token === commentsToken) commentsLoading = false;
		}
	}

	/** Comment drafts per PR number, and the one being sent. */
	let commentDrafts = $state<Record<number, string>>({});
	let sending = $state(false);

	/** A PR takes comments through the issue endpoint, like its list. */
	async function sendComment(number: number): Promise<void> {
		const text = commentDrafts[number] ?? '';
		if (sending || text.trim() === '') return;
		sending = true;
		try {
			await githubIssueComment(baseUrl, owner, repo, number, text);
			ui.setStatus(t('git.issueCommented'), 'ok');
			delete commentDrafts[number];
			delete commentCache[number];
			void loadComments(number);
		} catch (err) {
			ui.setStatus(asGithubFailure(err).message);
		} finally {
			sending = false;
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

	// GitHub rejects a PR whose head or base does not exist on the remote, so
	// the create card offers only the remote's branches instead of free text.
	let branches = $state<string[]>([]);
	let headBranches = $state<string[]>([]);
	let branchesLoaded = $state(false);
	let branchesFailure = $state<string | null>(null);
	/** Same guard for the branch list. */
	let branchToken = 0;

	let head = $state('');
	let base = $state('');
	let creating = $state(false);
	let createError = $state<string | null>(null);

	/** True when the remote offers no branch other than base: head and base
	 *  can then never differ, so the dead end gets an explanation instead of
	 *  a silently disabled button. */
	const noOtherBranch = $derived(
		sameRepo && branchesLoaded && base !== '' && !branches.some((b) => b !== base)
	);

	async function loadBranches(): Promise<void> {
		const token = ++branchToken;
		branchesFailure = null;
		try {
			const [sourceOwner = '', sourceRepo = ''] = source.split('/');
			const [result, heads] = await Promise.all([
				githubBranchList(baseUrl, owner, repo),
				sameRepo ? null : githubBranchList(baseUrl, sourceOwner, sourceRepo)
			]);
			if (token !== branchToken) return;
			branches = result;
			headBranches = heads ?? result;
			branchesLoaded = true;
			prefillBranches();
		} catch (err) {
			if (token === branchToken) {
				branchesFailure = asGithubFailure(err).message;
				branches = [];
				headBranches = [];
				branchesLoaded = false;
			}
		}
	}

	/** Discovery-first: base is the target's default branch, head
	 *  is the branch the user is on when it was pushed — otherwise the first
	 *  branch that differs from base. */
	function prefillBranches(): void {
		if (!branchesLoaded) return;
		if (!branches.includes(base)) {
			const preferred =
				target === origin ? info?.default_branch : info?.parent_default_branch;
			base =
				[preferred, 'main'].find((b) => b !== undefined && branches.includes(b)) ??
				branches[0] ??
				'';
		}
		if (!headBranches.includes(head)) {
			head = headBranches.includes(currentBranch)
				? currentBranch
				: headBranches.find((b) => !sameRepo || b !== base) ?? '';
		}
	}

	async function load(): Promise<void> {
		const token = ++loadToken;
		loading = true;
		failure = null;
		openFor = null;
		commentCache = {};
		commentsFailure = null;
		try {
			const result = await githubPrList(baseUrl, owner, repo);
			if (token === loadToken) pulls = result;
		} catch (err) {
			if (token === loadToken) {
				failure = asGithubFailure(err);
				pulls = [];
			}
		} finally {
			if (token === loadToken) loading = false;
		}
	}

	async function loadInfo(slug: string): Promise<void> {
		const token = ++infoToken;
		ready = false;
		info = null;
		pulls = [];
		base = '';
		head = '';
		const [o = '', r = ''] = slug.split('/');
		// Without it only the fork's parent is missing; the list reports the
		// actual failure.
		const result = await githubRepoInfo(baseUrl, o, r).catch(() => null);
		if (token !== infoToken) return;
		info = result;
		ready = true;
	}

	async function loadRemotes(path: string | null): Promise<void> {
		const token = ++remotesToken;
		const result = path ? await githubRepoRemotes(path, baseUrl).catch(() => []) : [];
		if (token === remotesToken) remotes = result;
	}

	// Mount (and any origin change) settles the target first; the list and the
	// branches follow it. The tokens make late responses harmless.
	$effect(() => {
		void baseUrl;
		void loadInfo(origin);
	});
	$effect(() => {
		void currentBranch;
		void loadRemotes(repoRoot);
	});
	$effect(() => {
		void target;
		if (ready) void load();
	});
	$effect(() => {
		void target;
		void source;
		if (ready) void loadBranches();
	});

	function toggleCreate(): void {
		draft.open = !draft.open;
		createError = null;
		// Discovery-first: the head branch is the one the user is on; with the
		// branch list loaded the dropdown values are the safe ones.
		if (draft.open) {
			if (head === '') head = currentBranch;
			prefillBranches();
			// A branch pushed since the tab opened belongs in the list.
			if (ready) void loadBranches();
		}
	}

	async function create(): Promise<void> {
		if (creating) return;
		creating = true;
		createError = null;
		const headRef = sameRepo ? head : `${source.split('/')[0]}:${head}`;
		try {
			const pr = await githubPrCreate(
				baseUrl,
				owner,
				repo,
				draft.title,
				draft.body,
				headRef,
				base
			);
			ui.setStatus(t('git.prCreated').replace('{n}', String(pr.number)), 'ok');
			draft.open = false;
			draft.title = '';
			draft.body = '';
			head = '';
			await load();
		} catch (err) {
			createError = asGithubFailure(err).message;
		} finally {
			creating = false;
		}
	}
</script>

<div class="gh">
	<header class="gh-head">
		<span class="gh-title">{t('git.prsTitle')}</span>
		{#if targets.length > 1}
			<select
				title={t('git.prTargetLabel')}
				aria-label={t('git.prTargetLabel')}
				value={target}
				onchange={(e) => {
					chosenTarget = e.currentTarget.value;
					base = '';
				}}
			>
				{#each targets as slug (slug)}
					<option value={slug}>{slug}</option>
				{/each}
			</select>
		{/if}
		<button
			title={t('git.refresh')}
			onclick={() => {
				void load();
				if (ready) void loadBranches();
			}}
		>
			<Icon name="refresh" size={13} />
		</button>
		<button title={t('git.prNewTitle')} onclick={toggleCreate}>
			<Icon name="plus" size={13} />
		</button>
	</header>

	{#if failure?.code === 'auth'}
		<p class="banner">{t('git.ghAuthRejected')}</p>
	{:else if failure?.code === 'rate'}
		<p class="banner">{t('git.ghRateLimited')}</p>
	{:else if failure}
		<p class="error">{failure.message}</p>
	{/if}

	{#if draft.open}
		<form
			class="create"
			onsubmit={(e) => {
				e.preventDefault();
				void create();
			}}
		>
			<h3>{t('git.prNewTitle')}</h3>
			<label>
				<span>{t('git.prTitleLabel')}</span>
				<input bind:value={draft.title} maxlength={256} required />
			</label>
			<label>
				<span>{t('git.prBodyLabel')}</span>
				<textarea bind:value={draft.body} rows={4}></textarea>
			</label>
			{#if sources.length > 1}
				<label>
					<span>{t('git.prSourceLabel')}</span>
					<select
						value={source}
						onchange={(e) => {
							chosenSource = e.currentTarget.value;
							head = '';
						}}
					>
						{#each sources as slug (slug)}
							<option value={slug}>{slug}</option>
						{/each}
					</select>
				</label>
			{/if}
			<div class="branch-row">
				<label>
					<span>{t('git.prHeadLabel')}</span>
					{#if headBranches.length > 0}
						<select bind:value={head} required>
							{#each headBranches as b (b)}
								<option value={b}>{b}</option>
							{/each}
						</select>
					{:else}
						<input bind:value={head} required />
					{/if}
				</label>
				<label>
					<span>{t('git.prBaseLabel')}</span>
					{#if branches.length > 0}
						<select bind:value={base} required>
							{#each branches as b (b)}
								<option value={b}>{b}</option>
							{/each}
						</select>
					{:else}
						<input bind:value={base} required />
					{/if}
				</label>
			</div>
			{#if branchesFailure}
				<p class="hint">{branchesFailure}</p>
			{:else if noOtherBranch}
				<p class="hint">
					{t('git.prNoOtherBranch').replace('{branch}', base)}
				</p>
			{:else if sameRepo && head.trim() !== '' && head.trim() === base.trim()}
				<p class="hint">{t('git.prSameBranch')}</p>
			{/if}
			{#if createError}
				<p class="error">{createError}</p>
			{/if}
			<button
				type="submit"
				disabled={creating ||
					draft.title.trim() === '' ||
					head.trim() === '' ||
					(sameRepo && head.trim() === base.trim())}
			>
				{creating ? t('git.prCreating') : t('git.prCreate')}
			</button>
		</form>
	{/if}

	{#if (loading || !ready) && pulls.length === 0}
		<p class="hint">{t('github.loading')}</p>
	{:else if pulls.length === 0 && !failure}
		<p class="hint">{t('git.prsEmpty')}</p>
	{:else}
		<ul class="list">
			{#each pulls as pr (pr.number)}
				<li>
					<div class="row">
						<button
							type="button"
							class="row-line"
							aria-expanded={openFor === pr.number}
							onclick={() => toggleDetail(pr.number)}
						>
							<span class="num mono">#{pr.number}</span>
							<span class="title" title={pr.title}>{pr.title}</span>
							<span class="meta">{pr.author}</span>
							<span class="meta mono">{pr.head} → {pr.base}</span>
						</button>
						<button
							class="link"
							title={pr.html_url}
							onclick={() => void openExternalUrl(pr.html_url)}
						>
							<Icon name="web" size={12} />
						</button>
					</div>
					{#if openFor === pr.number}
						<div class="detail">
							<p class="pr-meta mono">{formatWhen(pr.created_at)} · {pr.state}</p>
							{#if pr.body.trim() !== ''}
								<p class="pr-body">{pr.body}</p>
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
							{:else if (commentCache[pr.number] ?? []).length === 0}
								<p class="hint">{t('git.prCommentsEmpty')}</p>
							{:else}
								<ul class="comments">
									{#each commentCache[pr.number] ?? [] as c (c.id)}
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
									void sendComment(pr.number);
								}}
							>
								<textarea
									value={commentDrafts[pr.number] ?? ''}
									oninput={(e) => (commentDrafts[pr.number] = e.currentTarget.value)}
									rows={3}
									placeholder={t('git.issueCommentPlaceholder')}
								></textarea>
								<button
									type="submit"
									disabled={sending || (commentDrafts[pr.number] ?? '').trim() === ''}
								>
									{sending ? t('git.issueCommentSending') : t('git.issueCommentSend')}
								</button>
							</form>
							<button
								class="link-row"
								onclick={() => void openExternalUrl(pr.html_url)}
							>
								<Icon name="web" size={12} />
								<span class="mono">{pr.html_url}</span>
							</button>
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
	.gh-head select {
		font: inherit;
		color: inherit;
		background: var(--bg-input, rgba(255, 255, 255, 0.04));
		border: 1px solid var(--border);
		border-radius: 4px;
		padding: 2px 5px;
		min-width: 0;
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
	.create {
		display: flex;
		flex-direction: column;
		gap: 8px;
		padding: 8px 12px 12px;
		border-bottom: 1px solid var(--border);
	}
	.create h3 {
		margin: 0;
		font-size: 12px;
	}
	.create label {
		display: flex;
		flex-direction: column;
		gap: 3px;
	}
	.create label span {
		color: var(--fg-muted);
		font-size: 11px;
	}
	.create input,
	.create textarea,
	.create select {
		font: inherit;
		color: inherit;
		background: var(--bg-input, rgba(255, 255, 255, 0.04));
		border: 1px solid var(--border);
		border-radius: 4px;
		padding: 5px 7px;
		resize: vertical;
	}
	.create select {
		resize: none;
	}
	.branch-row {
		display: flex;
		gap: 8px;
	}
	.branch-row label {
		flex: 1;
	}
	.create button[type='submit'] {
		align-self: flex-start;
		font: inherit;
		color: inherit;
		background: var(--bg-hover);
		border: 1px solid var(--border);
		border-radius: 4px;
		padding: 5px 12px;
		cursor: pointer;
	}
	.create button[type='submit']:disabled {
		opacity: 0.5;
		cursor: default;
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
	.row {
		display: flex;
		align-items: center;
		gap: 8px;
		min-width: 0;
	}
	/* The row text is the click target for the inline detail; the globe stays
	   a separate button for the browser link. */
	.row-line {
		flex: 1;
		min-width: 0;
		display: flex;
		align-items: center;
		gap: 8px;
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
	.pr-meta {
		color: var(--fg-muted);
	}
	.pr-body,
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
	.link-row {
		align-self: flex-start;
		display: flex;
		align-items: center;
		gap: 6px;
		background: none;
		border: none;
		color: var(--fg-muted);
		cursor: pointer;
		padding: 2px 0;
		font: inherit;
	}
	.link {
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