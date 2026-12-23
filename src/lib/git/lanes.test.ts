/**
 * Fixtures for the lane layout (ROADMAP 2d): the linear history and the
 * branch+merge shapes the graph view must draw correctly. Run with
 * `npm test` (node --test, native TS stripping — no test framework dep).
 */
import test from 'node:test';
import assert from 'node:assert/strict';
import { computeLanes, edgesInWindow } from './lanes.ts';

test('linear history stays in one lane', () => {
	const layout = computeLanes([
		{ oid: 'c3', parents: ['c2'] },
		{ oid: 'c2', parents: ['c1'] },
		{ oid: 'c1', parents: [] }
	]);
	assert.deepEqual(
		layout.rows.map((r) => r.lane),
		[0, 0, 0]
	);
	assert.equal(layout.laneCount, 1);
	assert.deepEqual(layout.edges, [
		{ from: 0, fromLane: 0, to: 1, toLane: 0 },
		{ from: 1, fromLane: 0, to: 2, toLane: 0 }
	]);
});

test('a merge opens a side lane and both parents connect', () => {
	// main: m2 ← m1(root); feature: f1 ← m1; merge MM ← [m2, f1].
	const layout = computeLanes([
		{ oid: 'MM', parents: ['m2', 'f1'] },
		{ oid: 'm2', parents: ['m1'] },
		{ oid: 'f1', parents: ['m1'] },
		{ oid: 'm1', parents: [] }
	]);
	assert.deepEqual(
		layout.rows.map((r) => r.lane),
		[0, 0, 1, 0]
	);
	assert.equal(layout.laneCount, 2);
	assert.deepEqual(layout.edges, [
		{ from: 0, fromLane: 0, to: 1, toLane: 0 },
		{ from: 0, fromLane: 0, to: 2, toLane: 1 },
		{ from: 1, fromLane: 0, to: 3, toLane: 0 },
		{ from: 2, fromLane: 1, to: 3, toLane: 0 }
	]);
});

test('ended lanes go quiet and get reused', () => {
	// After the merge, feature's lane ends at m1; the unrelated tip x1 opens
	// the first free lane again (lane 0 here — root ended on it, lane 1 ended
	// earlier but lane 0 comes first).
	const layout = computeLanes([
		{ oid: 'MM', parents: ['m2', 'f1'] },
		{ oid: 'm2', parents: ['m1'] },
		{ oid: 'f1', parents: ['m1'] },
		{ oid: 'm1', parents: ['root'] },
		{ oid: 'root', parents: [] },
		{ oid: 'x1', parents: ['root'] }
	]);
	assert.deepEqual(
		layout.rows.map((r) => r.lane),
		[0, 0, 1, 0, 0, 0]
	);
	// m1 rejoins from both lanes; x1 connects straight down into root's lane.
	assert.deepEqual(layout.edges, [
		{ from: 0, fromLane: 0, to: 1, toLane: 0 },
		{ from: 0, fromLane: 0, to: 2, toLane: 1 },
		{ from: 1, fromLane: 0, to: 3, toLane: 0 },
		{ from: 2, fromLane: 1, to: 3, toLane: 0 },
		{ from: 3, fromLane: 0, to: 4, toLane: 0 },
		{ from: 5, fromLane: 0, to: 4, toLane: 0 }
	]);
	assert.equal(layout.laneCount, 2);
});

test('parents beyond the loaded page draw no edge', () => {
	const layout = computeLanes([
		{ oid: 'c2', parents: ['c1'] },
		{ oid: 'c3', parents: ['c2', 'ghost'] }
	]);
	// c2 is first here (a page boundary puts it above), ghost never loads.
	assert.equal(layout.edges.length, 1);
	assert.deepEqual(layout.edges[0], { from: 1, fromLane: 1, to: 0, toLane: 0 });
});

test('empty history yields an empty layout', () => {
	const layout = computeLanes([]);
	assert.deepEqual(layout.rows, []);
	assert.deepEqual(layout.edges, []);
	assert.equal(layout.laneCount, 1);
});
test('an edge crossing the window is drawn although both ends lie outside', () => {
	const edges = [
		{ from: 10, fromLane: 1, to: 300, toLane: 0 },
		{ from: 5, fromLane: 0, to: 6, toLane: 0 },
		{ from: 400, fromLane: 0, to: 401, toLane: 0 },
		{ from: 120, fromLane: 0, to: 121, toLane: 0 },
		// Upward edge: the same overlap rule, whichever end is on top.
		{ from: 300, fromLane: 2, to: 90, toLane: 0 }
	];
	assert.deepEqual(
		edgesInWindow(edges, 100, 150).map((e) => `${e.from}-${e.to}`),
		['10-300', '120-121', '300-90']
	);
});
