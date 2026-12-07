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

/** Manifest content without the loader closure — the identity a re-registered
 *  module must keep to count as "the same module" (see registerModule). */
function manifestContent(manifest: ModuleManifest): string {
	const { load: _load, ...content } = manifest;
	return JSON.stringify(content);
}

/** Registers a module. A duplicate id with IDENTICAL content is a Vite HMR
 *  re-execution of the manifest module in dev (the registry Map outlives the
 *  hot update, so every builtin re-registers) — it replaces silently so the
 *  fresh closures stay usable. A duplicate id with DIFFERENT content is a
 *  real registration bug and keeps the warning. */
export function registerModule(manifest: ModuleManifest): void {
	const existing = modules.get(manifest.id);
	if (existing) {
		if (manifestContent(existing) === manifestContent(manifest)) {
			modules.set(manifest.id, manifest);
			return;
		}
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