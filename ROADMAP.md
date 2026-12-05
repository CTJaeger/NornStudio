# AI Studio — Project Roadmap

> A fast, standalone desktop development environment that integrates AI agents and LLM models
> from multiple providers (Claude, OpenAI, Gemini, Ollama, remote llama.cpp/OpenAI-compatible
> endpoints) with GitHub as a first-class citizen.

**Status:** Plan approved at stack level (2026-12-05). Execution pending final go-ahead.

---

## Architecture Decisions (locked)

| Decision | Choice | Rationale |
|---|---|---|
| Core stack | **Tauri 2 + Rust** | Single native binary per platform; Rust backend compiled in; frontend bundled as static assets. **One app start loads everything** — no separate server/process. |
| Frontend | **Svelte 5 + TypeScript (strict)** | Minimal bundle, fast startup, lean UI without overload. |
| Editor | **CodeMirror 6** | Lightweight (~200 KB), tree-sitter highlighting, fits the "no overload" goal. |
| Packaging | Tauri bundler → `.deb`, `.AppImage`, `.rpm`, `.msi`, `.dmg` | Standalone on Windows, macOS, Linux. |
| API keys | OS keyring (`keyring` crate) | Never plaintext files; per-OS secure storage. |
| Provider model | Unified "provider bus" in Rust | Every model source (cloud API, local Ollama, remote llama.cpp host) is a registered provider behind one streaming/tool-call interface. Providers are in-app modules, never external services. |
| Extensibility | **Module system as core contract** | Every feature ships as a module with a manifest; users (and other devs) activate/configure modules in a Modules settings menu. See "Module System" below. |
| Theme | Follows `prefers-color-scheme` by default; manual override in Settings. | System default + user control. |
| Language | Follows `prefers-language` by default; manual override in Settings. | System default + user control. |

---

## Module System (extensibility contract)

Any developer can extend the studio by adding a module; users enable/disable and configure
them in **Settings → Modules**.

- **Module manifest** (`aistudio-module.json` / `module.toml`): id, name, version, entry
  points, required permissions (network, filesystem, keyring), and a **settings schema** —
  the Modules menu renders configuration forms from the schema automatically.
- **Two module layers:**
  - *Frontend module* (Svelte): registers views/panels (e.g. a chat panel, a PR review view).
  - *Backend module* (Rust): registers commands on the provider bus / git bus (e.g. a new
    model provider, a review agent). Loaded as a Tauri plugin crate.
- **Lifecycle:** bundled modules ship with the app; installed modules live in the user config
  dir. A module can be activated, deactivated, updated, or removed without restarting other
  modules; failures are isolated (a crashing module disables itself, never the app).
- **Permissions:** modules declare what they touch; activation prompts for anything beyond
  the declared baseline. Secrets always go through the keyring, never module-local plaintext.
- **Distribution path:** v1 = bundled modules only; later = install from folder / git repo /
  registry, with signature verification before enabling.

## Quality Gates (enforced every phase, per global standing rules)

- [ ] `cargo check` + `cargo clippy -- -D warnings` after every Rust change
- [ ] `cargo audit` / `cargo deny check` for supply-chain vulnerabilities
- [ ] `npm audit --audit-level=high` + committed lockfile (`npm ci` builds)
- [ ] Specialist agent review (security / performance / correctness) before each phase closes — not just linters
- [ ] `CHANGELOG.md` (Keep a Changelog) + SemVer from v0.1.0
- [ ] No `.unwrap()`/`.expect()` in network paths; rate limits and input validation on all IPC/HTTP boundaries

---

## Phase 0 — App Skeleton

- [x] `git init` + initial commit; repo hygiene (`.gitignore` for Tauri/Vite)
- [x] Tauri 2 project scaffold (Rust backend + Svelte 5 frontend, Vite, strict TS)
- [x] App shell layout: activity bar, sidebar, main panel, status bar — minimal, modern;
      views are registered through the module contract from day one (no hardcoded feature UI)
- [x] Module contract v0: manifest format + module registry in the app core;
      Settings → Modules menu (list, activate/deactivate, schema-driven config form)
- [x] Settings menu: theme (system/light/dark), language (system + list), persisted config
- [x] i18n scaffolding (EN first; structure ready for more locales)
- [x] File explorer: open folder/workspace, tree view
- [x] CodeMirror 6 editor tab: open file, syntax highlighting, dirty-state tracking
- [ ] Packaging smoke test: `tauri build` produces a working artifact on this platform

## Phase 1 — Provider Registry & Chat (MVP core)

- [ ] Provider bus abstraction in Rust: unified streaming chat interface (SSE/WebSocket);
      each provider ships as a bundled module using the module contract
- [ ] Providers: Anthropic (Claude), OpenAI, Google (Gemini), Ollama, generic OpenAI-compatible base URL (covers llama.cpp, LM Studio, remote hosts like gx10)
- [ ] API key storage in OS keyring; provider config UI (add/edit/test connection)
- [ ] Connection health check per provider (ping/list models)
- [ ] Chat panel: streaming responses, markdown rendering, model switcher per conversation
- [ ] Conversation persistence (local storage, per project)
- [ ] Token/cost awareness: per-response token counts, simple usage view
- [ ] Security review agent pass on the provider/network layer (input bounds, no secrets in logs)

## Phase 2 — GitHub Integration

- [ ] GitHub auth (PAT or `gh` CLI credential reuse; keyring-stored)
- [ ] Clone repository into workspace; open local clones as projects
- [ ] Git status/diff view inside the app (staged/unstaged, line diffs)
- [ ] Commit / push / pull via `git2` or shell git; branch switcher
- [ ] PR creation + review list via GitHub REST API
- [ ] Issues view (read + comment)
- [ ] Correctness + security agent review of all git/credential code paths

## Phase 3 — Agent Workflows

- [ ] Tool-use loop per provider (read file, write file, run command, search)
- [ ] Workspace-scoped agent actions with explicit user approval per action class
- [ ] **Specialist review agents** as built-in workflows: Security, Performance, Correctness,
      Vulnerability scan — any provider can execute them against a diff or file
- [ ] Audit pipeline integration: `cargo audit`, `clippy -D warnings`, `npm audit` results surfaced in-app
- [ ] Conversation memory + rewind checkpoints

## Long-Term Vision (post-MVP)

- [ ] MCP (Model Context Protocol) client support
- [ ] Multi-agent orchestration (planner → workers → reviewer chains)
- [ ] Codebase RAG / semantic search over open projects
- [ ] Local model lifecycle management (download, serve, monitor via Ollama/llama.cpp APIs)
- [ ] External module distribution: install from folder/git repo/registry, signature
      verification, module auto-update (extends the Phase 0 module contract)
- [ ] Media-generation lab hooks (image/video model endpoints as providers)
- [ ] Auto-update mechanism (Tauri updater)

---

## Working Agreements

- One phase at a time; pause and re-approve on architectural pivots (global rule §8).
- Version starts at `0.1.0` when Phase 0 closes; CHANGELOG updated per release.
- Every completed feature verified with a build check before marking `[x]`.