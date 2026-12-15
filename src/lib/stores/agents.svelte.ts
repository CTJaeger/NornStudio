//! Agent task tree (Phase 3b): the single source for the status strip and
//! the follow view. Rust owns the truth (commands/agents.rs) and pushes the
//! whole snapshot as `agent://tasks` on every change; this store only holds
//! the latest snapshot and offers the stop action. Chat turns need no local
//! registration — the turn runner registers them server-side.

import { listen } from '@tauri-apps/api/event';
import { agentStopTask, agentTasksSnapshot, type AgentTask } from '../ipc';
import { orphanedTurns } from '../orphans';

class AgentsStore {
	/** The whole registry, oldest first (the push order). */
	tasks = $state<AgentTask[]>([]);

	constructor() {
		// Late attach: the snapshot IPC covers what the push missed while no
		// view was mounted; the push keeps the tree live afterwards. Listen
		// FIRST and let a push win: the snapshot resolves later, and applying
		// it over a newer push would rewind the tree until the next change.
		let pushed = false;
		void listen<AgentTask[]>('agent://tasks', (event) => {
			pushed = true;
			this.tasks = event.payload;
		}).catch(() => undefined);
		void agentTasksSnapshot()
			.then((tasks) => {
				if (!pushed) this.tasks = tasks;
				// Turns of the page before this one (see orphans.ts).
				for (const id of orphanedTurns(tasks)) this.stop(id);
			})
			.catch(() => undefined);
	}

	/** Tasks still doing something — the strip's count and the stop list. */
	get live(): AgentTask[] {
		return this.tasks.filter(
			(t) => t.status === 'running' || t.status === 'waiting_approval'
		);
	}

	/** Live tasks parked on an approval card — the loudest strip state. */
	get waiting(): AgentTask[] {
		return this.tasks.filter((t) => t.status === 'waiting_approval');
	}

	/** Abort one task; the registry pushes the stopped state back. */
	stop(id: string): void {
		void agentStopTask(id).catch(() => undefined);
	}
}

export const agents = new AgentsStore();