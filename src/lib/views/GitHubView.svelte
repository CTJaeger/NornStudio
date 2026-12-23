<script lang="ts">
/**
 * GitHub sidebar view (Phase 2b): the connect card (pasted PAT or one-click
 * `gh` import) and, once connected, the searchable repository list: one row
 * per repository, the ones found on this computer first. Registered as
 * module `core.github`.
 *
 * The token never reaches this side: IPC returns presence booleans and the
 * verified login only, so nothing here can leak it.
 */
import { onMount, tick } from 'svelte';
import {
	githubAuthStatus,
	githubSaveToken,
	githubDisconnect,
	githubListRepos,
	ghImportToken,
	gitClone,
	githubRepoCreate,
	githubRepoRemotes,
	listDir,
	openExternalUrl,
	asGithubFailure,
	type GithubAuthStatus,
	type GithubRepo,
	type GithubUser
} from '../ipc';
import { settings } from '../stores/settings.svelte';
import { ui } from '../stores/ui.svelte';
import { workspaces } from '../stores/workspaces.svelte';
import { t } from '../i18n';
import { joinPath } from '../paths';
import Icon from '../components/Icon.svelte';

/** The verified login is not a secret; persisted so the "connected as" line
 *  survives restarts without another API round-trip. */
const LOGIN_KEY = 'norn.github.login';

let status = $state<GithubAuthStatus | null>(null);
let login = $state<string | null>(null);
let repos = $state<GithubRepo[] | null>(null);
let tokenInput = $state('');
let busy = $state(false);
let loading = $state(false);
/** Full name (owner/repo) while its clone runs; null when nothing is cloning.
 *  Not the bare name: two owners can have a repository of the same name. */
let cloningName = $state<string | null>(null);
let error = $state<string | null>(null);
/** New-repo form: name, visibility and the create-in-flight flag. */
let newRepoName = $state('');
let newRepoPrivate = $state(true);
let creatingRepo = $state(false);

let showNew = $state(false);
let showMenu = $state(false);
let newNameEl = $state<HTMLInputElement | null>(null);
let search = $state('');
/** Right-clicked repository and where its menu opens. */
let rowMenu = $state<{ repo: GithubRepo; x: number; y: number } | null>(null);
/** Folder of each repository found on this computer, by lowercase full name. */
let localPaths = $state<Record<string, string>>({});
let localToken = 0;

const matches = $derived(
	(repos ?? []).filter((r) => r.name.toLowerCase().includes(search.trim().toLowerCase()))
);
const groups = $derived([
	{ title: t('github.local'), list: matches.filter((r) => localPath(r) !== undefined) },
	{ title: t('github.allRepos'), list: matches.filter((r) => localPath(r) === undefined) }
]);

function localPath(repo: GithubRepo): string | undefined {
	return localPaths[repo.full_name.toLowerCase()];
}

/** Looks for the listed repositories among the known project folders and the
 *  folders directly inside them, where clones land. */
async function findLocal(list: GithubRepo[]): Promise<void> {
	const token = ++localToken;
	const found: Record<string, string> = {};
	// A folder name can stand for several repositories (same name, other owner).
	const wanted = new Map<string, string[]>();
	for (const r of list) {
		const name = r.name.toLowerCase();
		wanted.set(name, [...(wanted.get(name) ?? []), r.full_name.toLowerCase()]);
	}
	const slugsOf = async (path: string): Promise<string[]> =>
		(await githubRepoRemotes(path, baseUrl).catch(() => [])).map((r) => r.slug.toLowerCase());
	const roots = [...workspaces.projects]
		.sort((a, b) => b.lastOpenedMs - a.lastOpenedMs)
		.map((p) => p.path);
	// Clones land in the work folder when one is set.
	const workBase = settings.workBase.trim();
	if (workBase !== '' && !roots.includes(workBase)) roots.push(workBase);
	for (const path of roots) {
		for (const slug of await slugsOf(path)) found[slug] ??= path;
		const entries = (await listDir(path).catch(() => null))?.entries ?? [];
		for (const entry of entries) {
			const slugs = (entry.is_dir ? wanted.get(entry.name.toLowerCase()) : undefined) ?? [];
			const open = slugs.filter((slug) => found[slug] === undefined);
			if (open.length === 0) continue;
			// A plain folder inside a repository answers with the outer
			// repository's remotes, which do not name this one.
			const remotes = await slugsOf(entry.path);
			for (const slug of open) {
				if (remotes.includes(slug)) found[slug] = entry.path;
			}
		}
	}
	if (token === localToken) localPaths = found;
}

