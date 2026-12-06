<script lang="ts">
/**
 * Chat view (Phase 1): multi-provider streaming chat.
 *
 * - Provider registry with connection tests and key entry (ProviderManager)
 * - Streaming answers rendered as sanitized markdown (local image paths
 *   become thumbnail chips opened in the built-in viewer)
 * - Status strip below the composer: model, slot usage vs. the 75% governor
 *   cap, estimated context tokens and a compaction hint
 */
import { onMount } from 'svelte';
import { t } from '../i18n';
import { chat, providerModelsList } from '../stores/chat.svelte';
import { ui } from '../stores/ui.svelte';
import { renderMarkdown, extractLocalImages } from '../markdown';
import ProviderManager from './ProviderManager.svelte';
import Icon from '../components/Icon.svelte';
import { providerIconName } from '../icons';

/** Strato avatar for a message: the person icon for users; assistants get
 *  the icon of the provider that produced THIS answer (stamped at send
 *  time) — not the conversation's current provider, so switching providers
 *  mid-chat does not repaint older bubbles (user report 2026-12-06). */
function avatarName(msg: { role: string; provider?: string }): string {
	if (msg.role === 'user') return 'user';
	const id = msg.provider ?? chat.active?.providerId;
	const kind = chat.providers.find((p) => p.id === id)?.kind;
	return kind ? providerIconName(kind) : 'model';
}

let showProviders = $state(false);
let input = $state('');
let messagesEl = $state<HTMLElement | null>(null);

onMount(() => chat.init());

// Keep the newest message in view while streaming.
$effect(() => {
	const text = chat.streaming?.text;
	if (text !== undefined && messagesEl) messagesEl.scrollTop = messagesEl.scrollHeight;
});

function send(): void {
	const text = input;
	if (!text.trim() || chat.streaming) return;
	input = '';
	void chat.send(text);
}

function onKeydown(e: KeyboardEvent): void {
	if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
		e.preventDefault();
		send();
	}
}

function newChat(): void {
	const provider = chat.activeProvider ?? chat.providers[0];
	if (!provider) {
		showProviders = true;
		return;
	}
	chat.newConversation(provider);
}

function openImage(path: string): void {
	void ui.openImage(path);
}
</script>

