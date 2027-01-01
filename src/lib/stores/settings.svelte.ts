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
export type ChatTextSize = 'small' | 'normal' | 'large' | 'xl';

/** The chat's type scale per text-size step; the CSS multiplies every chat
 *  font size by --chat-scale, so the hierarchy stays proportional. */
const CHAT_SCALES: Record<ChatTextSize, number> = {
	small: 0.85,
	normal: 1,
	large: 1.15,
	xl: 1.3
};

/** Persisted shape; extended (never broken) as settings are added. */
interface PersistedSettings {
	version: 1;
	theme: ThemeMode;
	language: LanguageMode;
	/** Global web-tools opt-out (Phase 1d): false removes web_search/web_fetch
	 *  from every conversation; the per-conversation toggle can only narrow
	 *  further, never re-enable past this. Default on. */
	webTools: boolean;
	/** System notifications while the window is in the background. */
	notifications: boolean;
	/** Global command-tools opt-out (Phase 1f): false removes run_command
	 *  from every conversation (same narrowing rule as webTools). Default on. */
	commandTools: boolean;
	/** Tell the model the host names of the user's ssh config. */
	sshTargets: boolean;
	/** Ask the release feed once a day at start whether a newer version exists. */
	updateCheck: boolean;
	/** Faults of the previewed page go to the model on their own. Default on;
	 *  the switch behind the preview's `!` sets the same value. */
	faultsToModel: boolean;
	/** Size of the chat's text; 'normal' keeps the design's 15px body. */
	chatTextSize: ChatTextSize;
	/** Answers may carry symbols: an emoji as each heading's icon. */
	answerSymbols: boolean;
	/** The chat as a narrower reading column with more air. */
	chatReading: boolean;
	/** The settled final report sits in a frame; off = plain text. */
	answerFrame: boolean;
	/** The fixed work base (0.33.0): new projects are created as
	 *  `<workBase>/<name>`. '' = not set; absolute paths only. */
	workBase: string;
	/** module id -> active */
	modules: Record<string, boolean>;
	/** module id -> { setting key -> value } */
	moduleConfig: Record<string, Record<string, string | boolean | number>>;
}

const STORAGE_KEY = 'ai-studio.settings';
/** Where the fault switch lived before it became a setting: read once as
 *  the value until the setting is written, then removed. */
const LEGACY_FAULTS_KEY = 'norn.preview.faultsToModel';

function legacyFaultsToModel(): boolean {
	if (!browser) return true;
	try {
		return localStorage.getItem(LEGACY_FAULTS_KEY) !== '0';
	} catch {
		return true;
	}
}

/** Settings writes are debounced (P3): a slider drag or a module toggle
 *  storm would otherwise hit localStorage on every keystroke-equivalent. */
const PERSIST_DEBOUNCE_MS = 250;

function fallbackSettings(): PersistedSettings {
	return {
		version: 1,
		theme: 'system',
		language: 'system',
		webTools: true,
		notifications: true,
		commandTools: true,
		sshTargets: true,
		updateCheck: true,
		faultsToModel: true,
		chatTextSize: 'normal',
		answerSymbols: true,
		chatReading: false,
		answerFrame: true,
		workBase: '',
		modules: {},
		moduleConfig: {}
	};
}

/** Unix absolute, a Windows drive path (D:\…) or a UNC path (\\server\…).
 *  Relative strings are never a work base — the picker only produces these. */
function isAbsolutePath(v: string): boolean {
	return (
		v.startsWith('/') || /^[A-Za-z]:[/\\]/.test(v) || v.startsWith('\\\\')
	);
}

