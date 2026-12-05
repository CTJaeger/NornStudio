# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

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