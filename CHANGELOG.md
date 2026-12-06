# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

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

[Unreleased]: https://github.com/maik/AIStudio/commits/main