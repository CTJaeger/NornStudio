/**
 * Fixtures for the step list a finished turn keeps.
 * Run with `npm test` (node --test, native TS stripping).
 */
import test from 'node:test';
import assert from 'node:assert/strict';
import { settledPlan, type PlanStep } from './plan.ts';

const live: PlanStep[] = [
	{ text: 'Read the models', state: 'done' },
	{ text: 'Check for updates', state: 'running' },
	{ text: 'Sum up', state: 'pending' }
];

test('a turn that ended by itself closes the running step', () => {
	assert.deepEqual(
		settledPlan(live, true)?.map((s) => s.state),
		['done', 'done', 'pending']
	);
});

test('a failed or stopped turn leaves the running step open', () => {
	assert.deepEqual(
		settledPlan(live, false)?.map((s) => s.state),
		['done', 'pending', 'pending']
	);
});

test('the live list itself is not changed', () => {
	settledPlan(live, true);
	assert.equal(live[1].state, 'running');
});

test('no list stays no list', () => {
	assert.equal(settledPlan(undefined, true), undefined);
	assert.equal(settledPlan([], true), undefined);
});
