/** What other panels hand to the chat's message box: text and attachments.
 *  The chat view takes them as soon as it shows. */
import type { Attachment } from '../ipc';

class ComposerStore {
	inbox = $state<{ text?: string; attachments?: Attachment[] }[]>([]);

	addText(text: string): void {
		this.inbox.push({ text });
	}

	addAttachments(attachments: Attachment[]): void {
		this.inbox.push({ attachments });
	}

	take(): { text?: string; attachments?: Attachment[] }[] {
		const items = this.inbox;
		this.inbox = [];
		return items;
	}
}

export const composer = new ComposerStore();
