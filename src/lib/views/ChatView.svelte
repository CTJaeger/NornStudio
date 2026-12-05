<script lang="ts">
/**
 * Chat sidebar stub — the real multi-provider chat lands in Phase 1. Kept as
 * a registered module so the activity bar and module menu already exercise
 * the contract end to end.
 */
import { t } from '../i18n';
</script>

<div class="chat-stub">
	<p>{t('chat.comingSoon')}</p>
</div>

<style>
	.chat-stub {
		padding: 16px;
		color: var(--fg-muted);
		font-size: 13px;
	}
</style>