<script lang="ts">
/** The web preview: address bar, the page's picture, mouse and keys. */
import { t } from '../i18n';
import { attachmentFromBytes, base64ToBytes } from '../attachments';
import { composer } from '../stores/composer.svelte';
import { faults } from '../stores/faults.svelte';
import { preview, type PickedElement } from '../stores/preview.svelte';
import { ui } from '../stores/ui.svelte';
import { chat } from '../stores/chat.svelte';
import { pageKey, pageLabel } from '../previewPages';

// The tabs go with the chat.
$effect(() => preview.showChat(chat.activeId));

let address = $state('');
let editing = $state(false);
$effect(() => {
	// Without a page the address offers the one this project showed last.
	const url = preview.state.open
		? preview.state.url
		: (preview.pages[preview.current]?.url ?? preview.lastUrl);
	if (!editing) address = url === 'about:blank' ? '' : url;
});

let view = $state<HTMLDivElement | null>(null);
let box = $state({ width: 0, height: 0 });
$effect(() => {
	if (!view) return;
	const observer = new ResizeObserver(([entry]) => {
		box = { width: entry.contentRect.width, height: entry.contentRect.height };
	});
	observer.observe(view);
	return () => observer.disconnect();
});
// The desktop view is as large as the panel.
$effect(() => {
	const { width, height } = box;
	if (!preview.state.open || preview.state.phone || width < 50 || height < 50) return;
	const timer = setTimeout(() => preview.resize(Math.floor(width), Math.floor(height)), 150);
	return () => clearTimeout(timer);
});

/** The picture fitted into the panel. */
const shown = $derived.by(() => {
	const f = preview.frame;
	if (!f || !box.width || !box.height) return null;
	const scale = Math.min(box.width / f.width, box.height / f.height, preview.state.phone ? 1 : 10);
	return { width: f.width * scale, height: f.height * scale };
});

let screen = $state<HTMLDivElement | null>(null);
function point(e: MouseEvent): { x: number; y: number } {
	const r = screen?.getBoundingClientRect();
	const f = preview.frame;
	if (!r || !f) return { x: 0, y: 0 };
	return {
		x: ((e.clientX - r.left) * f.width) / r.width,
		y: ((e.clientY - r.top) * f.height) / r.height
	};
}
function modifiers(e: MouseEvent | KeyboardEvent): number {
	return (e.altKey ? 1 : 0) | (e.ctrlKey ? 2 : 0) | (e.metaKey ? 4 : 0) | (e.shiftKey ? 8 : 0);
}
const BUTTONS = ['left', 'middle', 'right'];

/** The next click names an element for the chat instead of reaching the
 *  page; until then the element under the mouse is framed. Esc ends it. */
let picking = $state(false);
let picked = $state<PickedElement | null>(null);
function setPicking(on: boolean): void {
	picking = on;
	picked = null;
	if (on) screen?.focus();
}
$effect(() => {
	if (picking || !picked) return;
	const timer = setTimeout(() => (picked = null), 2500);
	return () => clearTimeout(timer);
});
let hoverBusy = false;
async function hoverAt(e: PointerEvent): Promise<void> {
	if (hoverBusy) return;
	hoverBusy = true;
	const { x, y } = point(e);
	try {
		const el = await preview.pick(x, y);
		if (picking) picked = el;
	} catch {
		// The frame only: a page in between two loads has no elements.
	} finally {
		hoverBusy = false;
	}
}
async function pickAt(e: PointerEvent): Promise<void> {
	picking = false;
	const { x, y } = point(e);
	try {
		const el = await preview.pick(x, y);
		picked = el;
		if (!el) return;
		const lines = [
			t('preview.pickText').replace('{url}', () => preview.state.url),
			`${t('preview.pickSelector')}: \`${el.selector}\``,
			`\`${el.html}\``
		];
		if (el.text) lines.push(`${t('preview.pickContent')}: "${el.text}"`);
		composer.addText(lines.join('\n'));
	} catch (err) {
		ui.setStatus(String(err));
	}
}
const pickedBox = $derived.by(() => {
	const f = preview.frame;
	if (!picked || !f || !shown) return null;
	const k = shown.width / f.width;
	return { left: picked.x * k, top: picked.y * k, width: picked.width * k, height: picked.height * k };
});

/** The page as it shows now, into the message box. */
async function photo(): Promise<void> {
	const src = preview.frame?.src;
	if (!src) return;
	try {
		const bytes = base64ToBytes(src.slice(src.indexOf(',') + 1));
		composer.addAttachments([await attachmentFromBytes(bytes, 'preview.jpg', 'image/jpeg')]);
	} catch (err) {
		ui.setStatus(String(err));
	}
}

