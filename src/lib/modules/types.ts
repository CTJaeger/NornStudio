/**
 * Module contract v0 — the extensibility contract every Norn Studio feature
 * (built-in or third-party) implements.
 *
 * A module is a manifest plus lazily-loaded view component(s). The registry
 * ({@link ../registry}) discovers modules at startup; the Settings → Modules
 * menu renders enable/disable toggles and schema-driven config forms from the
 * manifest alone, so no feature UI is hardcoded into the shell.
 */
import type { Component } from 'svelte';

/** Where a module's view is hosted inside the app shell. */
export type ModuleSurface =
	/** Icon in the activity bar; view renders in the sidebar. */
	| 'sidebar'
	/** Full main-area view (settings, chat, welcome). */
	| 'main';

/** A single configurable setting declared by a module's schema. */
export interface ModuleSettingSchema {
	key: string;
	/** Human-readable label shown in the Modules config form. */
	label: string;
	type: 'string' | 'boolean' | 'number';
	/** Default used when the user has not configured a value. */
	default: string | boolean | number;
	/** Optional explanation shown under the control. */
	description?: string;
}

/** Everything the registry needs to know about a module — no code required. */
export interface ModuleManifest {
	/** Reverse-DNS unique id, e.g. `core.explorer`. */
	id: string;
	/** Display name (i18n key or literal). */
	name: string;
	version: string;
	description: string;
	surface: ModuleSurface;
	/** Inline SVG inner markup (no outer `<svg>`) for the activity-bar icon,
	 *  24x24 viewBox — the Strato grammar (assets/icons/strato). */
	icon: string;
	/** Active by default on first run; user can override in Settings → Modules. */
	defaultActive: boolean;
	/** Config form fields, rendered automatically by the Modules menu. */
	settingsSchema: ModuleSettingSchema[];
	/**
	 * Lazy view loader. Returns a Svelte 5 component rendered with the
	 * module's configured values. Kept async so heavy modules (editor,
	 * chat) never block startup.
	 */
	load: () => Promise<{ component: Component }>;
}