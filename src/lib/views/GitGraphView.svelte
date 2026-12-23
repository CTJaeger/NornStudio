<script lang="ts">
/**
 * Commit graph (Phase 2d): the workspace repository's history as lanes —
 * virtualized rows (a monorepo page is 500 commits and the list grows by
 * scrolling), an SVG overlay for bubbles and merge curves, and a detail pane
 * with the message, the changed files (lazy, cached per selection) and the
 * tags on the selected commit. Phase 2e adds the GitHub review comments of
 * the selected commit (lazy per sha, cached) and a chip with the count on
 * rows whose comments are already known. Rendered by RepositoryView.
 *
 * The lane geometry itself lives in lib/git/lanes.ts (pure, fixture-tested);
 * this file only turns a layout into pixels.
 */
import {
	gitLog,
	gitCommitFiles,
	gitTagList,
	githubCommitComments,
	githubCommitComment,
	githubPrList,
	asGithubFailure,
	type GitCommitInfo,
	type GitCommitFile,
	type GitTagInfo,
	type GithubComment,
	type GithubApiFailure,
	type GithubPull
} from '../ipc';
import { git } from '../stores/git.svelte';
import { ui } from '../stores/ui.svelte';
import { computeLanes, edgesInWindow, type LaneEdge } from '../git/lanes';
import { t } from '../i18n';
import Icon from '../components/Icon.svelte';

// The GitHub extras (comment chips, the comment list) only appear when the
// repository has a GitHub origin and a token is connected; the page passes
// them down, defaults keep the graph usable without them.
let {
	origin = null,
	connected = false,
	baseUrl = 'https://github.com',
	onOpenPulls = undefined
}: {
	origin: string | null;
	connected: boolean;
	baseUrl: string;
	/** A PR row click hands over to the Pull requests tab, where the full
	 *  list, comments and states live. */
	onOpenPulls?: () => void;
} = $props();
// Derived, not captured: the origin prop changes with the open repository.
const ghParts = $derived((origin ?? '').split('/'));
const ghOwner = $derived(ghParts[0] ?? '');
const ghRepo = $derived(ghParts[1] ?? '');

/** Fixed row height and lane pitch: virtualization needs a stable row size
 *  to map scroll offset → visible window. */
const ROW_H = 26;
const LANE_W = 14;
/** Left margin before the first lane centre. */
const LANE_PAD = 12;
/** Rows rendered outside the viewport so fast scrolls never flash empty. */
const OVERSCAN = 12;
/** Load the next page this many px before the bottom. */
const PAGE_AHEAD_PX = 400;

/** Status glyph letters — the same vocabulary the source-control pane uses. */
const GLYPHS: Record<string, string> = {
	modified: 'M',
	added: 'A',
	deleted: 'D',
	renamed: 'R'
};

let commits = $state<GitCommitInfo[]>([]);
let hasMore = $state(false);
let loading = $state(false);
let error = $state<string | null>(null);
let selected = $state<string | null>(null);
let tags = $state<GitTagInfo[]>([]);
/** Files of the selected commit; null while loading or for another commit. */
let files = $state<{ oid: string; files: GitCommitFile[]; truncated: boolean } | null>(null);
let filesBusy = $state(false);
let scrollTop = $state(0);
let viewHeight = $state(600);
/** Guards against a slow file fetch landing after a newer selection. */
let filesToken = 0;
/** The origin's OPEN pull requests — GitHub's side standing next to the
 *  local graph (user ask 2026-12-13). Null means "not loaded, or a failure
 *  the strip must not duplicate": the Pull requests tab carries the states
 *  (auth, rate limit) for those. */
let pulls = $state<GithubPull[] | null>(null);

/** GitHub review comments per commit sha — fetched lazily on selection and
 *  kept for the session, so re-selecting a commit costs no request and a row
 *  chip can show the count once it is known. */
let commentCache = $state<Record<string, GithubComment[]>>({});
let commentsLoading = $state(false);
/** The failure belongs to one commit: another selection must not show it. */
let commentsFailure = $state<{ oid: string; failure: GithubApiFailure } | null>(null);
let commentsToken = 0;
/** Guards the history list: a reload or a repository switch outdates every
 *  log request that is still on its way. */
let logToken = 0;
/** Draft of the commit comment box; cleared once the comment is posted. */
let commitComment = $state('');
let commentSending = $state(false);

