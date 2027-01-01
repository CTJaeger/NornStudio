/**
 * What the model is told about a turn of its own that "Send now" stopped.
 *
 * A turn reaches the next one as its prose only: its tool calls and its step
 * list are gone. After an ordinary end that is fine — the answer says what
 * was done. A stopped turn has no such answer, so without this note the
 * model starts the whole task again after the user's interjection.
 */
import type { PlanStep } from './plan';

interface StoppedTurn {
	tools?: { name: string; arguments: string; ok?: boolean; unrun?: boolean }[];
	plan?: PlanStep[];
}

/** The most tool calls named: the latest ones say where the work stood. */
const MAX_CALLS = 20;
const MAX_ARGS = 120;

/** The note for the stopped turn; empty when the turn had done nothing. */
export function interruptedNote(turn: StoppedTurn): string {
	const ran = (turn.tools ?? []).filter((tool) => !tool.unrun && tool.ok !== undefined);
	const steps = turn.plan ?? [];
	if (ran.length === 0 && steps.length === 0) return '';
	const lines = [
		'(system note: the user interrupted this turn with the message that follows. It adds to the task or corrects it; it does not start a new one. Continue from where this turn stopped and do not repeat what is done.'
	];
	if (steps.length > 0) {
		lines.push('Your step list when it stopped:');
		for (const step of steps) lines.push(`- [${step.state === 'done' ? 'x' : ' '}] ${step.text}`);
	}
	if (ran.length > 0) {
		const shown = ran.slice(-MAX_CALLS);
		lines.push(
			shown.length < ran.length
				? `The last ${shown.length} of ${ran.length} tool calls it made:`
				: 'The tool calls it made:'
		);
		for (const tool of shown) {
			const args = tool.arguments.replace(/\s+/g, ' ').trim();
			const cut = args.length > MAX_ARGS ? `${args.slice(0, MAX_ARGS)}…` : args;
			lines.push(`- ${tool.name} ${cut} — ${tool.ok ? 'ok' : 'failed'}`);
		}
	}
	return `${lines.join('\n')})`;
}
