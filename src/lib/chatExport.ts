/** A conversation as a Markdown document, for saving it as a file. Pure,
 *  apart from the store so node:test covers it. What the reader sees in the
 *  chat is what the file holds: the messages in order, each tool call as one
 *  line. Nothing the chat hides (system notes, attachment payloads) is in it. */

interface Tool {
	name: string;
	arguments: string;
	ok?: boolean;
	unrun?: boolean;
}

interface Seg {
	kind: 'p' | 't' | 'u';
	text?: string;
	index?: number;
}

interface Msg {
	role: 'user' | 'assistant' | 'system';
	content: string;
	model?: string;
	compacted?: boolean;
	failed?: string;
	tools?: Tool[];
	segs?: Seg[];
	midTurn?: boolean;
	attachments?: { name: string }[];
}

export interface ExportLabels {
	user: string;
	assistant: string;
	summary: string;
	attachments: string;
}

const MAX_ARGS = 160;

/** One tool call as one line; its arguments on one line, cut when long. */
function toolLine(tool: Tool): string {
	const flat = tool.arguments.replace(/\s+/g, ' ').trim();
	const args = flat.length > MAX_ARGS ? `${flat.slice(0, MAX_ARGS)}…` : flat;
	const mark = tool.unrun ? '–' : tool.ok === false ? '✗' : '✓';
	// A backtick in the arguments would end the code span early.
	return `- ${mark} \`${tool.name}\` ${args.replaceAll('`', "'")}`.trimEnd();
}

function assistantBody(msg: Msg): string {
	const tools = msg.tools ?? [];
	if (!msg.segs?.length) {
		return [...tools.map(toolLine), msg.content.trim()].filter(Boolean).join('\n\n');
	}
	const parts: string[] = [];
	let run: string[] = [];
	const flush = () => {
		if (run.length) parts.push(run.join('\n'));
		run = [];
	};
	for (const seg of msg.segs) {
		if (seg.kind === 't') {
			const tool = seg.index === undefined ? undefined : tools[seg.index];
			if (tool) run.push(toolLine(tool));
			continue;
		}
		flush();
		const text = (seg.text ?? '').trim();
		if (text) parts.push(seg.kind === 'u' ? `> ${text.replace(/\n/g, '\n> ')}` : text);
	}
	flush();
	return parts.join('\n\n');
}

export function conversationMarkdown(
	title: string,
	messages: readonly Msg[],
	labels: ExportLabels
): string {
	const out: string[] = [`# ${title.replace(/\s+/g, ' ').trim() || labels.assistant}`];
	for (const msg of messages) {
		// Mid-turn lines are part of their turn's segments already.
		if (msg.role === 'system' || msg.midTurn) continue;
		if (msg.compacted) {
			out.push(`## ${labels.summary}`, msg.content.trim());
			continue;
		}
		if (msg.role === 'user') {
			out.push(`## ${labels.user}`);
			if (msg.content.trim()) out.push(msg.content.trim());
			if (msg.attachments?.length) {
				out.push(`${labels.attachments}: ${msg.attachments.map((a) => a.name).join(', ')}`);
			}
			continue;
		}
		out.push(`## ${msg.model?.trim() || labels.assistant}`);
		const body = assistantBody(msg);
		if (body) out.push(body);
		if (msg.failed) out.push(`_${msg.failed}_`);
	}
	return `${out.join('\n\n')}\n`;
}

/** A file name from a chat title: what every file system takes. */
export function exportFileName(title: string): string {
	const plain = title
		.replace(/[<>:"/\\|?*\u0000-\u001f]/g, ' ')
		.replace(/\s+/g, ' ')
		.trim()
		.replace(/[. ]+$/, '')
		.slice(0, 80)
		.trim();
	return `${plain || 'chat'}.md`;
}