$effect(() => {
	void workspaces.projects.length;
	if (repos) void findLocal(repos);
});

/** "today", "yesterday", "3 days ago" — by calendar day. */
function ageLabel(iso: string | null): string {
	const at = iso ? new Date(iso) : null;
	if (!at || Number.isNaN(at.getTime())) return '';
	const days = Math.round((new Date().setHours(0, 0, 0, 0) - at.setHours(0, 0, 0, 0)) / 86_400_000);
	const fmt = new Intl.RelativeTimeFormat(settings.resolvedLanguage, { numeric: 'auto' });
	if (days < 7) return fmt.format(-Math.max(days, 0), 'day');
	if (days < 30) return fmt.format(-Math.floor(days / 7), 'week');
	if (days < 365) return fmt.format(-Math.floor(days / 30), 'month');
	return fmt.format(-Math.floor(days / 365), 'year');
}

async function toggleNew(): Promise<void> {
	showNew = !showNew;
	if (!showNew) return;
	await tick();
	newNameEl?.focus();
}

function openRowMenu(e: MouseEvent, repo: GithubRepo): void {
	e.preventDefault();
	e.stopPropagation();
	showMenu = false;
	rowMenu = {
		repo,
		x: Math.min(e.clientX, window.innerWidth - 200),
		y: Math.min(e.clientY, window.innerHeight - 120)
	};
}

function closeMenus(): void {
	showMenu = false;
	rowMenu = null;
}

function openOnWeb(repo: GithubRepo): void {
	openExternalUrl(`${baseUrl.replace(/\/+$/, '')}/${repo.full_name}`).catch((err: unknown) => {
		ui.setStatus(String(err));
	});
}

/** The configured API base; a non-string or empty config value falls back to
 *  the public endpoint rather than sending a malformed base to the backend. */
const baseUrl = $derived.by(() => {
	const v = settings.getModuleValue('core.github', 'baseUrl', 'https://github.com');
	return typeof v === 'string' && v.trim() !== '' ? v : 'https://github.com';
});

function readStoredLogin(): string | null {
	try {
		return localStorage.getItem(LOGIN_KEY);
	} catch {
		return null;
	}
}

function storeLogin(user: GithubUser): void {
	login = user.login;
	try {
		localStorage.setItem(LOGIN_KEY, user.login);
	} catch {
		// A missing login display is cosmetic; never block connect on it.
	}
}

async function refreshRepos(): Promise<void> {
	loading = true;
	error = null;
	try {
		repos = await githubListRepos(baseUrl);
	} catch (err) {
		repos = null;
		error = String(err);
	} finally {
		loading = false;
	}
}

async function refresh(): Promise<void> {
	error = null;
	try {
		status = await githubAuthStatus();
	} catch (err) {
		status = null;
		error = String(err);
		return;
	}
	if (status?.token_present) {
		await refreshRepos();
	} else {
		repos = null;
	}
}

async function connect(): Promise<void> {
	const token = tokenInput.trim();
	if (!token) return;
	busy = true;
	error = null;
	try {
		storeLogin(await githubSaveToken(baseUrl, token));
		tokenInput = '';
		status = await githubAuthStatus();
		await refreshRepos();
	} catch (err) {
		error = String(err);
	} finally {
		busy = false;
	}
}

