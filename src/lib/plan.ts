/** The step list a model keeps for a longer task (update_plan): pure
 *  helpers, apart from the Svelte store so node:test can cover them. */

/** One step as the chat shows it (mirrors Rust `PlanStep`). */
export interface PlanStep {
	text: string;
	state: 'pending' | 'running' | 'done';
}

/** The list as a finished turn keeps it. Nothing runs any more: the step
 *  that was running counts as done when the turn ended by itself, and as
 *  still open when it failed or was stopped. Undefined without a list. */
export function settledPlan(
	steps: PlanStep[] | undefined,
	completed: boolean
): PlanStep[] | undefined {
	if (!steps?.length) return undefined;
	return steps.map((step) =>
		step.state === 'running' ? { ...step, state: completed ? 'done' : 'pending' } : step
	);
}
