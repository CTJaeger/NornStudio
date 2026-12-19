import { test } from 'node:test';
import assert from 'node:assert/strict';
import { workDuration, workKind, workStats } from './workstats.ts';

test('calls fall into what they do', () => {
	assert.equal(workKind('edit_file'), 'files');
	assert.equal(workKind('run_command'), 'commands');
	assert.equal(workKind('web_fetch'), 'research');
	assert.equal(workKind('search'), 'reading');
	assert.equal(workKind('preview_look'), 'preview');
	assert.equal(workKind('generate_image'), 'other');
});

test('a measured turn splits into calls, waiting and thinking', () => {
	const stats = workStats([
		{ role: 'user' },
		{
			role: 'assistant',
			workMs: 100_000,
			tools: [
				{ name: 'write_file', ok: true, genMs: 30_000, runMs: 1_000 },
				{ name: 'run_command', ok: false, genMs: 2_000, runMs: 7_000, waitMs: 20_000 },
				{ name: 'run_command', ok: false, unrun: true, genMs: 5_000 }
			]
		}
	]);
	assert.equal(stats.measuredTurns, 1);
	assert.equal(stats.totalMs, 100_000);
	assert.equal(stats.kinds.files.ms, 31_000);
	assert.deepEqual(stats.kinds.commands, { ms: 9_000, calls: 1, failed: 1 });
	assert.equal(stats.waitMs, 20_000);
	assert.equal(stats.thinkMs, 40_000);
});

test('older turns count their calls but add no time', () => {
	const stats = workStats([
		{ role: 'assistant', tools: [{ name: 'web_search', ok: true, genMs: 9_000 }] },
		{ role: 'assistant', workMs: 5_000, tools: [] }
	]);
	assert.equal(stats.kinds.research.calls, 1);
	assert.equal(stats.kinds.research.ms, 0);
	assert.equal(stats.totalMs, 5_000);
	assert.equal(stats.thinkMs, 5_000);
});

test('thinking never goes below zero', () => {
	const stats = workStats([
		{ role: 'assistant', workMs: 1_000, tools: [{ name: 'read_file', genMs: 3_000 }] }
	]);
	assert.equal(stats.thinkMs, 0);
});

test('durations read like a clock', () => {
	assert.equal(workDuration(45_000), '45 s');
	assert.equal(workDuration(12 * 60_000), '12 min');
	assert.equal(workDuration(65 * 60_000), '1 h 05 min');
});
