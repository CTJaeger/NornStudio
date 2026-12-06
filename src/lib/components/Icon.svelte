<script lang="ts">
	/**
	 * Renders one icon from the Strato set (assets/icons/strato) inline, so it
	 * inherits the theme color through `currentColor`. The SVG files are repo
	 * assets (never user input), so {@html} is safe here.
	 */
	let { name, size = 18 }: { name: string; size?: number } = $props();

	const files = import.meta.glob('../../../assets/icons/strato/*.svg', {
		query: '?raw',
		import: 'default',
		eager: true
	}) as Record<string, string>;

	// $derived so a changed `name` prop re-resolves (svelte-check warning).
	const svg = $derived(files[`../../../assets/icons/strato/${name}.svg`] ?? '');
</script>

<span class="icon" style:width={`${size}px`} style:height={`${size}px`} aria-hidden="true">
	{#if svg}{@html svg}{/if}
</span>

<style>
	.icon {
		display: inline-block;
		flex: none;
	}
	.icon :global(svg) {
		width: 100%;
		height: 100%;
		display: block;
	}
</style>