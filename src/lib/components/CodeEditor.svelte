<script lang="ts">
/**
 * CodeMirror 6 host component.
 *
 * Wraps EditorView for the AI Studio editor: language detection by file
 * extension, theme sync with the app theme (the view is rebuilt on theme
 * change because CM6 themes are state-level, not CSS-level), change
 * reporting, and a Mod+S save binding. Callers should key this component on
 * the open file path so switching tabs remounts it with the new document.
 */
import { onDestroy } from 'svelte';
import { EditorState, type Extension } from '@codemirror/state';
import { EditorView, keymap } from '@codemirror/view';
import { basicSetup } from 'codemirror';
import { javascript } from '@codemirror/lang-javascript';
import { json } from '@codemirror/lang-json';
import { markdown } from '@codemirror/lang-markdown';
import { rust } from '@codemirror/lang-rust';
import { python } from '@codemirror/lang-python';
import { oneDark } from '@codemirror/theme-one-dark';
import { settings } from '../stores/settings.svelte';

let {
	doc = '',
	filename = '',
	onChange = (_doc: string) => {},
	onSave = () => {}
}: {
	doc?: string;
	filename?: string;
	onChange?: (doc: string) => void;
	onSave?: () => void;
} = $props();

let host = $state<HTMLDivElement | undefined>(undefined);
let view: EditorView | undefined;

/** Picks a CM6 language extension from the file extension; plain text otherwise. */
function languageExtension(name: string): Extension {
	const ext = name.split('.').pop()?.toLowerCase() ?? '';
	switch (ext) {
		case 'ts':
		case 'tsx':
		case 'js':
		case 'jsx':
		case 'mjs':
		case 'cjs':
			return javascript({ typescript: true, jsx: true });
		case 'json':
			return json();
		case 'md':
		case 'markdown':
			return markdown();
		case 'rs':
			return rust();
		case 'py':
			return python();
		default:
			return [];
	}
}

function build(): void {
	if (!host) return;
	view?.destroy();
	const extensions: Extension[] = [
		basicSetup,
		languageExtension(filename),
		// CM6 themes live in state, so the dark theme applies via rebuild.
		settings.resolvedTheme === 'dark' ? oneDark : [],
		EditorView.updateListener.of((update) => {
			if (update.docChanged) onChange(update.state.doc.toString());
		}),
		keymap.of([
			{
				key: 'Mod-s',
				preventDefault: true,
				run: () => {
					onSave();
					return true;
				}
			}
		])
	];
	view = new EditorView({
		state: EditorState.create({ doc, extensions }),
		parent: host
	});
}

// One reactive build path: runs after mount (host bound) and again whenever
// the resolved theme flips.
$effect(() => {
	const theme = settings.resolvedTheme;
	void theme;
	build();
});

onDestroy(() => view?.destroy());
</script>

<div bind:this={host} class="cm-host"></div>

<style>
	.cm-host {
		height: 100%;
		overflow: auto;
	}
	.cm-host :global(.cm-editor) {
		height: 100%;
		font-size: 13px;
	}
	.cm-host :global(.cm-editor.cm-focused) {
		outline: none;
	}
</style>