let problemsOpen = $state(false);

/** The press that picked an element ends the pick mode; its release must not
 *  reach the page as a release without a press. */
let swallowRelease = false;
function onPointer(e: PointerEvent, type: 'mousePressed' | 'mouseReleased'): void {
	if (picking) {
		if (type === 'mousePressed') {
			swallowRelease = true;
			void pickAt(e);
		}
		return;
	}
	if (type === 'mouseReleased' && swallowRelease) {
		swallowRelease = false;
		return;
	}
	if (type === 'mousePressed') {
		swallowRelease = false;
		screen?.focus();
		// The release belongs to this press also when it happens outside the
		// picture: without it the page keeps the button "down".
		try {
			(e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
		} catch {
			// The pointer is already gone; nothing to hold on to.
		}
	}
	preview.input({
		kind: 'mouse',
		type,
		...point(e),
		button: BUTTONS[e.button] ?? 'left',
		buttons: e.buttons,
		clickCount: Math.max(1, e.detail),
		modifiers: modifiers(e)
	});
}
let moveQueued = false;
let lastMove: PointerEvent | null = null;
function onMove(e: PointerEvent): void {
	if (picking) {
		void hoverAt(e);
		return;
	}
	lastMove = e;
	if (moveQueued) return;
	moveQueued = true;
	requestAnimationFrame(() => {
		moveQueued = false;
		if (!lastMove) return;
		preview.input({
			kind: 'mouse',
			type: 'mouseMoved',
			...point(lastMove),
			button: 'none',
			buttons: lastMove.buttons,
			modifiers: modifiers(lastMove)
		});
	});
}
function onWheel(e: WheelEvent): void {
	e.preventDefault();
	if (picking) picked = null;
	preview.input({ kind: 'wheel', ...point(e), deltaX: e.deltaX, deltaY: e.deltaY });
}
function onKey(e: KeyboardEvent, type: 'keyDown' | 'keyUp'): void {
	// Ctrl/Cmd+V stays with the browser: only then the paste event below
	// fires and carries the user's clipboard to the page.
	if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === 'v' && !picking) return;
	e.preventDefault();
	if (picking) {
		if (e.key === 'Escape') setPicking(false);
		return;
	}
	const text = type === 'keyDown' ? (e.key === 'Enter' ? '\r' : e.key.length === 1 ? e.key : '') : '';
	preview.input({
		kind: 'key',
		type: text && !e.ctrlKey && !e.metaKey ? 'keyDown' : type === 'keyDown' ? 'rawKeyDown' : 'keyUp',
		key: e.key,
		code: e.code,
		text: e.ctrlKey || e.metaKey ? '' : text,
		windowsVirtualKeyCode: e.keyCode,
		nativeVirtualKeyCode: e.keyCode,
		modifiers: modifiers(e)
	});
}
/** The model's cursor: shown while it works, gone after a rest. */
let cursorShown = $state(false);
$effect(() => {
	if (!preview.pointer) return;
	cursorShown = true;
	const timer = setTimeout(() => (cursorShown = false), 4000);
	return () => clearTimeout(timer);
});
const cursor = $derived.by(() => {
	const p = preview.pointer;
	const f = preview.frame;
	if (!p || !f || !shown) return null;
	return { left: (p.x * shown.width) / f.width, top: (p.y * shown.height) / f.height, seq: p.seq };
});

function onPaste(e: ClipboardEvent): void {
	e.preventDefault();
	if (picking) return;
	const text = e.clipboardData?.getData('text/plain');
	if (text) preview.input({ kind: 'text', text });
}
</script>

