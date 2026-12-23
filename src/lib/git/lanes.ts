/**
 * Commit-graph lane layout — the pure half of the graph view.
 *
 * Input is history in display order (newest first, topological) with each
 * commit's parent oids; output is the lane every row draws in plus the
 * child→parent edges the SVG overlay connects. No DOM, no store: the view
 * only renders what this returns, and the fixtures in lanes.test.ts pin the
 * linear and branch+merge shapes.
 *
 * The model: a lane "expects" one oid — the commit that must appear in it
 * next. A commit consumes the lane expecting it (opening a new one when
 * none does), then hands its first parent that lane and any merged-in
 * parents a fresh lane, so a straight line stays straight and a merge opens
 * a side lane that later rows can rejoin.
 */

export interface LaneCommit {
	oid: string;
	parents: string[];
}

export interface LaneRow {
	/** Lane index this commit's bubble sits in. */
	lane: number;
}

/** One drawn curve: the child row's lane continues into the parent row's. */
export interface LaneEdge {
	from: number;
	fromLane: number;
	to: number;
	toLane: number;
}

export interface LaneLayout {
	rows: LaneRow[];
	edges: LaneEdge[];
	/** Highest lane in use + 1 — the SVG overlay's column count. */
	laneCount: number;
}

export function computeLanes(commits: LaneCommit[]): LaneLayout {
	const rows: number[] = [];
	const edges: LaneEdge[] = [];
	/** Lane → the oid it expects next; undefined means the lane is free. */
	const expect: (string | undefined)[] = [];
	/** oid → the row and lane it rendered in, for resolving edges after the
	 *  pass (a parent always sits below its child in topological order). */
	const rowOf = new Map<string, number>();
	const laneOf = new Map<string, number>();

	const freeLane = (): number => {
		const slot = expect.indexOf(undefined);
		if (slot !== -1) return slot;
		expect.push(undefined);
		return expect.length - 1;
	};

	commits.forEach((commit, i) => {
		// Consume the lane that was waiting for this commit, or open one.
		let lane = expect.indexOf(commit.oid);
		if (lane === -1) lane = freeLane();
		expect[lane] = undefined;
		rows.push(lane);
		rowOf.set(commit.oid, i);
		laneOf.set(commit.oid, lane);

		commit.parents.forEach((parent, k) => {
			// A parent another commit already scheduled keeps its lane —
			// that is what makes criss-cross merges rejoin instead of fork.
			if (expect.includes(parent)) return;
			if (k === 0) {
				expect[lane] = parent;
			} else {
				expect[freeLane()] = parent;
			}
		});
	});

	// Topological order guarantees every parent renders below its child, so
	// edges resolve in a second pass; a parent past the loaded page simply
	// draws no edge (the next page brings it).
	commits.forEach((commit, i) => {
		for (const parent of commit.parents) {
			const to = rowOf.get(parent);
			if (to === undefined) continue;
			edges.push({ from: i, fromLane: rows[i], to, toLane: rows[to] });
		}
	});

	let laneCount = 0;
	for (const lane of rows) laneCount = Math.max(laneCount, lane + 1);
	for (const e of edges) {
		laneCount = Math.max(laneCount, e.fromLane + 1, e.toLane + 1);
	}

	return {
		rows: rows.map((lane) => ({ lane })),
		edges,
		laneCount: Math.max(1, laneCount)
	};
}

/** The edges a window of rows has to draw: every edge that overlaps
 *  `first..last`, not only those ending inside it — a long branch line
 *  crosses the window with both ends outside. */
export function edgesInWindow(edges: LaneEdge[], first: number, last: number): LaneEdge[] {
	return edges.filter(
		(e) => Math.min(e.from, e.to) <= last && Math.max(e.from, e.to) >= first
	);
}