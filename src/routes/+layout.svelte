<script lang="ts">
/**
 * Root layout: loads global theme CSS and boots the settings store (theme
 * resolution + persistence) before the first paint of the shell.
 */
import { onMount } from 'svelte';
import { settings } from '../lib/stores/settings.svelte';
import '../app.css';

onMount(() => settings.init());
</script>

<slot />