<div class="chat">
	<header class="bar">
		<!-- History switcher: only once there is something to switch between
		     (a lone/absent conversation made this look like a broken, empty
		     provider dropdown — user screenshot 2026-12-06). The provider
		     picker lives in the status strip below. -->
		{#if chat.conversations.length > 1}
			<span class="bar-label">{t('chat.conversations')}</span>
			<span class="select-wrap">
				<select
					aria-label={t('chat.conversations')}
					value={chat.activeId ?? ''}
					onchange={(e) => {
						const v = (e.currentTarget as HTMLSelectElement).value;
						if (v) chat.selectConversation(v);
					}}
				>
					{#each chat.conversations as c (c.id)}
						<option value={c.id}>{c.title || t('chat.newChat')}</option>
					{/each}
				</select>
			</span>
		{/if}
		<span class="spacer"></span>
		<button onclick={newChat}>{t('chat.newChat')}</button>
		<button onclick={() => (showProviders = true)}>{t('chat.manage')}</button>
	</header>

	{#if chat.providers.length === 0}
		<div class="empty">
			<p>{t('chat.empty')}</p>
			<button class="primary" onclick={() => (showProviders = true)}>{t('chat.addProvider')}</button>
		</div>
	{:else}
		<div class="messages" bind:this={messagesEl}>
			{#each chat.active?.messages ?? [] as msg, i (i)}
				{@const streamingSlot = chat.streaming !== null && i === chat.streaming.assistantIndex && !msg.content && !msg.failed}
				{#if !streamingSlot}
				<div class="msg" class:user={msg.role === 'user'} class:assistant={msg.role === 'assistant'}>
					<div class="role">
				<Icon name={avatarName(msg)} size={18} />
				<!-- Which model produced this answer (user request
				     2026-12-06); older messages without a stamp show none. -->
				{#if msg.role === 'assistant' && msg.model}
					<span class="who" title={msg.model}>{msg.model}</span>
				{/if}
			</div>
					<div class="body">
						{#if msg.role === 'assistant'}
							{@const html = renderMarkdown(msg.content)}
							{@html html}
							{@const images = extractLocalImages(msg.content)}
							{#if images.length}
								<div class="thumbs">
									{#each images as img}
										<button class="thumb" onclick={() => openImage(img.path)} title={img.path}>
											<Icon name="image" size={12} /> {img.label}
										</button>
									{/each}
								</div>
							{/if}
						{:else}
							<span class="plain">{msg.content}</span>
						{/if}
						{#if msg.failed}
							<p class="failed">
								{msg.failed === 'cancelled' ? t('chat.cancelled') : `${t('chat.failed')}: ${msg.failed}`}
							</p>
						{/if}
					</div>
				</div>
				{/if}
			{:else}
				<div class="empty">
					<p>{t('chat.empty')}</p>
				</div>
			{/each}

			{#if chat.streaming}
				<div class="msg assistant">
					<div class="role"><Icon name={avatarName({ role: 'assistant', provider: chat.streaming.providerId })} size={18} /></div>
					<div class="body">
						{@html renderMarkdown(chat.streaming.text)}
						<span class="cursor">▍</span>
					</div>
				</div>
			{/if}
		</div>

		<footer class="composer">
			<textarea
				rows="2"
				placeholder={t('chat.placeholder')}
				bind:value={input}
				onkeydown={onKeydown}
				aria-label={t('chat.placeholder')}
			></textarea>
			{#if chat.streaming}
				<button class="danger" onclick={() => void chat.stop()}>{t('chat.stop')}</button>
			{:else}
				<button class="primary" onclick={send} disabled={!input.trim()}>{t('chat.send')}</button>
			{/if}
		</footer>

		<!-- Status strip below the chat (user request 2026-12-05): model,
		     slots + governor cap, context estimate / compaction hint. -->
		<div class="status">
			<!-- Model identification lives in the provider/model dropdowns
			     below (user request 2026-12-06: no second "Model:" span);
			     the model select lists the active provider's models, local
			     ones included. -->
			{#if chat.status}
				<span>
					{t('chat.status.slots')}: {chat.status.inflight}
					{#if chat.status.slots_total !== null}
						/ {chat.status.slots_total}
					{/if}
				</span>
				{#if chat.status.governor_cap !== null}
					<span>{t('chat.status.governor')}: {chat.status.governor_cap}</span>
				{/if}
			{/if}
			<span>
				{t('chat.status.tokens')}: {chat.estimatedTokens.toLocaleString()}
				{#if chat.active?.usage}
					({t('chat.usage')}: {chat.active.usage.input_tokens ?? '?'}↓ / {chat.active.usage.output_tokens ?? '?'}↑)
				{/if}
			</span>
			<!-- Provider picker, styled as part of the strip (user request
			     2026-12-06: after the context details, same row look). -->
			{#if chat.providers.length}
				<span class="select-wrap status-select">
					<select
						aria-label={t('chat.provider')}
						value={chat.activeProvider?.id ?? ''}
						onchange={(e) => {
							const v = (e.currentTarget as HTMLSelectElement).value;
							if (v) chat.setActiveProvider(v);
						}}
					>
						{#each chat.providers as p (p.id)}
							<option value={p.id}>{p.name}</option>
						{/each}
					</select>
				</span>
				<!-- Model switch for providers that serve several (Claude
				     ships Opus/Sonnet/Fable/Haiku; user request 2026-12-06).
				     Hidden while the provider offers only its one model. -->
				{#if chat.activeProvider}
					<span class="select-wrap status-select">
						<select
							aria-label={t('chat.model')}
							value={chat.activeModel ?? ''}
							onchange={(e) => {
								const v = (e.currentTarget as HTMLSelectElement).value;
								if (v) chat.setActiveModel(v);
							}}
						>
							{#each providerModelsList(chat.activeProvider) as m (m)}
								<option value={m}>{m}</option>
							{/each}
						</select>
					</span>
				{/if}
			{/if}
			{#if chat.suggestCompact}
				<span class="compact">⚠ {t('chat.status.compact')}</span>
			{/if}
			<span class="spacer"></span>
			{#if chat.error}<span class="error">{chat.error}</span>{/if}
		</div>
	{/if}
</div>

{#if showProviders}
	<ProviderManager onclose={() => (showProviders = false)} />
{/if}

<style>
	.chat {
		display: flex;
		flex-direction: column;
		height: 100%;
		min-height: 0;
	}
	.bar {
		display: flex;
		align-items: center;
		gap: 8px;
		padding: 8px 12px;
		border-bottom: 1px solid var(--border);
		background: var(--bg-panel);
	}
	.bar-label {
		font-size: 12px;
		color: var(--fg-muted);
		white-space: nowrap;
	}
	button {
		background: var(--bg-hover);
		color: var(--fg);
		border: 1px solid var(--border);
		border-radius: 6px;
		padding: 5px 10px;
		font-size: 12px;
		cursor: pointer;
		white-space: nowrap;
	}
	button.primary {
		background: var(--accent);
		border-color: var(--accent);
		color: #fff;
	}
	button.danger {
		color: var(--fg-error);
	}
	button:disabled {
		opacity: 0.5;
		cursor: default;
	}
	.spacer {
		flex: 1;
	}
	.messages {
		flex: 1;
		overflow-y: auto;
		padding: 12px;
		display: flex;
		flex-direction: column;
		gap: 10px;
		min-height: 0;
	}
	.msg {
		display: flex;
		gap: 8px;
		max-width: 85%;
	}
	.msg.user {
		align-self: flex-end;
		flex-direction: row-reverse;
	}
	.msg .role {
		font-size: 16px;
		line-height: 1.4;
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 2px;
	}
	.msg .role .who {
		font-size: 9px;
		line-height: 1.2;
		color: var(--fg-muted);
		max-width: 72px;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.msg .body {
		background: var(--bg-panel);
		border: 1px solid var(--border);
		border-radius: 10px;
		padding: 8px 12px;
		font-size: 13px;
		line-height: 1.5;
		overflow-wrap: anywhere;
		min-width: 0;
	}
	.msg.user .body {
		background: var(--accent-soft, var(--bg-hover));
	}
	.plain {
		white-space: pre-wrap;
	}
	.body :global(pre) {
		background: var(--bg-main);
		border: 1px solid var(--border);
		border-radius: 6px;
		padding: 8px;
		overflow-x: auto;
		font-size: 12px;
	}
	.body :global(code) {
		font-family: monospace;
		font-size: 12px;
	}
	.thumbs {
		display: flex;
		gap: 6px;
		flex-wrap: wrap;
		margin-top: 6px;
	}
	.thumb {
		font-size: 11px;
		padding: 3px 8px;
	}
	.failed {
		color: var(--fg-error);
		font-size: 12px;
		margin: 6px 0 0;
	}
	.cursor {
		animation: blink 1s step-start infinite;
	}
	@keyframes blink {
		50% {
			opacity: 0;
		}
	}
	.empty {
		margin: auto;
		text-align: center;
		color: var(--fg-muted);
		font-size: 13px;
		display: flex;
		flex-direction: column;
		gap: 10px;
		align-items: center;
	}
	.composer {
		display: flex;
		gap: 8px;
		align-items: flex-end;
		padding: 10px 12px;
		border-top: 1px solid var(--border);
		background: var(--bg-panel);
	}
	.composer textarea {
		flex: 1;
		resize: none;
		background: var(--bg-main);
		color: var(--fg);
		border: 1px solid var(--border);
		border-radius: 8px;
		padding: 8px 10px;
		font-size: 13px;
		font-family: inherit;
	}
	.status {
		display: flex;
		gap: 14px;
		align-items: center;
		padding: 4px 12px 8px;
		font-size: 11px;
		color: var(--fg-muted);
		background: var(--bg-panel);
		flex-wrap: wrap;
	}
	/* Provider picker reads as part of the strip, not a form control: strip
	   font size and muted color, border only appears on hover/focus. */
	.status-select select {
		height: 18px;
		padding: 0 16px 0 4px;
		font-size: 11px;
		background: transparent;
		border-color: transparent;
		color: var(--fg-muted);
		max-width: 240px;
		text-overflow: ellipsis;
	}
	.status-select::after {
		right: 5px;
	}
	.status-select:hover select,
	.status-select select:focus-visible {
		border-color: var(--border);
		background: var(--bg-main);
	}
	.compact {
		color: var(--fg-warning, #b26a00);
	}
	.error {
		color: var(--fg-error);
	}
</style>