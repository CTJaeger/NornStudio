<script lang="ts">
/**
 * Root layout: loads global theme CSS and boots the settings store (theme
 * resolution + persistence) before the first paint of the shell.
 */
import { onMount } from 'svelte';
import { settings } from '../lib/stores/settings.svelte';
import '../app.css';

onMount(() => settings.init());

/** A file dropped beside a drop target must not replace the app's page. */
function keepPage(e: DragEvent): void {
	if (e.dataTransfer?.types.includes('Files')) e.preventDefault();
}
</script>

<svelte:window ondragover={keepPage} ondrop={keepPage} />

<slot />