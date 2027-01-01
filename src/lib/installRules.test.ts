/**
 * Fixtures for the install gate, the progress line and the failure words
 * (issue #117). Run with `npm test` (node --test, native TS stripping).
 */
import test from 'node:test';
import assert from 'node:assert/strict';
import { canInstall, errorKey, installBlockedBy, progressLabel } from './installRules.ts';

test('the install button runs only when nothing is in the way', () => {
	const free = { mode: 'installable' as const, runningCount: 0, dirtyTabs: false };
	assert.equal(canInstall(free), true);
	assert.equal(installBlockedBy(free), null);
	// An answer running, or a tab with edits: blocked, never warned.
	assert.equal(
		installBlockedBy({ ...free, runningCount: 1 }),
		'settings.updateWaitAnswer'
	);
	assert.equal(installBlockedBy({ ...free, dirtyTabs: true }), 'settings.updateWaitTabs');
	// A build that cannot install in place keeps the notice-only path.
	for (const mode of [null, 'notice_only' as const]) {
		assert.equal(canInstall({ ...free, mode }), false);
		assert.equal(installBlockedBy({ ...free, mode }), 'settings.updateNoticeOnly');
	}
	// Busy work wins over unsaved edits: the answer is named first.
	assert.equal(
		installBlockedBy({ ...free, runningCount: 2, dirtyTabs: true }),
		'settings.updateWaitAnswer'
	);
});

test('the progress line names megabytes, with or without a total', () => {
	const mb = 1024 * 1024;
	assert.equal(progressLabel({ received: 42.5 * mb, total: 96 * mb }), '42.5 / 96.0 MB');
	assert.equal(progressLabel({ received: mb, total: 0 }), '1.0 MB');
	assert.equal(progressLabel({ received: 0, total: 0 }), '0.0 MB');
});

test('every failure code has words, and cancelling is no failure', () => {
	for (const code of [
		'network',
		'signature',
		'no_info',
		'disk_full',
		'not_installable',
		'busy',
		'current',
		'write',
		'restart',
		'failed',
	]) {
		const key = errorKey(code);
		assert.ok(key && key.startsWith('settings.updateError'), `${code} -> ${key}`);
	}
	assert.equal(errorKey('cancelled'), null);
	// A code the backend does not know yet still says something.
	assert.equal(errorKey('brand-new-code'), 'settings.updateErrorFailed');
});