/** The graph follows the repository, which may be an ancestor of the
 *  workspace folder — repo_root is the only correct path. */
const repoPath = $derived(git.status?.repo_root ?? null);

const layout = $derived(
	computeLanes(
		commits.map((c) => ({ oid: c.oid, parents: c.parents }))
	)
);
const laneColumnWidth = $derived(layout.laneCount * LANE_W + LANE_PAD * 2);
const totalHeight = $derived(commits.length * ROW_H);

const firstVisible = $derived(
	Math.max(0, Math.floor(scrollTop / ROW_H) - OVERSCAN)
);
const lastVisible = $derived(
	Math.min(commits.length, Math.ceil((scrollTop + viewHeight) / ROW_H) + OVERSCAN)
);
const visible = $derived(commits.slice(firstVisible, lastVisible));
/** Only edges crossing the rendered window — a 5000-row history must not
 *  put thousands of paths in the DOM. */
const visibleEdges = $derived(edgesInWindow(layout.edges, firstVisible, lastVisible));

const selectedCommit = $derived(
	selected === null ? null : (commits.find((c) => c.oid === selected) ?? null)
);
const commentFailure = $derived(
	commentsFailure !== null && commentsFailure.oid === selected ? commentsFailure.failure : null
);
const selectedTags = $derived(
	selected === null ? [] : tags.filter((tag) => tag.oid === selected)
);

function laneX(lane: number): number {
	return LANE_PAD + lane * LANE_W + LANE_W / 2;
}

/** Child row → parent row: a straight drop when the lanes match, an S-curve
 *  when the line moves sideways (a merge or a branch point). */
function edgePath(e: LaneEdge): string {
	const x1 = laneX(e.fromLane);
	const y1 = e.from * ROW_H + ROW_H / 2;
	const x2 = laneX(e.toLane);
	const y2 = e.to * ROW_H + ROW_H / 2;
	if (x1 === x2) return `M${x1} ${y1}L${x2} ${y2}`;
	const midY = (y1 + y2) / 2;
	return `M${x1} ${y1}C${x1} ${midY} ${x2} ${midY} ${x2} ${y2}`;
}

/** GitHub's ISO time in the reader's own format. */
function formatWhen(iso: string): string {
	const d = new Date(iso);
	return Number.isNaN(d.getTime()) ? iso : d.toLocaleString();
}

function formatDate(time: number): string {
	return new Date(time * 1000).toLocaleDateString(undefined, {
		year: 'numeric',
		month: '2-digit',
		day: '2-digit'
	});
}

/** `keepSelection` reloads in place (a new commit or a checkout landed on the
 *  same repository): the chosen commit, its file list and its cached comments
 *  survive as long as the commit still exists. A repository switch passes
 *  false — everything above belongs to the old history. */
async function refresh(keepSelection = false): Promise<void> {
	error = null;
	const path = repoPath;
	const token = ++logToken;
	// A reload in place keeps the depth the user scrolled to.
	const wanted = keepSelection ? commits.length : 0;
	if (!path) {
		loading = false;
		commits = [];
		hasMore = false;
		tags = [];
		selected = null;
		files = null;
		commentCache = {};
		return;
	}
	loading = true;
	try {
		let page = await gitLog(path, 0);
		let list = page.commits;
		while (token === logToken && page.has_more && list.length < wanted && page.commits.length > 0) {
			page = await gitLog(path, list.length);
			list = [...list, ...page.commits];
		}
		const tagList = await gitTagList(path);
		if (token !== logToken) return;
		commits = list;
		hasMore = page.has_more;
		tags = tagList;
		const keep = keepSelection && selected !== null && commits.some((c) => c.oid === selected);
		if (!keep) {
			selected = null;
			files = null;
			// Comments belong to the previous repository's shas.
			commentCache = {};
			commentsFailure = null;
		}
	} catch (err) {
		if (token === logToken) error = String(err);
	} finally {
		if (token === logToken) loading = false;
	}
}

/** The open-PR strip: one list call per origin/connection/base change.
 *  Failures stay silent here — the Pull requests tab explains them. */
