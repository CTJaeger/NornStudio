/**
 * Rules store (Phase 1e): which rule scopes are on, and the assembled-rules
 * report for the chat strip's chips.
 *
 * Rules are always loaded — they are not a Settings item. All scopes default
 * to enabled; the strip's rules menu holds
 * the only per-scope toggles. The report comes from Rust's `rules_report`,
 * which reads the exact sources the next turn will assemble, so the chips
 * never disagree with what the model receives.
 *
 * Provider instructions ride on the provider record (chat store); the global
 * rules file is ~/.agents/AGENTS.md (migrated once from the app config dir,
 * Phase 5) and is edited through the built-in editor or the Rules page.
 * Neither is stored here — only the toggles and the last report.
 */
import { browser } from '$app/env';
import { t } from '../i18n';
import {
	rulesReport,
	type RuleScopeReport,
	type RulesEnabled,
	type RulesReport
} from '../ipc';
import { saveLocal } from './storage';
import { ui } from './ui.svelte';

const RULES_KEY = 'ai-studio.rules';

const DEFAULT_ENABLED: RulesEnabled = { global: true, project: true, provider: true };

/** Loads persisted toggles, validating every field (stale/foreign data falls
 *  back to all-on instead of crashing — same posture as the chat store). */
function loadEnabled(): RulesEnabled {
	if (!browser) return { ...DEFAULT_ENABLED };
	try {
		const raw = localStorage.getItem(RULES_KEY);
		if (!raw) return { ...DEFAULT_ENABLED };
		const parsed = JSON.parse(raw) as Partial<RulesEnabled>;
		return {
			global: typeof parsed.global === 'boolean' ? parsed.global : true,
			project: typeof parsed.project === 'boolean' ? parsed.project : true,
			provider: typeof parsed.provider === 'boolean' ? parsed.provider : true
		};
	} catch {
		return { ...DEFAULT_ENABLED };
	}
}

class RulesStore {
	/** Per-scope toggles, persisted. All on by default: rules always load. */
	enabled = $state<RulesEnabled>(loadEnabled());

	/** Last assembled report (null until the first refresh or on IPC error). */
	report = $state<RulesReport | null>(null);

	/** True when the latest refresh attempt failed: the chips then show a
	 *  stale/missing cue instead of looking like "no rules active" — a
	 *  first-load failure must not be indistinguishable from rules being
	 *  off. */
	reportFailed = $state(false);

	/** Monotonic request counter: overlapping refreshes resolve latest-wins,
	 *  so a slow report for an earlier input change cannot overwrite a newer
	 *  one. */
	private refreshSeq = 0;

	/** True once the global-rules migration note has been shown this run. */
	private migrationAnnounced = false;

	private persist(): void {
		if (browser) saveLocal(RULES_KEY, JSON.stringify(this.enabled));
	}

	/** Toggles one scope; persists and refreshes the report. */
	setScope(scope: keyof RulesEnabled, on: boolean): void {
		this.enabled = { ...this.enabled, [scope]: on };
		this.persist();
	}

	/** One-click "disable all rules" for a clean turn (roadmap 1e). */
	disableAll(): void {
		this.enabled = { global: false, project: false, provider: false };
		this.persist();
	}

	/** Re-enables every scope. */
	enableAll(): void {
		this.enabled = { ...DEFAULT_ENABLED };
		this.persist();
	}

	/**
	 * Refreshes the report from Rust. Callers pass the current workspace root
	 * and the active provider's instructions — the same inputs `chat_stream`
	 * gets on the next turn.
	 */
	async refresh(workspacePath: string | null, providerInstructions: string | null): Promise<void> {
		const seq = ++this.refreshSeq;
		try {
			const report = await rulesReport(
				workspacePath,
				providerInstructions?.trim() ? providerInstructions : null,
				this.enabled
			);
			// A newer refresh started while this one was in flight: drop it.
			if (seq !== this.refreshSeq) return;
			this.report = report;
			this.reportFailed = false;
			// The one-time config-dir → ~/.agents/AGENTS.md move happened on
			// this (or an earlier) report: say so once per app run.
			if (report.global_migrated && !this.migrationAnnounced) {
				this.migrationAnnounced = true;
				ui.setStatus(t('rules.migrated'), 'ok');
			}
		} catch {
			// Keep the last good report: a transient IPC failure must not wipe
			// the chips. The next refresh replaces it. Flag
			// the failure so the UI can cue "state may be stale" instead of
			// looking like rules are simply off.
			if (seq === this.refreshSeq) this.reportFailed = true;
		}
	}

	/** Scopes actually contributing text right now (chip contents). */
	get activeScopes(): RuleScopeReport[] {
		return (this.report?.scopes ?? []).filter((s) => s.enabled && s.chars > 0);
	}

	/** True when any scope hit the size cap (the UI warns explicitly). */
	get anyTruncated(): boolean {
		return this.report?.truncated ?? false;
	}

	/** Scopes whose enabled source failed to read (corrupt, permissions,
	 *  symlink): they contribute nothing and the chip must warn, so a broken
	 *  rules file never looks like "rules simply off". */
	get failedScopes(): RuleScopeReport[] {
		return (this.report?.scopes ?? []).filter((s) => s.enabled && s.error !== null);
	}

	/** The read error of one scope, or null when it loaded / is off. */
	errorFor(scope: keyof RulesEnabled): string | null {
		return this.report?.scopes.find((s) => s.scope === scope)?.error ?? null;
	}
}

export const rules = new RulesStore();