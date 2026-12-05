/**
 * Minimal i18n: reactive translation lookup over the settings store.
 *
 * `t()` reads `settings.resolvedLanguage` (a rune-backed state), so any
 * component that calls it inside its template re-renders automatically when
 * the user changes the language. Unknown keys fall back to English, then to
 * the key itself — a missing string never breaks the UI.
 */
import { settings } from '../stores/settings.svelte';
import en from './locales/en';
import de from './locales/de';

type Dict = Record<string, string>;

const translations: Record<string, Dict> = { en, de };

/** Translates a key for the resolved locale, with English fallback. */
export function t(key: string): string {
	const dict: Dict = translations[settings.resolvedLanguage] ?? en;
	return dict[key] ?? key;
}