// C9: validate every field on its own — one corrupt field (a hand-edited
// localStorage blob, an older write with a different shape) must not throw
// away the whole settings set, and an invalid field must never reach the
// UI as a malformed value.
function isTheme(v: unknown): v is ThemeMode {
	return v === 'system' || v === 'light' || v === 'dark';
}
function isLanguage(v: unknown): v is LanguageMode {
	return v === 'system' || v === 'en' || v === 'de';
}
function isChatTextSize(v: unknown): v is ChatTextSize {
	return v === 'small' || v === 'normal' || v === 'large' || v === 'xl';
}
function isFlagMap(v: unknown): v is Record<string, boolean> {
	if (typeof v !== 'object' || v === null || Array.isArray(v)) return false;
	return Object.values(v).every((x) => typeof x === 'boolean');
}
function isConfigMap(v: unknown): v is Record<string, Record<string, string | boolean | number>> {
	if (typeof v !== 'object' || v === null || Array.isArray(v)) return false;
	return Object.values(v).every(
		(cfg) =>
			typeof cfg === 'object' &&
			cfg !== null &&
			!Array.isArray(cfg) &&
			Object.values(cfg).every(
				(x) => typeof x === 'string' || typeof x === 'boolean' || typeof x === 'number'
			)
	);
}

function load(): PersistedSettings {
	// A user who turned the fault switch off before it was a setting keeps it off.
	const fallback = { ...fallbackSettings(), faultsToModel: legacyFaultsToModel() };
	if (!browser) return fallback;
	try {
		const raw = localStorage.getItem(STORAGE_KEY);
		if (!raw) return fallback;
		const parsed: unknown = JSON.parse(raw);
		if (typeof parsed !== 'object' || parsed === null) return fallback;
		const p = parsed as Record<string, unknown>;
		// Version gate: unknown shapes fall back instead of crashing the shell.
		if (p.version !== 1) return fallback;
		return {
			version: 1,
			theme: isTheme(p.theme) ? p.theme : fallback.theme,
			language: isLanguage(p.language) ? p.language : fallback.language,
			notifications:
				typeof p.notifications === 'boolean' ? p.notifications : fallback.notifications,
			webTools: typeof p.webTools === 'boolean' ? p.webTools : fallback.webTools,
			commandTools:
				typeof p.commandTools === 'boolean' ? p.commandTools : fallback.commandTools,
			sshTargets: typeof p.sshTargets === 'boolean' ? p.sshTargets : fallback.sshTargets,
			updateCheck: typeof p.updateCheck === 'boolean' ? p.updateCheck : fallback.updateCheck,
			faultsToModel:
				typeof p.faultsToModel === 'boolean' ? p.faultsToModel : fallback.faultsToModel,
			chatTextSize: isChatTextSize(p.chatTextSize) ? p.chatTextSize : fallback.chatTextSize,
			answerSymbols:
				typeof p.answerSymbols === 'boolean' ? p.answerSymbols : fallback.answerSymbols,
			chatReading: typeof p.chatReading === 'boolean' ? p.chatReading : fallback.chatReading,
			answerFrame:
				typeof p.answerFrame === 'boolean' ? p.answerFrame : fallback.answerFrame,
			workBase:
				typeof p.workBase === 'string' && (p.workBase === '' || isAbsolutePath(p.workBase))
					? p.workBase
					: fallback.workBase,
			modules: isFlagMap(p.modules) ? p.modules : fallback.modules,
			moduleConfig: isConfigMap(p.moduleConfig) ? p.moduleConfig : fallback.moduleConfig
		};
	} catch {
		return fallback;
	}
}

/** The persisted settings as they are at module load — the class fields and
 *  the pre-paint theme bootstrap below both read this, so one parse serves
 *  the whole startup path. */
const persisted = load();

/** Theme resolution without the store (the pre-paint bootstrap needs it
 *  before any instance state exists). */
function resolveThemeNow(mode: ThemeMode): 'light' | 'dark' {
	return mode === 'system'
		? window.matchMedia('(prefers-color-scheme: dark)').matches
			? 'dark'
			: 'light'
		: mode;
}

/** Language resolution without the store, for the first render: starting at
 *  'en' and resolving only in init() showed a German setup in English for
 *  one frame. */
function resolveLanguageNow(mode: PersistedSettings['language']): string {
	return mode === 'system' ? (navigator.language.startsWith('de') ? 'de' : 'en') : mode;
}

