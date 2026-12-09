<script lang="ts">
/**
 * CodeMirror 6 host component.
 *
 * Wraps EditorView for the Norn Studio editor: language detection by file
 * extension, theme sync with the app theme, change reporting, and a Mod+S
 * save binding. The CM6 theme reads CSS custom properties (P4), so flipping
 * the app theme repaints through the document attribute — the view is never
 * rebuilt for a theme change. Callers should key this component on the open
 * file path so switching tabs remounts it with the new document.
 */
import { onDestroy, untrack } from 'svelte';
import { EditorState, type Extension } from '@codemirror/state';
import { EditorView, keymap } from '@codemirror/view';
import { basicSetup } from 'codemirror';
import { javascript } from '@codemirror/lang-javascript';
import { json } from '@codemirror/lang-json';
import { markdown } from '@codemirror/lang-markdown';
import { rust } from '@codemirror/lang-rust';
import { python } from '@codemirror/lang-python';
import { classExt } from '../media';

let {
	doc = '',
	filename = '',
	onChange = (_doc: string) => {},
	onSave = () => {},
	/** "Open at line" request (Phase 3c findings): on every new seq the view
	 *  scrolls to the 1-based line and puts the cursor there. The host only
	 *  passes it when it names the tab this editor shows. */
	reveal = null,
	/** Called after the scroll, so the host can clear the request and a stale
	 *  one cannot re-fire on a later manual reopen of the file. */
	onRevealConsumed = () => {}
}: {
	doc?: string;
	filename?: string;
	onChange?: (doc: string) => void;
	onSave?: () => void;
	reveal?: { path: string; line: number; seq: number } | null;
	onRevealConsumed?: () => void;
} = $props();

let host = $state<HTMLDivElement | undefined>(undefined);
let view: EditorView | undefined;

/** Editor chrome tied to the app palette (P4): var() references resolve
 *  against the document, so a theme flip needs no CM6 rebuild. Token colours
 *  for dark mode live in the :global block at the bottom. */
const nornTheme = EditorView.theme({
	'&': { backgroundColor: 'var(--bg-main)', color: 'var(--fg)' },
	'.cm-content': { caretColor: 'var(--fg)' },
	'.cm-cursor': { borderLeftColor: 'var(--fg)' },
	'&.cm-focused': { outline: 'none' },
	'.cm-selectionBackground': { backgroundColor: 'var(--bg-hover)' },
	'&.cm-focused .cm-selectionBackground': { backgroundColor: 'var(--bg-hover)' },
	'.cm-gutters': { backgroundColor: 'var(--bg-main)', color: 'var(--fg-muted)', border: 'none' },
	'.cm-activeLineGutter': { backgroundColor: 'var(--bg-hover)' },
	'.cm-activeLine': { backgroundColor: 'var(--bg-hover)' }
});

/** Picks a CM6 language extension from the file name; plain text otherwise. */
function languageExtension(name: string): Extension {
	const ext = classExt(name);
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
	// `doc` must NOT be an effect dependency here: reading it reactively would
	// re-run this effect on every keystroke (onChange -> store -> prop -> effect),
	// tearing down the editor mid-typing and reversing input. The initial document
	// is captured untracked; later external changes go through the sync effect.
	const initialDoc = untrack(() => doc);
	const extensions: Extension[] = [
		basicSetup,
		languageExtension(filename),
		nornTheme,
		// The editor opens every kind of file (logs, docs, generated reports);
		// wrapping beats horizontal scrolling as the default.
		EditorView.lineWrapping,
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
		state: EditorState.create({ doc: initialDoc, extensions }),
		parent: host
	});
}

// One reactive build path: runs once the host element is bound. Theme flips
// do not rebuild (the theme reads CSS variables); `doc` is read untracked
// inside build().
$effect(() => {
	if (!host) return;
	build();
});

// External document changes (e.g. a future reload-from-disk) replace the CM6
// content only when it actually differs, so the onChange -> store -> prop loop
// settles without dispatching.
$effect(() => {
	const d = doc;
	const v = view;
	if (v && d !== v.state.doc.toString()) {
		v.dispatch({ changes: { from: 0, to: v.state.doc.length, insert: d } });
	}
});

// "Open at line" (Phase 3c): scroll to the requested line and park the
// cursor there. Reads `reveal` (reactive) and `view` (plain let, untracked):
// runs on mount — the build effect above has the view by then — and on every
// new request.
$effect(() => {
	const r = reveal;
	const v = view;
	if (!r || !v) return;
	const line = Math.min(Math.max(1, r.line), v.state.doc.lines);
	const pos = v.state.doc.line(line).from;
	v.dispatch({
		selection: { anchor: pos },
		effects: EditorView.scrollIntoView(pos, { y: 'center' })
	});
	onRevealConsumed();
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
	/* Dark syntax tokens (P4): CM6 tag classes repainted from CSS, no state
	   rebuild — the document attribute flips everything at once. */
	:global(html[data-theme='dark'] .cm-editor .tok-keyword) {
		color: #c678dd;
	}
	:global(html[data-theme='dark'] .cm-editor .tok-string) {
		color: #98c379;
	}
	:global(html[data-theme='dark'] .cm-editor .tok-comment) {
		color: #5c6370;
	}
	:global(html[data-theme='dark'] .cm-editor .tok-number) {
		color: #d19a66;
	}
	:global(html[data-theme='dark'] .cm-editor .tok-atom) {
		color: #d19a66;
	}
	:global(html[data-theme='dark'] .cm-editor .tok-function),
	:global(html[data-theme='dark'] .cm-editor .tok-variableName) {
		color: #61afef;
	}
	:global(html[data-theme='dark'] .cm-editor .tok-typeName),
	:global(html[data-theme='dark'] .cm-editor .tok-builtin) {
		color: #e5c07b;
	}
</style>