<section class="preview" aria-label={t('preview.title')}>
	<div class="bar">
		<button class="icon" title={t('preview.back')} aria-label={t('preview.back')} disabled={!preview.state.open} onclick={() => preview.nav('back')}>‹</button>
		<button class="icon" title={t('preview.forward')} aria-label={t('preview.forward')} disabled={!preview.state.open} onclick={() => preview.nav('forward')}>›</button>
		<button class="icon" title={t('preview.reload')} aria-label={t('preview.reload')} disabled={!preview.state.open} onclick={() => preview.nav('reload')}>↻</button>
		<input
			class="address"
			type="text"
			spellcheck="false"
			placeholder={t('preview.address')}
			bind:value={address}
			onfocus={() => (editing = true)}
			onblur={() => (editing = false)}
			onkeydown={(e) => {
				if (e.key === 'Enter') {
					void preview.openUrl(address);
					e.currentTarget.blur();
				}
				if (e.key === 'Escape') e.currentTarget.blur();
			}}
		/>
		<button
			class="mode"
			class:on={preview.state.phone}
			aria-pressed={preview.state.phone}
			disabled={!preview.state.open}
			onclick={() => preview.device(!preview.state.phone)}>{t('preview.phone')}</button
		>
		<button
			class="icon"
			class:on={picking}
			title={t('preview.pick')}
			aria-label={t('preview.pick')}
			aria-pressed={picking}
			disabled={!preview.frame}
			onclick={() => setPicking(!picking)}>⌖</button
		>
		<button
			class="icon"
			title={t('preview.photo')}
			aria-label={t('preview.photo')}
			disabled={!preview.frame}
			onclick={() => void photo()}>▣</button
		>
		<button
			class="icon"
			class:bad={preview.problems.length > 0}
			class:on={problemsOpen}
			title={t('preview.problems')}
			aria-label={t('preview.problems')}
			aria-expanded={problemsOpen}
			onclick={() => (problemsOpen = !problemsOpen)}>!</button
		>
	</div>
	<!-- Always there, so a second page moves nothing. -->
	<div class="pages" role="tablist">
		{#each preview.pages as page, i (pageKey(page.url))}
			<div class="page" class:on={i === preview.current}>
				<button
					class="page-name"
					role="tab"
					aria-selected={i === preview.current}
					title={page.url}
					onclick={() => preview.showPage(i)}>{pageLabel(page)}</button
				>
				<button
					class="page-close"
					title={t('preview.closePage')}
					aria-label={t('preview.closePage')}
					onclick={() => preview.closeTab(i)}>×</button
				>
			</div>
		{/each}
	</div>
	<div class="view" bind:this={view}>
		{#if preview.frame && shown}
			<!-- A remote screen: it takes the mouse and every key. -->
			<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
			<div
				class="screen"
				class:picking
				role="application"
				aria-label={preview.state.title}
				tabindex="0"
				bind:this={screen}
				style:width="{shown.width}px"
				style:height="{shown.height}px"
				onpointerdown={(e) => onPointer(e, 'mousePressed')}
				onpointerup={(e) => onPointer(e, 'mouseReleased')}
				onpointermove={onMove}
				onwheel={onWheel}
				onkeydown={(e) => onKey(e, 'keyDown')}
				onkeyup={(e) => onKey(e, 'keyUp')}
				onpaste={onPaste}
				oncontextmenu={(e) => e.preventDefault()}
			>
				<img src={preview.frame.src} alt="" draggable="false" />
				{#if pickedBox}
					<div
						class="picked"
						style:left="{pickedBox.left}px"
						style:top="{pickedBox.top}px"
						style:width="{pickedBox.width}px"
						style:height="{pickedBox.height}px"
					></div>
				{/if}
				{#if cursor}
					<div
						class="cursor"
						class:hidden={!cursorShown}
						style:left="{cursor.left}px"
						style:top="{cursor.top}px"
					>
						{#key cursor.seq}<span class="ring"></span>{/key}
						<svg viewBox="0 0 16 20" width="16" height="20" aria-hidden="true">
							<path d="M1 1 L1 16 L5 12 L8 19 L11 17.6 L8 11 L14 11 Z" />
						</svg>
					</div>
				{/if}
			</div>
		{/if}
		{#if problemsOpen}
			<div class="problems">
				{#if preview.problems.length > 0}
					<ul>
						{#each preview.problems as line, i (i)}
							<li>{line}</li>
						{/each}
					</ul>
				{:else}
					<p class="none">{t('preview.noProblems')}</p>
				{/if}
				<label class="auto">
					<input
						type="checkbox"
						checked={faults.auto}
						onchange={(e) => faults.setAuto(e.currentTarget.checked)}
					/>
					{t('faults.auto')}
				</label>
			</div>
		{/if}
	</div>
</section>

<style>
	.preview {
		display: flex;
		flex-direction: column;
		min-width: 0;
		height: 100%;
		background: var(--bg-main);
	}
	.bar {
		display: flex;
		align-items: center;
		gap: 4px;
		height: 32px;
		flex: none;
		padding: 0 6px;
		border-bottom: 1px solid var(--border);
	}
	.icon {
		display: grid;
		place-items: center;
		flex: none;
		width: 26px;
		height: 26px;
		padding: 0;
		border: none;
		background: none;
		font-size: 16px;
		color: var(--fg-muted);
	}
	.icon:not(:disabled):hover {
		background: var(--bg-hover);
		color: var(--fg);
	}
	.icon.on {
		background: var(--bg-hover);
		color: var(--accent);
	}
	.icon.bad {
		font-weight: 700;
		color: var(--fg-error);
	}
	.mode {
		flex: none;
		width: 58px;
		height: 24px;
		padding: 0 6px;
		font-size: 12px;
		color: var(--fg-muted);
	}
	.mode.on {
		color: var(--fg);
		border-color: var(--accent);
	}
	.pages {
		display: flex;
		flex: none;
		height: 30px;
		overflow: hidden;
		border-bottom: 1px solid var(--border);
	}
	.page {
		display: flex;
		align-items: center;
		flex: 0 1 170px;
		min-width: 60px;
		border-right: 1px solid var(--border);
		color: var(--fg-muted);
	}
	/* As the editor's tabs. */
	.page.on {
		background: var(--bg-main);
		color: var(--fg);
		box-shadow: inset 0 2px 0 var(--accent);
	}
	.page-name {
		flex: 1;
		min-width: 0;
		height: 100%;
		padding: 0 4px 0 10px;
		overflow: hidden;
		border: none;
		border-radius: 0;
		background: transparent;
		color: inherit;
		font-size: 12px;
		text-align: left;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.page-close {
		flex: none;
		height: 100%;
		padding: 0 8px 0 4px;
		border: none;
		border-radius: 0;
		background: transparent;
		color: inherit;
		font-size: 12px;
		line-height: 1;
		opacity: 0.5;
	}
	.page-name:hover:not(:disabled),
	.page-close:hover:not(:disabled) {
		background: transparent;
	}
	.page-name:hover {
		color: var(--fg);
	}
	.page-close:hover {
		opacity: 1;
	}
	.address {
		flex: 1;
		min-width: 60px;
		height: 24px;
		font-size: 12px;
	}
	.view {
		position: relative;
		flex: 1;
		min-height: 0;
		display: grid;
		place-items: center;
		overflow: hidden;
		background: var(--bg-panel);
	}
	.screen {
		position: relative;
		outline: none;
		overflow: hidden;
	}
	.screen.picking {
		cursor: crosshair;
	}
	.picked {
		position: absolute;
		border: 2px solid var(--accent);
		border-radius: 3px;
		background: color-mix(in srgb, var(--accent) 14%, transparent);
		pointer-events: none;
	}
	.problems {
		position: absolute;
		left: 8px;
		right: 8px;
		bottom: 8px;
		max-height: 40%;
		display: flex;
		flex-direction: column;
		gap: 6px;
		padding: 6px 10px 8px;
		border: 1px solid var(--border);
		border-radius: 8px;
		background: var(--bg-main);
		font-family: Consolas, monospace;
		font-size: 12px;
		line-height: 1.5;
		user-select: text;
	}
	.problems ul {
		flex: 1;
		min-height: 0;
		margin: 0;
		padding: 0;
		overflow: auto;
		list-style: none;
	}
	.none {
		margin: 0;
		font-family: inherit;
		color: var(--fg-muted);
	}
	.auto {
		display: flex;
		flex: none;
		align-items: center;
		gap: 6px;
		font-family: inherit;
		color: var(--fg);
	}
	.problems li {
		overflow-wrap: anywhere;
		color: var(--fg-error);
	}
	img {
		display: block;
		width: 100%;
		height: 100%;
		user-select: none;
		pointer-events: none;
	}
	.cursor {
		position: absolute;
		width: 0;
		height: 0;
		pointer-events: none;
		transition:
			left 0.4s ease,
			top 0.4s ease,
			opacity 0.3s;
	}
	.cursor.hidden {
		opacity: 0;
	}
	.cursor svg {
		position: absolute;
		left: -1px;
		top: -1px;
		filter: drop-shadow(0 1px 1px rgba(0, 0, 0, 0.4));
	}
	.cursor path {
		fill: var(--accent);
		stroke: #fff;
		stroke-width: 1.2;
		stroke-linejoin: round;
	}
	.ring {
		position: absolute;
		left: -14px;
		top: -14px;
		width: 28px;
		height: 28px;
		border: 2px solid var(--accent);
		border-radius: 50%;
		opacity: 0;
		animation: ring 0.6s ease-out 0.4s;
	}
	@keyframes ring {
		from {
			transform: scale(0.3);
			opacity: 1;
		}
		to {
			transform: scale(1.4);
			opacity: 0;
		}
	}
</style>