class SettingsStore {
	theme = $state<PersistedSettings['theme']>(persisted.theme);
	language = $state<PersistedSettings['language']>(persisted.language);
	notifications = $state<PersistedSettings['notifications']>(persisted.notifications);
	webTools = $state<PersistedSettings['webTools']>(persisted.webTools);
	commandTools = $state<PersistedSettings['commandTools']>(persisted.commandTools);
	sshTargets = $state<PersistedSettings['sshTargets']>(persisted.sshTargets);
	updateCheck = $state<PersistedSettings['updateCheck']>(persisted.updateCheck);
	faultsToModel = $state<PersistedSettings['faultsToModel']>(persisted.faultsToModel);
	chatTextSize = $state<PersistedSettings['chatTextSize']>(persisted.chatTextSize);
	answerSymbols = $state<PersistedSettings['answerSymbols']>(persisted.answerSymbols);
	chatReading = $state<PersistedSettings['chatReading']>(persisted.chatReading);
	answerFrame = $state<PersistedSettings['answerFrame']>(persisted.answerFrame);
	workBase = $state<string>(persisted.workBase);
	/** Save indicator for the settings header: 'saving' while a debounced
	 *  write is queued, 'saved' once it has landed, 'failed' when the write
	 *  was refused (quota). Plain state flips in the existing setters —
	 *  never an effect, so nothing can re-trigger. */
	saveState = $state<'saved' | 'saving' | 'failed'>('saved');
	modules = $state<Record<string, boolean>>(persisted.modules);
	moduleConfig = $state<Record<string, Record<string, string | boolean | number>>>(
		persisted.moduleConfig
	);

	/** Resolved theme after applying the 'system' override; starts at the
	 *  pre-paint bootstrap value so the first render never disagrees with
	 *  the document attribute. */
	resolvedTheme = $state<'light' | 'dark'>(browser ? resolveThemeNow(persisted.theme) : 'light');
	/** Resolved locale code after applying the 'system' override. */
	resolvedLanguage = $state<string>(browser ? resolveLanguageNow(persisted.language) : 'en');

	private mediaQuery: MediaQueryList | null = null;
	/** Pending debounced write (P3); null when nothing is queued. */
	private persistTimer: ReturnType<typeof setTimeout> | null = null;
	/** External (MCP) config writes queued or running; the header indicator
	 *  must not claim 'saved' while one of them is outstanding. */
	private externalWrites = 0;
	/** The last localStorage write failed (quota): a later external write
	 *  landing must not mask that — the indicator stays 'failed' until a
	 *  settings write actually succeeds again. */
	private persistFailed = false;

	/** Reads persisted state and subscribes to system theme changes. */
	init(): void {
		if (!browser) return;
		this.mediaQuery = window.matchMedia('(prefers-color-scheme: dark)');
		this.mediaQuery.addEventListener('change', () => this.recompute());
		this.recompute();
	}

	private recompute(): void {
		this.resolvedTheme =
			this.theme === 'system' ? (this.mediaQuery?.matches ? 'dark' : 'light') : this.theme;
		// Document attribute drives the CSS custom-property theme (see app.css).
		document.documentElement.dataset.theme = this.resolvedTheme;
		// The chat's font sizes multiply this (see ChatView.svelte).
		document.documentElement.style.setProperty(
			'--chat-scale',
			String(CHAT_SCALES[this.chatTextSize])
		);

		this.resolvedLanguage = resolveLanguageNow(this.language);
	}

	/** Queues a debounced write (P3): settings changes are cheap state flips
	 *  that must not each cost a localStorage serialisation. */
	private persist(): void {
		if (!browser) return;
		if (this.persistTimer) clearTimeout(this.persistTimer);
		this.saveState = 'saving';
		this.persistTimer = setTimeout(() => {
			this.persistTimer = null;
			this.writePersist();
		}, PERSIST_DEBOUNCE_MS);
	}

	/** The MCP pane registers a pending config write so the header indicator
	 *  never claims 'saved' while it is queued or running. */
	beginExternalWrite(): void {
		this.externalWrites++;
		this.saveState = 'saving';
	}