async function loadPulls(): Promise<void> {
	const owner = ghOwner;
	const repo = ghRepo;
	if (!origin || !connected || !owner || !repo) {
		pulls = null;
		return;
	}
	try {
		const result = await githubPrList(baseUrl, owner, repo);
		// A workspace switch mid-fetch must not repaint the strip with the
		// repository that was open when the request started.
		if (ghOwner === owner && ghRepo === repo) {
			pulls = result;
		}
	} catch {
		if (ghOwner === owner && ghRepo === repo) {
			pulls = null;
		}
	}
}

async function loadMore(): Promise<void> {
	const path = repoPath;
	if (!path || loading || !hasMore) return;
	const token = logToken;
	loading = true;
	try {
		const page = await gitLog(path, commits.length);
		// A reload replaced the list meanwhile: this page has the old offset.
		if (token !== logToken) return;
		commits = [...commits, ...page.commits];
		hasMore = page.has_more;
	} catch (err) {
		if (token === logToken) error = String(err);
	} finally {
		if (token === logToken) loading = false;
	}
}

async function selectCommit(oid: string): Promise<void> {
	selected = oid;
	const path = repoPath;
	if (!path) return;
	const token = ++filesToken;
	files = null;
	filesBusy = true;
	// Before the await: a slow file list must not start the comments of a
	// commit that is no longer the selected one.
	void loadComments(oid);
	try {
		const result = await gitCommitFiles(path, oid);
		if (token === filesToken) files = { oid, ...result };
	} catch (err) {
		if (token === filesToken) error = String(err);
	} finally {
		if (token === filesToken) filesBusy = false;
	}
}

/** One lazy fetch per sha: the cache hit returns immediately, so scrolling
 *  back to a commit never re-queries GitHub. Unpushed commits are skipped —
 *  GitHub holds no state for them and the endpoint would only 404. */
async function loadComments(oid: string): Promise<void> {
	// The newest call owns the loading flag, also when it has nothing to load.
	const token = ++commentsToken;
	commentsLoading = false;
	if (!origin || !connected || !ghOwner || !ghRepo) return;
	if (!commits.some((c) => c.oid === oid && c.pushed)) return;
	if (commentCache[oid]) return;
	commentsLoading = true;
	if (commentsFailure?.oid === oid) commentsFailure = null;
	const owner = ghOwner;
	const repo = ghRepo;
	try {
		const result = await githubCommitComments(baseUrl, owner, repo, oid);
		// The cache is per commit, so an overtaken answer is still right for
		// its own commit — as long as the repository is the same.
		if (ghOwner === owner && ghRepo === repo) {
			commentCache = { ...commentCache, [oid]: result };
		}
	} catch (err) {
		if (token === commentsToken) commentsFailure = { oid, failure: asGithubFailure(err) };
	} finally {
		if (token === commentsToken) commentsLoading = false;
	}
}

/** Posts the draft to GitHub and drops the cache entry so the refetch shows
 *  the new comment — the same loop the Issues tab runs for its comment box. */
async function sendCommitComment(): Promise<void> {
	const commit = selectedCommit;
	if (!commit || !commit.pushed || commentSending) return;
	const body = commitComment.trim();
	if (body === '') return;
	commentSending = true;
	try {
		await githubCommitComment(baseUrl, ghOwner, ghRepo, commit.oid, body);
		ui.setStatus(t('git.commitCommented'), 'ok');
		commitComment = '';
		delete commentCache[commit.oid];
		void loadComments(commit.oid);
	} catch (err) {
		ui.setStatus(asGithubFailure(err).message);
	} finally {
		commentSending = false;
	}
}

function onScroll(e: Event): void {
	const el = e.currentTarget as HTMLElement;
	scrollTop = el.scrollTop;
	viewHeight = el.clientHeight;
	if (el.scrollTop + el.clientHeight > totalHeight - PAGE_AHEAD_PX) {
		void loadMore();
	}
}

// The graph follows the open repository: a workspace switch (or the first
// status arrival) reloads it from page one.
$effect(() => {
	const path = repoPath;
	void path;
	void refresh();
	return () => {
		// A file fetch started for the old repository must not land in the new.
		filesToken++;
	};
});

// The strip follows the repository's GitHub side: a workspace switch, a
// reconnect or a base change refetches the open-PR list.
$effect(() => {
	void origin;
	void connected;
	void baseUrl;
	void ghOwner;
	void ghRepo;
	void loadPulls();
});