async function importFromGh(): Promise<void> {
	busy = true;
	error = null;
	try {
		storeLogin(await ghImportToken(baseUrl));
		status = await githubAuthStatus();
		await refreshRepos();
	} catch (err) {
		error = String(err);
	} finally {
		busy = false;
	}
}

async function disconnect(): Promise<void> {
	busy = true;
	error = null;
	try {
		await githubDisconnect();
		login = null;
		try {
			localStorage.removeItem(LOGIN_KEY);
		} catch {
			// Cosmetic, same as storeLogin.
		}
		repos = null;
		status = await githubAuthStatus();
	} catch (err) {
		error = String(err);
	} finally {
		busy = false;
	}
}

async function clone(repo: GithubRepo, viaSsh = false): Promise<void> {
	// The work folder is where projects live; without one the clone lands in
	// the open project, as before.
	const root = settings.workBase.trim() || ui.workspacePath;
	if (!root) {
		ui.setStatus(t('github.noWorkspace'));
		return;
	}
	const url = viaSsh && repo.ssh_url !== '' ? repo.ssh_url : repo.clone_url;
	const activity = `clone:${repo.full_name}`;
	cloningName = repo.full_name;
	error = null;
	// A clone can take minutes: the status bar says that it is running.
	ui.setActivity(activity, t('github.cloningRepo').replace('{name}', repo.name));
	try {
		await gitClone(baseUrl, url, joinPath(root, repo.name));
		ui.setStatus(t('github.cloned').replace('{name}', repo.name), 'ok');
		if (repos) void findLocal(repos);
	} catch (err) {
		error = String(err);
	} finally {
		cloningName = null;
		ui.setActivity(activity, null);
	}
}

async function createRepo(): Promise<void> {
	const name = newRepoName.trim();
	if (name === '' || creatingRepo) {
		return;
	}
	creatingRepo = true;
	error = null;
	try {
		await githubRepoCreate(baseUrl, name, newRepoPrivate);
		newRepoName = '';
		newRepoPrivate = true;
		showNew = false;
		ui.setStatus(t('github.created').replace('{name}', name), 'ok');
		await refresh();
	} catch (err) {
		// The API refuses with an object ({code, message}), not a string.
		error = asGithubFailure(err).message;
	} finally {
		creatingRepo = false;
	}
}

onMount(() => {
	login = readStoredLogin();
	void refresh();
});
</script>

<svelte:window
	onclick={closeMenus}
	oncontextmenu={closeMenus}
	onkeydown={(e) => {
		if (e.key === 'Escape') closeMenus();
	}}
/>

