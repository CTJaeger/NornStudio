/**
 * Fixtures for the backup helpers.
 * Run with `npm test` (node --test, native TS stripping).
 */
import test from 'node:test';
import assert from 'node:assert/strict';
import { freshChats, missingSettings, settingsForBackup } from './backup.ts';

test('a backup holds the known settings that exist, nothing else', () => {
	const store: Record<string, string> = {
		'ai-studio.settings': '{"theme":"dark"}',
		'ai-studio.chat.newChatPrefs': '{"commandAuto":true}',
		'norn.recentFolders': '[]'
	};
	assert.deepEqual(JSON.parse(settingsForBackup((k) => store[k] ?? null)), {
		'ai-studio.settings': '{"theme":"dark"}'
	});
});

test('only settings this computer lacks are taken over', () => {
	const raw = JSON.stringify({
		'ai-studio.settings': 'A',
		'ai-studio.rules': 'B',
		'ai-studio.chat.newChatPrefs': 'C',
		'ai-studio.providers': 7
	});
	assert.deepEqual(
		missingSettings(raw, (k) => k === 'ai-studio.settings'),
		[['ai-studio.rules', 'B']]
	);
});

test('a settings document that is none gives nothing', () => {
	assert.deepEqual(missingSettings(null, () => false), []);
	assert.deepEqual(missingSettings('not json', () => false), []);
	assert.deepEqual(missingSettings('[1,2]', () => false), []);
});

test('chats the history holds stay out, a chat comes once', () => {
	const fresh = freshChats(['a'], [{ id: 'a' }, { id: 'b' }, { id: 'b' }, { id: 'c' }]);
	assert.deepEqual(
		fresh.map((c) => c.id),
		['b', 'c']
	);
});

test('a chat from a backup asks again before writes and commands', () => {
	const [chat] = freshChats([], [{ id: 'a', title: 'T', autoApprove: true, commandAuto: true }]);
	assert.deepEqual(chat, { id: 'a', title: 'T' });
});
