/**
 * Switching between chat sessions across projects, and deleting them: shared
 * by the sessions tree, the projects page and the Ctrl+Tab shortcut.
 */
import { t } from './i18n';
import { checkpointDelete, memoryDelete } from './ipc';
import { chat, type Conversation } from './stores/chat.svelte';
import { ui } from './stores/ui.svelte';
import { workspaces } from './stores/workspaces.svelte';

/** Visited chats, latest first; only the last two matter for switching back. */
let visited: string[] = [];
/** While a switch runs, the project's restore passes through other chats. */
let switching = false;

export function noteVisit(id: string | null): void {
	if (switching || id === null || visited[0] === id) return;
	visited = [id, ...visited.filter((v) => v !== id)].slice(0, 20);
}

/** Opens a project folder; false when the user cancelled the switch (unsaved
 *  editor tabs). */
export async function ensureProject(path: string): Promise<boolean> {
	if (ui.workspacePath !== path) await ui.openWorkspace(path);
	if (ui.workspacePath !== path) return false;
	// Run the project's own chat restore now: left to the effect it would
	// land after ours and switch the chat away again.
	chat.applyProjectConversation();
	return true;
}

/** Shows a chat, opening its project first. */
export async function openSession(conv: Conversation): Promise<void> {
	if (switching) return;
	switching = true;
	try {
		if (conv.workspace !== undefined) {
			// The project's restore then lands on this chat right away.
			if (ui.workspacePath !== conv.workspace) {
				workspaces.noteActiveConversation(conv.workspace, conv.id);
			}
			if (!(await ensureProject(conv.workspace))) return;
		}
		chat.openChatTab(conv.id);
		ui.mainView = 'core.chat';
	} finally {
		switching = false;
		noteVisit(chat.activeId);
	}
}

/** Back to the chat visited before this one. */
export function switchBack(): void {
	const conv = visited
		.filter((id) => id !== chat.activeId)
		.map((id) => chat.conversations.find((c) => c.id === id))
		.find((c) => c !== undefined);
	if (conv) void openSession(conv);
}

/** Deletes a conversation record — every delete button ends here — and offers
 *  the cleanup of what it leaves behind (memory doc, checkpoints) so no
 *  orphaned state survives silently, and none is removed unasked. */
export async function deleteChat(conv: Conversation): Promise<void> {
	const name = conv.title || t('chat.newChat');
	if (!window.confirm(t('projects.chatDeleteConfirm').replace('{name}', name))) return;
	const artifacts = await chat.artifactsOf(conv.id);
	let cleanup = false;
	let cleanupFailed = false;
	if (artifacts.memory && artifacts.checkpoints.length > 0) {
		cleanup = window.confirm(
			t('projects.chatDeleteCleanupBoth').replace('{n}', String(artifacts.checkpoints.length))
		);
	} else if (artifacts.memory) {
		cleanup = window.confirm(t('projects.chatDeleteCleanupMemory'));
	} else if (artifacts.checkpoints.length > 0) {
		cleanup = window.confirm(
			t('projects.chatDeleteCleanupCheckpoints').replace('{n}', String(artifacts.checkpoints.length))
		);
	}
	if (cleanup) {
		if (artifacts.memory) {
			const err = await memoryDelete(conv.id).then(
				() => null,
				(e: unknown) => String(e)
			);
			if (err !== null) {
				cleanupFailed = true;
				ui.setStatus(err);
			}
		}
		for (const cp of artifacts.checkpoints) {
			const err = await checkpointDelete(conv.id, cp.id).then(
				() => null,
				(e: unknown) => String(e)
			);
			if (err !== null) {
				cleanupFailed = true;
				ui.setStatus(err);
			}
		}
		// Cleanup was asked for but failed: keep the record so the cleanup can
		// be offered again — deleting now would orphan what the user accepted
		// removing, with no further door to it.
		if (cleanupFailed) return;
	}
	const wasActive = chat.activeId === conv.id;
	chat.deleteConversation(conv.id);
	// The store falls back to any chat; with a project open it has to be one
	// of the project's own.
	const path = ui.workspacePath;
	if (!wasActive || path === null || chat.active?.workspace === path) return;
	const provider = chat.activeProvider ?? chat.providers[0];
	const next =
		chat.conversations.find((c) => c.workspace === path)?.id ??
		(provider && chat.newConversation(provider));
	if (next) chat.openChatTab(next);
}
