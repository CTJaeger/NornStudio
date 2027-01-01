<script lang="ts">
/** A page of the project as a small picture in the chat; a click opens it
 *  in the preview. The page is shown in a frame that runs nothing and
 *  loads nothing (see pageThumb.ts). */
import { readImageFile, readTextFile } from '../ipc';
import { besidePage, framedPage, MAX_PAGE_FILES, pageFiles } from '../pageThumb';
import { preview } from '../stores/preview.svelte';
import { ui } from '../stores/ui.svelte';

let { path, label }: { path: string; label: string } = $props();

/** A page or a file of it larger than this is left out. */
const MAX_BYTES = 2_000_000;
const TYPES: Record<string, string> = {
	png: 'image/png',
	jpg: 'image/jpeg',
	jpeg: 'image/jpeg',
	gif: 'image/gif',
	webp: 'image/webp',
	bmp: 'image/bmp',
	svg: 'image/svg+xml'
};

let doc = $state<string | null>(null);
let failed = $state(false);

/** The frame has an origin of its own and cannot read this window's blob
 *  addresses: a picture goes in as data. */
function dataUrl(bytes: ArrayBuffer, type: string): string {
	const view = new Uint8Array(bytes);
	let text = '';
	for (let i = 0; i < view.length; i += 0x8000) {
		text += String.fromCharCode(...view.subarray(i, i + 0x8000));
	}
	return `data:${type};base64,${btoa(text)}`;
}

async function load(page: string, root: string): Promise<string> {
	const { content } = await readTextFile(page);
	if (content.length > MAX_BYTES) throw new Error('too large');
	const named = pageFiles(content);
	const sheets: Record<string, string> = {};
	const images: Record<string, string> = {};
	let left = MAX_PAGE_FILES;
	// A file that is missing or too large is left out: the page shows
	// without it.
	for (const ref of named.sheets) {
		const file = besidePage(page, ref, root);
		if (file === null || left-- <= 0) continue;
		try {
			const sheet = (await readTextFile(file)).content;
			if (sheet.length <= MAX_BYTES) sheets[ref] = sheet;
		} catch {
			// left out
		}
	}
	for (const ref of named.images) {
		const file = besidePage(page, ref, root);
		const type = TYPES[ref.slice(ref.lastIndexOf('.') + 1).toLowerCase()];
		if (file === null || type === undefined || left-- <= 0) continue;
		try {
			const bytes = await readImageFile(file);
			if (bytes.byteLength <= MAX_BYTES) images[ref] = dataUrl(bytes, type);
		} catch {
			// left out
		}
	}
	return framedPage(content, sheets, images);
}

$effect(() => {
	const page = path;
	const root = ui.workspacePath;
	let alive = true;
	doc = null;
	failed = false;
	if (!root) {
		failed = true;
		return;
	}
	load(page, root)
		.then((framed) => {
			if (alive) doc = framed;
		})
		.catch(() => {
			if (alive) failed = true;
		});
	return () => {
		alive = false;
	};
});
</script>

<button type="button" class="thumb" onclick={() => void preview.openUrl(path)} title={path}>
	<span class="page">
		{#if doc !== null}
			<!-- svelte-ignore a11y_missing_attribute -->
			<iframe sandbox="" srcdoc={doc} tabindex="-1" aria-hidden="true" loading="lazy"></iframe>
		{:else if failed}
			<span class="failed">?</span>
		{/if}
	</span>
	<span class="label">{label}</span>
</button>

<style>
	.thumb {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 4px;
		/* Not the one height of row controls: the picture sets it. */
		height: auto;
		padding: 6px;
		border: 1px solid var(--border);
		border-radius: 8px;
		background: var(--bg-panel);
		color: var(--fg-muted);
		font-size: 11px;
		cursor: pointer;
	}
	.thumb:hover {
		background: var(--bg-hover);
	}
	/* The page is laid out 1280 wide and shown at a fifth of that. */
	.page {
		position: relative;
		display: block;
		width: 256px;
		height: 160px;
		overflow: hidden;
		border-radius: 4px;
		background: #fff;
	}
	iframe {
		position: absolute;
		top: 0;
		left: 0;
		width: 1280px;
		height: 800px;
		border: none;
		transform: scale(0.2);
		transform-origin: 0 0;
		/* The click belongs to the button around it. */
		pointer-events: none;
	}
	.failed {
		display: block;
		line-height: 160px;
		text-align: center;
		color: #888;
	}
	.label {
		max-width: 256px;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
</style>
