<script lang="ts">
/**
 * GitHub sidebar view (Phase 2b): the connect card (pasted PAT or one-click
 * `gh` import), the connected state, and the repository list with a
 * one-click clone into the open workspace. Registered as module
 * `core.github`.
 *
 * The token never reaches this side: IPC returns presence booleans and the
 * verified login only, so nothing here can leak it.
 */
import { onMount } from 'svelte';
import {
	githubAuthStatus,
	githubSaveToken,
	githubDisconnect,
	githubListRepos,
	ghImportToken,
	gitClone,
	githubRepoCreate,
	type GithubAuthStatus,
	type GithubRepo,
	type GithubUser
} from '../ipc';
import { settings } from '../stores/settings.svelte';
import { ui } from '../stores/ui.svelte';
import { t } from '../i18n';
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
/** Repo name while its clone runs; null when nothing is cloning. */
let cloningName = $state<string | null>(null);
let error = $state<string | null>(null);
/** New-repo form: name, visibility and the create-in-flight flag. */
let newRepoName = $state('');
let newRepoPrivate = $state(false);
let creatingRepo = $state(false);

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
	const root = ui.workspacePath;
	if (!root) {
		ui.setStatus(t('github.noWorkspace'));
		return;
	}
	const url = viaSsh && repo.ssh_url !== '' ? repo.ssh_url : repo.clone_url;
	cloningName = repo.name;
	error = null;
	try {
		await gitClone(baseUrl, url, `${root}/${repo.name}`);
		ui.setStatus(t('github.cloned').replace('{name}', repo.name));
	} catch (err) {
		error = String(err);
	} finally {
		cloningName = null;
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
		newRepoPrivate = false;
		ui.setStatus(t('github.created').replace('{name}', name));
		await refresh();
	} catch (err) {
		error = String(err);
	} finally {
		creatingRepo = false;
	}
}

onMount(() => {
	login = readStoredLogin();
	void refresh();
});
</script>

<div class="gh">
	<header class="gh-head">
		<span class="gh-title"><Icon name="git" size={14} /> {t('github.title')}</span>
		<button title={t('git.refresh')} onclick={() => void refresh()}>
			<Icon name="refresh" size={13} />
		</button>
	</header>

	<section class="card">
		{#if status && !status.token_present}
			<p class="hint">{t('github.connectHint')}</p>
			<label class="field">
				<span>{t('github.patLabel')}</span>
				<input
					type="password"
					bind:value={tokenInput}
					autocomplete="off"
					spellcheck={false}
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
		{:else if status}
			<p class="hint">{t('github.connectedAs').replace('{login}', login ?? '—')}</p>
			<div class="row">
				<button disabled={busy} onclick={() => void disconnect()}>
					{t('github.disconnect')}
				</button>
			</div>
		{/if}
		{#if error}
			<p class="error">{error}</p>
		{/if}
	</section>

	{#if status?.token_present}
		<section class="repos">
			<span class="gh-sub">{t('github.reposTitle')}</span>
			<div class="row">
				<input
					class="new-repo-name"
					type="text"
					placeholder={t('github.repoNamePlaceholder')}
					bind:value={newRepoName}
					disabled={creatingRepo}
					spellcheck={false}
				/>
				<label class="inline">
					<input type="checkbox" bind:checked={newRepoPrivate} disabled={creatingRepo} />
					{t('github.private')}
				</label>
				<button
					disabled={creatingRepo || newRepoName.trim() === ''}
					onclick={() => void createRepo()}
				>
					{creatingRepo ? t('github.creating') : t('github.create')}
				</button>
			</div>
			{#if loading}
				<p class="hint">{t('github.loading')}</p>
			{:else if repos && repos.length > 0}
				<ul>
					{#each repos as repo (repo.full_name)}
						<li>
							<div class="repo-line">
								<span class="repo-name" title={repo.full_name}>{repo.name}</span>
								{#if repo.private}
									<span class="badge">{t('github.private')}</span>
								{/if}
							</div>
							<div class="repo-line sub">
								<span>{repo.default_branch ?? '?'}</span>
								{#if repo.ssh_url !== ''}
									<button
										title={t('github.cloneSshHint')}
										disabled={cloningName !== null}
										onclick={() => void clone(repo, true)}
									>
										{cloningName === repo.name ? t('github.cloning') : t('github.cloneSsh')}
									</button>
								{/if}
								<button
									disabled={cloningName !== null || repo.clone_url === ''}
									onclick={() => void clone(repo)}
								>
									{cloningName === repo.name ? t('github.cloning') : t('github.clone')}
								</button>
							</div>
						</li>
					{/each}
				</ul>
			{:else}
				<p class="hint">{t('github.noRepos')}</p>
			{/if}
		</section>
	{/if}
</div>

<style>
	.gh {
		display: flex;
		flex-direction: column;
		gap: 10px;
		padding: 10px;
		font-size: 12px;
		/* The sidebar container clips (overflow: hidden); a long repo list
		   must scroll inside the pane, not vanish at the viewport edge. */
		height: 100%;
		overflow-y: auto;
	}
	.gh-head {
		display: flex;
		align-items: center;
		justify-content: space-between;
	}
	.gh-head button {
		padding: 0 6px;
	}
	.gh-title {
		display: flex;
		align-items: center;
		gap: 6px;
		font-weight: 600;
	}
	.gh-sub {
		color: var(--fg-muted);
		font-size: 11px;
	}
	.card {
		display: flex;
		flex-direction: column;
		gap: 8px;
		border: 1px solid var(--border);
		border-radius: 8px;
		padding: 8px;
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
		color: var(--fg-muted);
		margin: 0;
	}
	.error {
		color: var(--fg-error);
		margin: 0;
		overflow-wrap: anywhere;
	}
	.repos {
		display: flex;
		flex-direction: column;
		gap: 6px;
	}
	.repos ul {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 10px;
	}
	.new-repo-name {
		flex: 1;
		min-width: 0;
	}
	.repos label.inline {
		display: flex;
		align-items: center;
		gap: 4px;
		font-size: 11px;
		color: var(--fg-muted);
	}
	.repo-line {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 6px;
	}
	.repo-line.sub {
		color: var(--fg-muted);
		font-size: 11px;
	}
	.repo-line.sub button {
		height: 20px;
		padding: 0 8px;
		font-size: 11px;
	}
	.repo-name {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.badge {
		border: 1px solid var(--border);
		border-radius: 999px;
		padding: 0 6px;
		font-size: 10px;
		color: var(--fg-muted);
		white-space: nowrap;
	}
</style>