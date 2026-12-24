/** How long the model worked in one chat, and on what (user ask
 *  2026-12-19). Pure, so the counting is pinned by tests; the store stamps
 *  the raw times (turn length, per call: generating its arguments, running
 *  it, waiting for the user) and this folds them into the rail's rows.
 *  Kinds follow what a call does, never what it was for: the purpose
 *  (building, debugging, fixing) cannot be read from the calls. */

export type WorkKind = 'files' | 'commands' | 'research' | 'reading' | 'preview' | 'other';

export const WORK_KINDS: WorkKind[] = [
	'files',
	'commands',
	'research',
	'reading',
	'preview',
	'other'
];

export interface WorkTool {
	name: string;
	ok?: boolean;
	unrun?: boolean;
	genMs?: number;
	runMs?: number;
	waitMs?: number;
}

export interface WorkMsg {
	role: string;
	workMs?: number;
	tools?: WorkTool[];
}

export interface WorkRow {
	ms: number;
	calls: number;
	failed: number;
}

export interface WorkStats {
	/** Turns that carry a measured length; older turns only count calls. */
	measuredTurns: number;
	totalMs: number;
	/** The model thinking and answering: the turn time no call took. */
	thinkMs: number;
	/** Approval cards and questions the user had open. */
	waitMs: number;
	kinds: Record<WorkKind, WorkRow>;
}

export function workKind(name: string): WorkKind {
	switch (name) {
		case 'write_file':
		case 'edit_file':
		case 'save_attachment':
		case 'save_generated':
			return 'files';
		case 'run_command':
		case 'command_output':
		case 'stop_command':
			return 'commands';
		case 'web_search':
		case 'web_fetch':
			return 'research';
		case 'read_file':
		case 'list_dir':
		case 'search':
			return 'reading';
		case 'preview_open':
		case 'preview_look':
		case 'preview_act':
			return 'preview';
		default:
			return 'other';
	}
}

const ms = (v: number | undefined): number => (typeof v === 'number' && v > 0 ? v : 0);

export function workStats(messages: WorkMsg[]): WorkStats {
	const kinds = Object.fromEntries(
		WORK_KINDS.map((k) => [k, { ms: 0, calls: 0, failed: 0 }])
	) as Record<WorkKind, WorkRow>;
	let measuredTurns = 0;
	let totalMs = 0;
	let waitMs = 0;
	let toolMs = 0;
	for (const msg of messages) {
		if (msg.role !== 'assistant') continue;
		const measured = ms(msg.workMs) > 0;
		if (measured) {
			measuredTurns += 1;
			totalMs += ms(msg.workMs);
		}
		for (const tool of msg.tools ?? []) {
			if (tool.unrun) continue;
			const row = kinds[workKind(tool.name)];
			row.calls += 1;
			if (tool.ok === false) row.failed += 1;
			if (!measured) continue;
			const spent = ms(tool.genMs) + ms(tool.runMs);
			row.ms += spent;
			toolMs += spent;
			waitMs += ms(tool.waitMs);
		}
	}
	return {
		measuredTurns,
		totalMs,
		thinkMs: Math.max(0, totalMs - toolMs - waitMs),
		waitMs,
		kinds
	};
}

/** `1 h 05 min`, `12 min`, `45 s`. */
export function workDuration(value: number): string {
	const secs = Math.round(value / 1000);
	if (secs < 60) return `${secs} s`;
	const mins = Math.round(secs / 60);
	if (mins < 60) return `${mins} min`;
	return `${Math.floor(mins / 60)} h ${String(mins % 60).padStart(2, '0')} min`;
}