{#snippet row(repo: GithubRepo)}
	{@const path = localPath(repo)}
	{@const cloning = cloningName === repo.full_name}
	<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
	<li
		class:active={cloning || rowMenu?.repo.full_name === repo.full_name}
		oncontextmenu={(e) => openRowMenu(e, repo)}
	>
		<span class="repo-name" title={path ?? repo.full_name}>{repo.name}</span>
		{#if repo.private}
			<svg class="lock" viewBox="0 0 24 24" role="img" aria-label={t('github.private')}>
				<rect x="5" y="11" width="14" height="9" rx="2" />
				<path d="M8 11V8a4 4 0 0 1 8 0v3" />
			</svg>
		{/if}
		<span class="age">{ageLabel(repo.pushed_at ?? repo.updated_at)}</span>
		{#if path !== undefined}
			<button class="act" onclick={() => void ui.openWorkspace(path)}>{t('github.open')}</button>
		{:else}
			<button
				class="act"
				disabled={cloningName !== null || repo.clone_url === ''}
				onclick={() => void clone(repo)}
				>{cloning ? t('github.cloning') : t('github.clone')}</button
			>
		{/if}
	</li>
{/snippet}

<div class="gh">
	<header class="gh-head">
		<span class="gh-title">{t('github.title')}</span>
		{#if status?.token_present}
			<button
				title={t('github.newRepo')}
				aria-label={t('github.newRepo')}
				aria-expanded={showNew}
				onclick={() => void toggleNew()}><Icon name="plus" size={15} /></button
			>
		{/if}
		<button
			title={t('github.refresh')}
			aria-label={t('github.refresh')}
			onclick={() => void refresh()}><Icon name="refresh" size={15} /></button
		>
		{#if status?.token_present}
			<button
				title={t('chat.more')}
				aria-label={t('chat.more')}
				aria-expanded={showMenu}
				onclick={(e) => {
					e.stopPropagation();
					rowMenu = null;
					showMenu = !showMenu;
				}}>⋯</button
			>
		{/if}
		{#if showMenu}
			<div class="menu account">
				<span class="who">{t('github.connectedAs').replace('{login}', login ?? '—')}</span>
				<button disabled={busy} onclick={() => void disconnect()}>{t('github.disconnect')}</button>
			</div>
		{/if}
	</header>

	{#if status && !status.token_present}
	<section class="card">
			<p class="hint">{t('github.connectHint')}</p>
			<label class="field">
				<span>{t('github.patLabel')}</span>
				<input
					type="password"
					bind:value={tokenInput}
					autocomplete="off"
					spellcheck={false}
					onkeydown={(e) => {
						if (e.key === 'Enter' && !busy) void connect();
					}}
				/>
			</label>
			<div class="row">
				<button
					class="primary"
					disabled={busy || !tokenInput.trim()}
					onclick={() => void connect()}
				>
					{busy ? t('github.working') : t('github.connect')}
				</button>
				{#if status.gh_present}
					<button disabled={busy} onclick={() => void importFromGh()} title={t('github.importGhHint')}>
						{t('github.importGh')}
					</button>
				{/if}
			</div>
	</section>
	{/if}
	{#if error}
		<p class="error">{error}</p>
	{/if}

	{#if status?.token_present}
		{#if showNew}
			<form
				class="new"
				onsubmit={(e) => {
					e.preventDefault();
					void createRepo();
				}}
			>
				<input
					type="text"
					placeholder={t('github.repoNamePlaceholder')}
					aria-label={t('github.repoNamePlaceholder')}
					bind:this={newNameEl}
					bind:value={newRepoName}
					disabled={creatingRepo}
					spellcheck={false}
				/>
				<div class="new-row">
					<label>
						<input type="checkbox" bind:checked={newRepoPrivate} disabled={creatingRepo} />
						{t('github.private')}
					</label>
					<button type="submit" class="primary" disabled={creatingRepo || newRepoName.trim() === ''}>
						{creatingRepo ? t('github.creating') : t('github.create')}
					</button>
				</div>
			</form>
		{/if}
		<input
			class="search"
			type="search"
			placeholder={t('github.search')}
			aria-label={t('github.search')}
			bind:value={search}
			spellcheck={false}
		/>
		<div class="list">
			{#if loading && !repos}
				<p class="hint">{t('github.loading')}</p>
			{:else if repos && repos.length > 0}
				{#each groups as group (group.title)}
					{#if group.list.length > 0}
						<h3>{group.title}</h3>
						<ul>
							{#each group.list as repo (repo.full_name)}
								{@render row(repo)}
							{/each}
						</ul>
					{/if}
				{/each}
				{#if matches.length === 0}
					<p class="hint">{t('github.noMatch')}</p>
				{/if}
			{:else if !error}
				<p class="hint">{t('github.noRepos')}</p>
			{/if}
		</div>
	{/if}
</div>

{#if rowMenu}
	{@const repo = rowMenu.repo}
	<div class="menu" style:position="fixed" style:left="{rowMenu.x}px" style:top="{rowMenu.y}px">
		{#if localPath(repo) === undefined}
			<button
				disabled={cloningName !== null || repo.clone_url === ''}
				onclick={() => void clone(repo)}>{t('github.clone')}</button
			>
			{#if repo.ssh_url !== ''}
				<button
					title={t('github.cloneSshHint')}
					disabled={cloningName !== null}
					onclick={() => void clone(repo, true)}>{t('github.cloneSsh')}</button
				>
			{/if}
		{/if}
		<button onclick={() => openOnWeb(repo)}>{t('github.openWeb')}</button>
	</div>
{/if}

<style>
	.gh {
		display: flex;
		flex-direction: column;
		height: 100%;
		padding: 10px 10px 0;
		font-size: 13px;
	}
	.gh-head {
		position: relative;
		display: flex;
		align-items: center;
		gap: 2px;
		margin: 0 0 8px 8px;
	}
	.gh-title {
		flex: 1;
		font-weight: 600;
	}
	.gh-head > button {
		display: grid;
		place-items: center;
		width: 28px;
		padding: 0;
		border: none;
		background: transparent;
		color: var(--fg-muted);
	}
	.gh-head > button:hover {
		background: var(--bg-hover);
		color: var(--fg);
	}
	.card,
	.new {
		display: flex;
		flex-direction: column;
		gap: 8px;
		margin-bottom: 8px;
		padding: 10px;
		border: 1px solid var(--border);
		border-radius: 10px;
		background: var(--bg-main);
	}
	.new-row,
	.new-row label {
		display: flex;
		align-items: center;
		gap: 6px;
	}
	.new-row {
		justify-content: space-between;
	}
	.primary {
		border-color: var(--accent);
		background: var(--accent);
		color: #fff;
	}
	.field {
		display: flex;
		flex-direction: column;
		gap: 4px;
		color: var(--fg-muted);
	}
	.row {
		display: flex;
		gap: 6px;
	}
	.hint {
		margin: 0;
		color: var(--fg-muted);
	}
	.error {
		margin: 0 0 8px;
		color: var(--fg-error);
		overflow-wrap: anywhere;
	}
	.search {
		flex: none;
		width: 100%;
		height: 32px;
		padding: 0 10px;
		border-radius: 8px;
	}
	.list {
		flex: 1;
		min-height: 0;
		padding-bottom: 10px;
		overflow-y: auto;
	}
	.list .hint {
		padding: 10px 8px;
	}
	.list h3 {
		margin: 12px 8px 4px;
		font-size: 12px;
		font-weight: 400;
		color: var(--fg-muted);
	}
	.list ul {
		margin: 0;
		padding: 0;
		list-style: none;
	}
	.list li {
		display: flex;
		align-items: center;
		gap: 6px;
		height: 32px;
		padding: 0 8px;
		border-radius: 8px;
	}
	.list li:hover,
	.list li:focus-within,
	.list li.active {
		background: var(--bg-hover);
	}
	.repo-name {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.lock {
		flex: none;
		width: 13px;
		height: 13px;
		fill: none;
		stroke: var(--fg-muted);
		stroke-width: 1.8;
		stroke-linecap: round;
		stroke-linejoin: round;
	}
	.age {
		margin-left: auto;
		font-size: 12px;
		color: var(--fg-muted);
		white-space: nowrap;
	}
	/* The button takes the age's place; invisible, it stays reachable by Tab. */
	.act {
		flex: none;
		height: 24px;
		padding: 0 10px;
		font-size: 12px;
		background: var(--bg-main);
	}
	li:not(:hover, :focus-within, .active) .act {
		position: absolute;
		opacity: 0;
		pointer-events: none;
	}
	li:hover .age,
	li:focus-within .age,
	li.active .age {
		visibility: hidden;
		width: 0;
	}
	.menu {
		z-index: 40;
		display: flex;
		flex-direction: column;
		min-width: 180px;
		padding: 5px;
		border: 1px solid var(--border);
		border-radius: 10px;
		background: var(--bg-main);
		box-shadow: 0 8px 24px rgba(0, 0, 0, 0.16);
		font-size: 13px;
	}
	.menu.account {
		position: absolute;
		top: 32px;
		right: 0;
	}
	.menu button {
		border: none;
		background: transparent;
		font-size: 13px;
		text-align: left;
	}
	.menu button:hover {
		background: var(--bg-hover);
	}
	.who {
		padding: 6px 10px;
		color: var(--fg-muted);
	}
</style>
