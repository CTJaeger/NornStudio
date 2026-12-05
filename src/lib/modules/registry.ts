/**
 * Module registry — the single place where modules (built-in now, installed
 * later) are registered and queried. The app shell renders exclusively from
 * this registry; nothing about individual features is hardcoded in views.
 */
import type { ModuleManifest } from './types';
import { settings } from '../stores/settings.svelte';

const modules = new Map<string, ModuleManifest>();
/** Views loaded per module id, cached after first activation. */
const loadedViews = new Map<string, Promise<{ component: unknown }>>();

/** Registers a module. Duplicate ids are rejected (first registration wins). */
export function registerModule(manifest: ModuleManifest): void {
	if (modules.has(manifest.id)) {
		console.warn(`[modules] duplicate module id ignored: ${manifest.id}`);
		return;
	}
	modules.set(manifest.id, manifest);
}

/** All registered modules, sorted by id for stable UI ordering. */
export function allModules(): ModuleManifest[] {
	return [...modules.values()].sort((a, b) => a.id.localeCompare(b.id));
}

/** Modules whose surface renders in the sidebar, active ones only. */
export function sidebarModules(): ModuleManifest[] {
	return allModules().filter(
		(m) => m.surface === 'sidebar' && settings.isActive(m.id, m.defaultActive)
	);
}

/** Activation state including the manifest default. */
export function isActive(manifest: ModuleManifest): boolean {
	return settings.isActive(manifest.id, manifest.defaultActive);
}

/**
 * Loads (and caches) a module's view component. Async so heavy modules never
 * block startup; callers render a placeholder while pending.
 */
export function loadView(manifest: ModuleManifest): Promise<{ component: unknown }> {
	let pending = loadedViews.get(manifest.id);
	if (!pending) {
		pending = manifest.load().catch((err: unknown) => {
			// Never cache a failed load: a transient error (or a bad module)
			// must not permanently kill the module for the session.
			loadedViews.delete(manifest.id);
			throw err;
		});
		loadedViews.set(manifest.id, pending);
	}
	return pending;
}