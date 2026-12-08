/**
 * Persistent application settings: theme, language, per-module activation and
 * module config values.
 *
 * Stored in localStorage (non-secret only — API keys will go through the OS
 * keyring via Rust in Phase 1, never here). The store owns theme resolution:
 * 'system' follows `prefers-color-scheme` live, 'light'/'dark' override it.
 */
// Kit 3 renamed $app/environment to $app/env (the old path is deprecated).
import { browser } from '$app/env';

export type ThemeMode = 'system' | 'light' | 'dark';
export type LanguageMode = 'system' | 'en' | 'de';

/** Persisted shape; extended (never broken) as settings are added. */
interface PersistedSettings {
	version: 1;
	theme: ThemeMode;
	language: LanguageMode;
	/** Global web-tools opt-out (Phase 1d): false removes web_search/web_fetch
	 *  from every conversation; the per-conversation toggle can only narrow
	 *  further, never re-enable past this. Default on. */
	webTools: boolean;
	/** Global command-tools opt-out (Phase 1f): false removes run_command
	 *  from every conversation (same narrowing rule as webTools). Default on. */
	commandTools: boolean;
	/** module id -> active */
	modules: Record<string, boolean>;
	/** module id -> { setting key -> value } */
	moduleConfig: Record<string, Record<string, string | boolean | number>>;
}

const STORAGE_KEY = 'ai-studio.settings';

function load(): PersistedSettings {
	const fallback: PersistedSettings = {
		version: 1,
		theme: 'system',
		language: 'system',
		webTools: true,
		commandTools: true,
		modules: {},
		moduleConfig: {}
	};
	if (!browser) return fallback;
	try {
		const raw = localStorage.getItem(STORAGE_KEY);
		if (!raw) return fallback;
		const parsed = JSON.parse(raw) as PersistedSettings;
		// Version gate: unknown shapes fall back instead of crashing the shell.
		if (parsed.version !== 1) return fallback;
		return { ...fallback, ...parsed };
	} catch {
		return fallback;
	}
}

class SettingsStore {
	theme = $state<PersistedSettings['theme']>('system');
	language = $state<PersistedSettings['language']>('system');
	webTools = $state<PersistedSettings['webTools']>(true);
	commandTools = $state<PersistedSettings['commandTools']>(true);
	modules = $state<Record<string, boolean>>({});
	moduleConfig = $state<Record<string, Record<string, string | boolean | number>>>({});

	/** Resolved theme after applying the 'system' override. */
	resolvedTheme = $state<'light' | 'dark'>('light');
	/** Resolved locale code after applying the 'system' override. */
	resolvedLanguage = $state<string>('en');

	private mediaQuery: MediaQueryList | null = null;

	/** Reads persisted state and subscribes to system theme changes. */
	init(): void {
		if (!browser) return;
		const s = load();
		this.theme = s.theme;
		this.language = s.language;
		this.webTools = s.webTools;
		this.commandTools = s.commandTools;
		this.modules = s.modules;
		this.moduleConfig = s.moduleConfig;

		this.mediaQuery = window.matchMedia('(prefers-color-scheme: dark)');
		this.mediaQuery.addEventListener('change', () => this.recompute());
		this.recompute();
	}

	private recompute(): void {
		this.resolvedTheme =
			this.theme === 'system' ? (this.mediaQuery?.matches ? 'dark' : 'light') : this.theme;
		// Document attribute drives the CSS custom-property theme (see app.css).
		document.documentElement.dataset.theme = this.resolvedTheme;

		this.resolvedLanguage =
			this.language === 'system'
				? (navigator.language.startsWith('de') ? 'de' : 'en')
				: this.language;
	}

	private persist(): void {
		if (!browser) return;
		const data: PersistedSettings = {
			version: 1,
			theme: this.theme,
			language: this.language,
			webTools: this.webTools,
			commandTools: this.commandTools,
			modules: this.modules,
			moduleConfig: this.moduleConfig
		};
		localStorage.setItem(STORAGE_KEY, JSON.stringify(data));
	}

	setTheme(mode: ThemeMode): void {
		this.theme = mode;
		this.recompute();
		this.persist();
	}

	setLanguage(mode: LanguageMode): void {
		this.language = mode;
		this.recompute();
		this.persist();
	}

	/** Global web-tools opt-out (Phase 1d). */
	setWebTools(on: boolean): void {
		this.webTools = on;
		this.persist();
	}

	/** Global command-tools opt-out (Phase 1f). */
	setCommandTools(on: boolean): void {
		this.commandTools = on;
		this.persist();
	}

	/** Module activation, defaulting to the manifest's defaultActive. */
	isActive(moduleId: string, defaultActive: boolean): boolean {
		return this.modules[moduleId] ?? defaultActive;
	}

	setModuleActive(moduleId: string, active: boolean, defaultActive: boolean): void {
		this.modules[moduleId] = active;
		this.persist();
	}

	getModuleValue(moduleId: string, key: string, fallback: string | boolean | number): string | boolean | number {
		return this.moduleConfig[moduleId]?.[key] ?? fallback;
	}

	setModuleValue(moduleId: string, key: string, value: string | boolean | number): void {
		const cfg = this.moduleConfig[moduleId] ?? {};
		cfg[key] = value;
		this.moduleConfig[moduleId] = cfg;
		this.persist();
	}
}

export const settings = new SettingsStore();