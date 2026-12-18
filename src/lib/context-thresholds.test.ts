import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

/** The compaction threshold coupling spans two languages and cannot share a
 *  constant: the frontend trigger/pause ratios in chat.svelte.ts and the
 *  backend pause per-mille in runner.rs. The ordering trigger < pause is what
 *  keeps the pause→compact→resume path from livelocking (the pause must never
 *  fire on a turn the frontend trigger considers safe); if a one-sided edit
 *  inverts the ordering or drifts the mirror, the cycle guard in
 *  autoResumeAfterCompact allows resumes the backend keeps pausing — forever.
 *  These source-scanning tests fail loudly on exactly that edit. */

const chatStore = readFileSync('src/lib/stores/chat.svelte.ts', 'utf8');
const runner = readFileSync('src-tauri/src/commands/runner.rs', 'utf8');

/** Reads a numeric constant from a source file's `const NAME ... = VALUE;`
 *  declaration (tolerates a Rust type annotation between name and `=`).
 *  Anchored at line start and stopped at the line end: a doc comment that
 *  mentions the constant (an example, a renamed-constant note) ahead of the
 *  real declaration must never capture a stray value — two wrong values
 *  comparing "consistent" would silently pass the ordering guard below. */
function constNumber(source: string, name: string): number {
	const m = source.match(
		new RegExp(`^[ \\t]*const ${name}[^=\\n]*=\\s*([0-9][0-9_]*(?:\\.[0-9_]+)?)`, 'm')
	);
	assert.ok(m, `${name} declaration not found`);
	return Number(m[1].replace(/_/g, ''));
}

test('compaction trigger stays below the frontend pause ratio', () => {
	const trigger = constNumber(chatStore, 'COMPACT_TRIGGER_RATIO');
	const pause = constNumber(chatStore, 'CONTEXT_PAUSE_RATIO');
	assert.ok(
		trigger < pause,
		`COMPACT_TRIGGER_RATIO (${trigger}) must stay below CONTEXT_PAUSE_RATIO (${pause})`
	);
});

test('frontend pause ratio mirrors the backend CONTEXT_PAUSE_PER_MILLE', () => {
	const pause = constNumber(chatStore, 'CONTEXT_PAUSE_RATIO');
	const perMille = constNumber(runner, 'CONTEXT_PAUSE_PER_MILLE');
	assert.equal(Math.round(pause * 1000), perMille);
});

test('compaction budget arithmetic keeps summary + tail under the trigger', () => {
	const keep = constNumber(chatStore, 'COMPACT_KEEP_RATIO');
	const summary = constNumber(chatStore, 'COMPACT_SUMMARY_MAX_RATIO');
	const trigger = constNumber(chatStore, 'COMPACT_TRIGGER_RATIO');
	assert.ok(
		summary + keep < trigger,
		`summary cap (${summary}) + keep ratio (${keep}) must stay under the trigger (${trigger})`
	);
});

test('the re-fire margin does not hold compaction above the pause ratio', () => {
	// The 2026-12-16 report: a send at 87% context skipped compaction because
	// the 10% margin still held, and resumed into an over-100% turn. Above the
	// pause ratio the margin must step aside; the cycle stop (an anchor already
	// at the pause ratio) keeps later sends from paying a summary turn each.
	assert.match(chatStore, /est >= w \* CONTEXT_PAUSE_RATIO/);
	assert.match(chatStore, /last == null \|\| last < w \* CONTEXT_PAUSE_RATIO/);
});

test('a failed pause-resume continues below the pause level instead of ending', () => {
	// The 2026-12-18 report: a turn paused at 85% on its in-memory tool
	// traffic ended silently — the compact pre-check saw the persisted
	// history (tool rounds are never messages) fit the keep budget and the
	// failed outcome flushed the queue and returned, so no resume ever ran.
	// A failed compaction with a fresh estimate below the pause level must
	// resume WITHOUT compaction; the flush-and-stop path stays only for a
	// still-near-limit estimate (the livelock guard).
	assert.match(chatStore, /safeToResumeWithoutCompact\(\s*\n?\s*this\.estimateTokensOf\(conv\),/);
	assert.doesNotMatch(chatStore, /outcome !== 'success'/);
	assert.match(chatStore, /this\.error = errBeforeCompact;/);
});