	/** Ends one external write; the indicator falls back to 'saved' only
	 *  when nothing else (store timer or another external write) is pending. */
	endExternalWrite(ok: boolean): void {
		this.externalWrites = Math.max(0, this.externalWrites - 1);
		if (!ok || this.persistFailed) {
			this.saveState = 'failed';
			return;
		}
		this.saveState =
			this.persistTimer !== null || this.externalWrites > 0 ? 'saving' : 'saved';
	}

	/** Writes any queued settings change out right now (pagehide flush). */
	flushPersist(): void {
		if (this.persistTimer === null) return;
		clearTimeout(this.persistTimer);
		this.persistTimer = null;
		this.writePersist();
	}

	private writePersist(): void {
		if (!browser) return;
		const data: PersistedSettings = {
			version: 1,
			theme: this.theme,
			language: this.language,
			webTools: this.webTools,
			notifications: this.notifications,
			commandTools: this.commandTools,
			sshTargets: this.sshTargets,
			updateCheck: this.updateCheck,
			faultsToModel: this.faultsToModel,
			chatTextSize: this.chatTextSize,
			answerSymbols: this.answerSymbols,
			chatReading: this.chatReading,
			answerFrame: this.answerFrame,
			workBase: this.workBase,
			modules: this.modules,
			moduleConfig: this.moduleConfig
		};
		try {
			localStorage.setItem(STORAGE_KEY, JSON.stringify(data));
			localStorage.removeItem(LEGACY_FAULTS_KEY);
			this.persistFailed = false;
			// An MCP write still queued keeps the indicator at 'saving'.
			this.saveState = this.externalWrites > 0 ? 'saving' : 'saved';
		} catch (err) {
			// C14: a full quota must not throw into the caller's click handler;
			// settings stay in memory for this session, the header shows the
			// failure instead of claiming success, and the dev log keeps it.
			console.warn('[settings] could not persist (quota?):', err);
			this.persistFailed = true;
			this.saveState = 'failed';
		}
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
	setNotifications(on: boolean): void {
		this.notifications = on;
		this.persist();
	}
	setWebTools(on: boolean): void {
		this.webTools = on;
		this.persist();
	}

	setFaultsToModel(on: boolean): void {
		this.faultsToModel = on;
		this.persist();
	}

	/** Global command-tools opt-out (Phase 1f). */
	setCommandTools(on: boolean): void {
		this.commandTools = on;
		this.persist();
	}

	setAnswerSymbols(on: boolean): void {
		this.answerSymbols = on;
		this.persist();
	}

	setSshTargets(on: boolean): void {
		this.sshTargets = on;
		this.persist();
	}

	setUpdateCheck(on: boolean): void {
		this.updateCheck = on;
		this.persist();
	}

	setChatReading(on: boolean): void {
		this.chatReading = on;
		this.persist();
	}

	setAnswerFrame(on: boolean): void {
		this.answerFrame = on;
		this.persist();
	}

	/** Size of the chat's text; applies live through --chat-scale. */
	setChatTextSize(size: ChatTextSize): void {
		this.chatTextSize = size;
		this.recompute();
		this.persist();
	}

	/** The fixed work base for new projects; '' clears it. Relative paths
	 *  are refused — they would make every later creation fail. */
	setWorkBase(path: string): void {
		if (path !== '' && !isAbsolutePath(path)) return;
		this.workBase = path;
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

// C5: the theme attribute must be on the document BEFORE the first paint,
// otherwise a dark-mode user gets a white flash while the shell boots. The
// module scope runs when the bundle loads, ahead of any component render;
// `init()` later re-applies it with the live media query attached.
if (browser) {
	document.documentElement.dataset.theme = resolveThemeNow(persisted.theme);
	// Same reason as the theme: the saved text size must be right before the
	// first paint, or the chat flashes at the wrong size on every start.
	document.documentElement.style.setProperty(
		'--chat-scale',
		String(CHAT_SCALES[persisted.chatTextSize])
	);
	// A debounced write queued a few ms before a fast close must not be lost.
	window.addEventListener('pagehide', () => settings.flushPersist());
}