// …and follows the history inside it: commits, checkouts and pulls change the
// head the git store reports, so the list reloads in place instead of showing
// a graph that is missing the commits just made.
let historyKey = '';
$effect(() => {
	const st = git.status;
	const root = st?.repo_root ?? '';
	const key = `${root}|${st?.branch ?? ''}|${st?.head_short ?? ''}`;
	if (historyKey === key) return;
	const prevRoot = historyKey.split('|')[0];
	historyKey = key;
	// No repo yet, or a different one: the repo effect owns (the first) load.
	if (!root || prevRoot !== root) return;
	void refresh(true);
});
</script>

<div class="graph">
	<section class="list-pane">
		<header class="graph-head">
			<span class="graph-title">{t('git.graphTitle')}</span>
			<button title={t('git.refresh')} onclick={() => void refresh(true)}>
				<Icon name="refresh" size={13} />
			</button>
		</header>

		{#if pulls !== null}
			<div class="pr-strip">
				<span class="pr-strip-title">{t('git.prsTitle')}</span>
				{#if pulls.length === 0}
					<span class="pr-strip-empty">{t('git.prsEmpty')}</span>
				{:else}
					<div class="pr-rows">
						{#each pulls as pr (pr.number)}
							<!-- role=button div, not <button>: WebKitGTK collapses an
							     overflow-hidden child inside a flex <button> to zero height. -->
							<div
								class="pr-row"
								role="button"
								tabindex="0"
								title={`${pr.head} → ${pr.base}`}
								onclick={() => onOpenPulls?.()}
								onkeydown={(e) => {
									if (e.key === 'Enter' || e.key === ' ') {
										e.preventDefault();
										onOpenPulls?.();
									}
								}}
							>
								<span class="pr-num">#{pr.number}</span>
								<span class="pr-title">{pr.title}</span>
								<span class="pr-author">{pr.author}</span>
							</div>
						{/each}
					</div>
				{/if}
			</div>
		{/if}

		{#if error}
			<p class="error">{error}</p>
		{/if}
		{#if repoPath === null}
			<p class="hint">{t('git.graphNoRepo')}</p>
		{:else if loading && commits.length === 0}
			<p class="hint">{t('git.graphLoading')}</p>
		{:else if commits.length === 0}
			<p class="hint">{t('git.graphEmpty')}</p>
		{:else}
			<div class="scroller" onscroll={onScroll} bind:clientHeight={viewHeight}>
				<div class="sizer" style:height={`${totalHeight}px`}>
					<svg
						class="lanes"
						width={laneColumnWidth}
						height={totalHeight}
						aria-hidden="true"
					>
						{#each visibleEdges as e (e.from + ':' + e.to + ':' + e.toLane)}
							<path class="lane-edge" d={edgePath(e)} />
						{/each}
						{#each visible as commit, k (commit.oid)}
							<circle
								class="lane-bubble"
								class:selected={selected === commit.oid}
								cx={laneX(layout.rows[firstVisible + k].lane)}
								cy={(firstVisible + k) * ROW_H + ROW_H / 2}
								r="3.4"
							/>
						{/each}
					</svg>
					{#each visible as commit, k (commit.oid)}
						<button
							type="button"
							class="row"
							class:selected={selected === commit.oid}
							style:top={`${(firstVisible + k) * ROW_H}px`}
							style:padding-left={`${laneColumnWidth + 6}px`}
							onclick={() => void selectCommit(commit.oid)}
						>
							<span class="subject" title={commit.summary}>{commit.summary}</span>
							{#if commit.refs.length > 0}
								<span class="refs">
									{#each commit.refs as ref (ref)}
										<span class="chip" title={ref}>{ref}</span>
									{/each}
								</span>
							{/if}
							{#if (commentCache[commit.oid]?.length ?? 0) > 0}
								<span
									class="chip"
									title={t('git.commentsCount').replace(
										'{n}',
										String(commentCache[commit.oid]?.length ?? 0)
									)}
								>
									💬 {commentCache[commit.oid]?.length ?? 0}
								</span>
							{/if}
							<span class="meta author">{commit.author}</span>
							<span class="meta date">{formatDate(commit.time)}</span>
							<span class="meta sha">{commit.oid.slice(0, 7)}</span>
						</button>
					{/each}
				</div>
			</div>
			{#if loading}
				<p class="hint more">{t('git.graphLoading')}</p>
			{/if}
		{/if}
	</section>

	<aside class="detail">
		{#if selectedCommit}
			<h2 class="detail-summary">{selectedCommit.summary}</h2>
			{#if selectedCommit.body}
				<p class="detail-body">{selectedCommit.body}</p>
			{/if}
			<dl class="detail-meta">
				<dt>{t('git.graphAuthor')}</dt>
				<dd>{selectedCommit.author} &lt;{selectedCommit.email}&gt;</dd>
				<dt>{t('git.graphDate')}</dt>
				<dd>{new Date(selectedCommit.time * 1000).toLocaleString()}</dd>
				<dt>{t('git.graphSha')}</dt>
				<dd class="mono">{selectedCommit.oid}</dd>
			</dl>
			{#if selectedCommit.refs.length > 0}
				<div class="refs">
					{#each selectedCommit.refs as ref (ref)}
						<span class="chip" title={ref}>{ref}</span>
					{/each}
				</div>
			{/if}
			{#if selectedTags.length > 0}
				<h3>{t('git.graphTags')}</h3>
				<div class="refs">
					{#each selectedTags as tag (tag.name)}
						<span class="chip">{tag.name}</span>
					{/each}
				</div>
			{/if}
			<h3>{t('git.graphFiles')}</h3>
			{#if filesBusy}
				<p class="hint">{t('git.graphLoading')}</p>
			{:else if files}
				{#if files.truncated}
					<p class="hint">{t('git.graphFilesTruncated')}</p>
				{/if}
				<ul class="file-list">
					{#each files.files as f (f.path)}
						<li title={f.path}>
							<span class="glyph">{GLYPHS[f.status] ?? '•'}</span>
							<span class="path">{f.path}</span>
						</li>
					{/each}
				</ul>
			{/if}
			{#if origin && connected}
				<h3>{t('git.commitComments')}</h3>
				{#if !selectedCommit.pushed}
					<!-- GitHub holds no state for an unpushed commit; asking
					     would only 404, so say what is true instead. -->
					<p class="hint">{t('git.commitCommentsUnpushed')}</p>
				{:else if commentFailure?.code === 'auth'}
					<p class="hint">{t('git.ghAuthRejected')}</p>
				{:else if commentFailure?.code === 'rate'}
					<p class="hint">{t('git.ghRateLimited')}</p>
				{:else if commentFailure}
					<p class="error">{commentFailure.message}</p>
				{:else if commentsLoading}
					<p class="hint">{t('git.graphLoading')}</p>
				{:else if (commentCache[selectedCommit.oid]?.length ?? 0) > 0}
					<ul class="comment-list">
						{#each commentCache[selectedCommit.oid] ?? [] as c (c.id)}
							<li>
								<span class="comment-meta">
									{c.author} · {formatWhen(c.created_at)}
								</span>
								<p class="comment-body">{c.body}</p>
							</li>
						{/each}
					</ul>
				{:else}
					<p class="hint">{t('git.commitCommentsEmpty')}</p>
				{/if}
				{#if selectedCommit.pushed}
					<form
						class="comment-box"
						onsubmit={(e) => {
							e.preventDefault();
							void sendCommitComment();
						}}
					>
						<textarea
							bind:value={commitComment}
							rows={3}
							placeholder={t('git.commitCommentPlaceholder')}
						></textarea>
						<button
							type="submit"
							disabled={commentSending || commitComment.trim() === ''}
						>
							{commentSending
								? t('git.commitCommentSending')
								: t('git.commitCommentSend')}
						</button>
					</form>
				{/if}
			{/if}
		{:else}
			<p class="hint">{t('git.graphSelectHint')}</p>
		{/if}
	</aside>
</div>

<style>
	.graph {
		display: flex;
		height: 100%;
		overflow: hidden;
		font-size: 12px;
	}
	.list-pane {
		display: flex;
		flex-direction: column;
		flex: 1;
		min-width: 0;
	}
	.graph-head {
		display: flex;
		align-items: center;
		justify-content: space-between;
		padding: 10px 12px 6px;
	}
	.graph-title {
		font-weight: 600;
	}
	.scroller {
		flex: 1;
		overflow: auto;
		position: relative;
	}
	.sizer {
		position: relative;
		min-width: 100%;
	}
	.lanes {
		position: absolute;
		top: 0;
		left: 0;
		overflow: visible;
	}
	.lane-edge {
		fill: none;
		stroke: var(--border);
		stroke-width: 1.5;
	}
	.lane-bubble {
		fill: var(--bg-panel);
		stroke: var(--fg-muted);
		stroke-width: 1.5;
	}
	.lane-bubble.selected {
		stroke: var(--accent, #6c93ff);
		fill: var(--accent, #6c93ff);
	}
	.row {
		position: absolute;
		left: 0;
		right: 0;
		height: 26px;
		display: flex;
		align-items: center;
		gap: 8px;
		background: none;
		border: none;
		color: inherit;
		font: inherit;
		text-align: left;
		cursor: pointer;
		padding-right: 10px;
	}
	.row:hover {
		background: var(--bg-hover);
	}
	.row.selected {
		background: var(--bg-hover);
	}
	.subject {
		flex: 1;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.refs {
		display: flex;
		gap: 4px;
		flex: none;
	}
	.chip {
		border: 1px solid var(--border);
		border-radius: 999px;
		padding: 0 6px;
		font-size: 10px;
		color: var(--fg-muted);
		white-space: nowrap;
		/* Remote-tracking names run long (dependabot branch heads); the
		   title carries the full name when the chip ellipsizes. */
		max-width: 240px;
		overflow: hidden;
		text-overflow: ellipsis;
	}
	/* Open-PR strip: GitHub's open side above the local graph. */
	.pr-strip {
		display: flex;
		flex-direction: column;
		gap: 4px;
		padding: 6px 10px;
		border-bottom: 1px solid var(--border);
		max-height: 180px;
		overflow-y: auto;
	}
	.pr-strip-title {
		font-size: 11px;
		color: var(--fg-muted);
	}
	.pr-strip-empty {
		font-size: 12px;
		color: var(--fg-muted);
	}
	.pr-rows {
		display: flex;
		flex-direction: column;
		gap: 2px;
	}
	.pr-row {
		display: flex;
		gap: 6px;
		align-items: baseline;
		background: none;
		border: none;
		padding: 2px 4px;
		border-radius: 6px;
		text-align: left;
		font-size: 12px;
		color: var(--fg);
		cursor: pointer;
	}
	.pr-row:hover {
		background: var(--bg-hover);
	}
	.pr-num {
		color: var(--fg-muted);
		flex: none;
	}
	.pr-title {
		flex: 1;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.pr-author {
		color: var(--fg-muted);
		flex: none;
	}
	.meta {
		flex: none;
		color: var(--fg-muted);
		font-size: 11px;
	}
	.meta.author {
		max-width: 140px;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.meta.sha {
		font-family: monospace;
	}
	.more {
		padding: 4px 12px 8px;
	}
	.hint {
		color: var(--fg-muted);
		margin: 0;
		padding: 6px 12px;
	}
	.error {
		color: var(--fg-error);
		margin: 0;
		padding: 6px 12px;
		overflow-wrap: anywhere;
	}
	.detail {
		width: 340px;
		flex: none;
		border-left: 1px solid var(--border);
		overflow-y: auto;
		padding: 12px;
		display: flex;
		flex-direction: column;
		gap: 8px;
	}
	.detail-summary {
		margin: 0;
		font-size: 13px;
		overflow-wrap: anywhere;
	}
	.detail-body {
		margin: 0;
		color: var(--fg-muted);
		white-space: pre-wrap;
		overflow-wrap: anywhere;
	}
	.detail-meta {
		margin: 0;
		display: grid;
		grid-template-columns: auto 1fr;
		gap: 2px 8px;
	}
	.detail-meta dt {
		color: var(--fg-muted);
	}
	.detail-meta dd {
		margin: 0;
		overflow-wrap: anywhere;
	}
	.mono {
		font-family: monospace;
		font-size: 11px;
	}
	.detail h3 {
		margin: 4px 0 0;
		font-size: 11px;
		color: var(--fg-muted);
		font-weight: 600;
	}
	.file-list {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 2px;
	}
	.file-list li {
		display: flex;
		align-items: center;
		gap: 6px;
		min-width: 0;
	}
	.glyph {
		flex: none;
		width: 14px;
		text-align: center;
		color: var(--fg-muted);
		font-weight: 600;
	}
	.file-list .path {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.comment-list {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 8px;
	}
	.comment-meta {
		color: var(--fg-muted);
		font-size: 11px;
	}
	.comment-body {
		margin: 2px 0 0;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
	}
	/* Commit comment box — same grammar as the Issues tab's box. */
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