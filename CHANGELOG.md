# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.0] - 2026-12-06

### Added

- **Rules (Phase 1e)**: standing instructions now reach every model on every
  turn, from three scopes combined in order — **global** (a rules file in the
  app config dir, edited from the chat strip), **project** (`AGENTS.md` and
  `NORN.md` recognised at the opened workspace root) and **provider** (per-
  provider instructions on the provider record). Delivery is the system-
  prompt section of the provider bus: Anthropic `system` blocks (the billing
  block stays first), an OpenAI-compatible system message, Gemini
  `systemInstruction` — identical behaviour for every wire protocol.
- Rules are **always loaded** and stay out of Settings (user request
  2026-12-06): the chat strip shows a rules chip naming the active scopes,
  with a small menu for per-scope toggles, "disable all rules", and opening
  the global rules file in the built-in editor. Every source is size-capped
  (128 KiB) with an explicit truncation warning; rule files are only read
  from the configured scopes, with the `fs.rs` path-validation posture:
  symlinked rule files are refused (a cloned repo cannot point a scope at a
  file outside the workspace), and a source that cannot be read is reported
  as an error on the chip instead of being skipped silently.
- **CI pipeline** (GitHub Actions): every push to `develop`/`main` and every
  pull request runs the quality gates — `cargo fmt --check`, `clippy -D
  warnings`, `cargo test`, `cargo audit` (with the documented ignores from
  `src-tauri/audit.toml`), `svelte-check`, the frontend build and `npm audit`.
- **Branch model enforced**: `develop` is the integration branch and default
  branch; a CI job fails any pull request that does not target `develop`
  (release PRs `develop` → `main` are the only exception). Documented in the
  README and the pull request template.
- **Dependabot** (weekly): npm, cargo and GitHub Actions updates, landing as
  PRs against `develop`.

### Notes

- TypeScript stays pinned to `~6.0.3` (see 0.3.0 Notes): TypeScript 7.1 is
  expected to bring the API back and svelte-check is likely to follow, but
  there is no ETA (checked 2026-12-06). Availability is re-checked
  periodically; the pin is lifted once svelte-check supports TS 7.

## [0.3.0] - 2026-12-06

### Added

- Claude **subscription connect**: provider manager shows a "Connect
  subscription" button for Anthropic providers. It runs `claude setup-token`
  (Anthropic's supported subscription OAuth flow), captures the token inside
  Rust and stores it in the OS keyring or age vault; a "Subscription
  connected" badge comes from a new `key_present` IPC that reports secret
  presence only. The token never crosses IPC; manual token entry stays as
  fallback.
- `npm run dev:debug`: debugging is now mandatory for dev launches — WebKit
  remote inspector on 127.0.0.1:9998, `RUST_LOG=debug`, and all output teed to
  `/tmp/aistudio-dev.log` so errors stay readable after the terminal or
  session is gone (user requirement 2026-12-06).
- Chat status strip gained a **provider picker** (after the context details,
  styled as part of the strip); repoints the active conversation or the
  pre-conversation pick. "Connect subscription" is disabled once a secret
  exists (badge shows the state instead).
- **Strato icon set adopted** (user choice 2026-12-06): the app's icons now
  come from `assets/icons/strato` — activity bar, chat avatars (provider mark
  per assistant bubble), image chips and provider rows; two new icons
  (`user`, `image`) were drawn in the set's grammar. The five sample sets and
  their comparison page live in `assets/icons/` (design material belongs in
  `assets/`).
- **Per-conversation model switch**: providers can carry additional models
  (Anthropic ships the Claude family by default; existing Anthropic records
  are migrated on first start). The strip shows a second picker, and every
  assistant bubble is now stamped with the model that produced it.

### Changed

- **Renamed to Norn Studio** (user decision 2026-12-06): "AI Studio"
  collides with Google's product line. The name takes the Norns of Norse
  mythology — the weavers of fate, shaping what comes next; a studio is the
  workshop that makes. Meaning, candidate list and background live in
  `ABOUT.md`. All user-visible strings were renamed; internal identifiers
  (bundle id, keyring service prefix, localStorage keys, dev log path) stay
  on the old form on purpose so stored secrets and history survive.

### Fixed

- `static/favicon.png` still shipped the pre-prism icon artwork: the icon
  replacement commit updated the window/taskbar set (PNG/ICO/ICNS) correctly
  but wrote the old design into the web favicon; now the caret-prism sample.
- The chat top bar no longer shows an empty, unlabeled dropdown before the
  first conversation exists (it was the history switcher, misread as a broken
  provider picker): it now appears labeled once there are ≥2 conversations;
  provider selection moved to the status strip.
- **Secrets are finally persistent**: the `keyring` crate was compiled
  without backend features, so on Linux every key save landed in a
  per-process in-memory store and died with the app — the subscription
  token vanished on the next restart ("Anthropic provider requires an API
  key" on send, smoke test 2026-12-06). The Secret Service / native backends
  are now enabled (cross-platform), and backend detection probes with a real
  store-and-return round trip instead of trusting `Entry::new`. Stored
  secrets from before this fix need to be entered once more.
- **Subscription turns no longer 429**: Anthropic gates OAuth (subscription)
  `POST /v1/messages` on a billing-attribution system block — without it the
  API returns `rate_limit_error` even while quota remains (bisected
  2026-12-06; it is the only requirement, no special headers or URL flags
  needed). OAuth turns now carry an honest `x-anthropic-billing-header`
  block (`cc_entrypoint=norn`); API-key turns are unchanged.
- **The model picker lists only what the API provides**: a connection test
  (and the subscription connect) caches the backend's `/models` report on
  the provider record; Anthropic falls back to the Claude family list until
  the first test. The model typed in the provider settings is no longer
  appended to the list, so it never appears twice (user report
  2026-12-06).
- **Assistant avatars follow the answering provider**: each assistant turn
  is stamped with its provider and the Strato icon (per provider kind) is
  picked per message — switching providers mid-conversation used to repaint
  every older bubble with the newest provider's icon. The empty placeholder
  bubble also no longer shows next to the streaming bubble.

## [0.2.0] - 2026-12-06

### Added

- Anthropic provider accepts Claude **subscription** OAuth tokens: keys that
  are not `sk-ant-api…` are sent as `Authorization: Bearer`, API keys keep
  `x-api-key`.

### Changed

- Resizable sidebar: drag splitter between sidebar and main area (180–720 px,
  width persists).
- Unified control metrics: one `--control-h` token aligns buttons, selects and
  inputs; selects use `appearance: none` plus a wrapper-drawn arrow because
  WebKitGTK clips native select text at fixed heights and silently drops
  data-URI SVG backgrounds.
- Version reported by `app_info` and status bar: 0.2.0.

### Fixed

- Settings → Modules no longer lists the Settings module itself (it is always
  active).
- Collapsed select text was unreadable (clipped sliver) on WebKitGTK.
- Secret-storage status printed the raw i18n key `chat.vaultMode.*`: the Rust
  `StoreMode` serializes lowercase (`oskeyring`, `vaultfile`) while the
  locales and the frontend compared `osKeyring`/`vault_file`.

- Phase 1 chat core: provider bus in Rust (OpenAI-compatible incl. Ollama/
  llama.cpp/LM Studio, Anthropic, Gemini) with SSE streaming; streaming chat
  view with sanitized markdown (marked + DOMPurify), stop/cancel, and local
  image thumbnails opening the built-in viewer.
- Secret storage: OS keyring primary, `age`-encrypted vault fallback with
  master-password unlock (scrypt, armored file, 0600); keys never reach the
  frontend or logs.
- Provider manager: add/edit/delete providers, connection test (model list),
  per-provider key entry with vault-unlock prompt.
- Local-slot concurrency governor: at most 75% of a backend's configured
  parallel slots for our streams; status strip under the chat shows model,
  slot usage, governor cap, context-token estimate and a compaction hint.
- Conversation persistence (bounded local history) and chat entry point in
  the activity bar (chat is a main-surface module).

- Tauri 2 + SvelteKit 3 + TypeScript app shell ("AI Studio"), single-binary
  desktop app for Windows/macOS/Linux.
- Module contract v0: manifest format, registry, lazy view loading, and a
  Settings → Modules menu with activate/deactivate and schema-driven config
  forms. Built-in modules: Explorer, Chat (stub), Editor, Settings.
- App shell: activity bar, sidebar, main area, status bar; theme follows the
  system (`prefers-color-scheme`) with manual light/dark override; language
  follows the system with EN/DE override; both persisted.
- File explorer with native folder picker and lazy-loaded tree.
- CodeMirror 6 editor: tabs, syntax highlighting (TS/JS, JSON, Markdown,
  Rust, Python), dirty-state tracking, atomic save (Mod+S), theme sync.
- Rust IPC command modules (`commands/{app,fs}`): `app_info`, `list_dir`,
  `read_text_file`, `write_text_file` — path-validated, 5 MiB size caps,
  atomic temp+rename writes.
- `audit.toml` documenting allowed cargo-audit warnings with rationale and
  re-check triggers; `npm audit` clean.

### Changed

- SvelteKit upgraded 2.x → 3.5.0 (high-severity advisories in 2.x); config
  migrated from `svelte.config.js` (removed in Kit 3) into the Vite plugin;
  `tsconfig.json` extends `$app/tsconfig`; `$app/environment` → `$app/env`.

### Security

- CSP configured in `tauri.conf.json` (no wildcard origins).
- glib unsoundness RUSTSEC-2024-0429 resolved via toolchain update
  (rustup stable 1.93.1 → 1.100.1) and GTK-stack update (glib 0.22.11).

### Notes

- TypeScript deliberately pinned to `~6.0.3`: svelte-check crashes on
  TypeScript 7 (tested 2026-12-05). Unpin when svelte-check supports TS 7.

[Unreleased]: https://github.com/Test0rMaik/NornStudio/commits/main