# Norn Studio — Project Roadmap

> A fast, standalone desktop development environment that integrates AI agents and LLM models
> from multiple providers (Claude, OpenAI, Gemini, Ollama, remote llama.cpp/OpenAI-compatible
> endpoints) with GitHub as a first-class citizen.

**Status:** Phases 0 through 5 shipped through 0.29.0 (2026-12-10). The
0.30.x agent-UX batch (decision cards, mid-turn message queue, ComfyUI image
generation) and the 0.31.0 work-surface batch (targeted file edits, change
review with the project summary rail, terminal and web preview panels, MCP
servers, the project session tree, programs started from chat) shipped
through 0.31.0 (2026-12-12); the 0.32.0 settings rework, the 0.33.0
fixed work base, and the 0.34.0 context guard follow on develop. What is
left of the plan lives in the Long-Term Vision below.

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
- [x] Packaging smoke test: `tauri build` produces a working artifact on this platform
      (.deb 2.8 MB, .rpm, .AppImage 83 MB, pacman tar.gz — 2026-12-05)

## Phase 1 — Provider Registry & Chat (MVP core)

- [x] Provider bus abstraction in Rust: unified streaming chat interface (SSE);
      wire protocols ship as Rust modules (`providers/{openai_compat,anthropic,gemini}`)
- [x] Providers: Anthropic (Claude), Google (Gemini), generic OpenAI-compatible base URL
      (covers OpenAI, Ollama, llama.cpp, LM Studio, remote hosts like gx10)
- [x] API key storage: OS keyring primary, `age`-encrypted vault fallback (master password);
      provider config UI (add/edit/delete/test connection, key entry)
- [x] Connection health check per provider (list models via stored key)
- [x] Chat panel (main surface): streaming responses, sanitized markdown rendering,
      per-conversation provider/model
- [x] Conversation persistence (local storage, bounded history)
- [x] In-chat images: generated/received images render as **thumbnails** in the
      conversation; clicking one opens the built-in viewer (`core.imageviewer`,
      already shipped) at full size with zoom — users never leave the studio
      to look at an image (0.7.0, 2026-12-07 — thumbnail chips at double size,
      click opens the viewer; pasting a path into the user's own message works
      too; verified in the running app)
- [x] Token awareness: per-response token counts (when the backend reports them),
      usage shown in the status strip
- [x] **Context awareness & auto-compaction — ALL providers** (user addition
      2026-12-06: the local-LLM context point applies everywhere, so compaction
      can be identified and started at the right time, before the context is
      full and stops working) (0.5.0, 2026-12-06):
      - [x] context window per provider/model: user override field + heuristic
        table for the official endpoints (Anthropic 200k, Gemini 1M, OpenAI by
        model family — only for `api.openai.com` itself) + local-server
        detection (llama.cpp `/props` `default_generation_settings.n_ctx` /
        `total_slots`, Ollama `/api/show` context length)
      - [x] calibrated estimate: backend-reported `input_tokens` as the anchor,
        chars/4 for the delta since (replaces the fixed 64k hint)
      - [x] status strip shows `estimate / window` with a fill percentage
      - [x] **auto-compact (model summary, automatic + visible)**: at ~80% of
        the window, a compaction turn summarizes the history; the summary
        replaces the old messages (recent turns kept), the conversation shows
        it as a distinct "compacted context" bubble, a status message reports
        it; per-conversation opt-out; on failure the history is untouched and
        the turn proceeds with an error shown
- [x] **Local-model slot awareness** (local LLMs like the gx10 box):
      - [x] detect the server's parallel-slot capacity where the backend exposes
        it (llama.cpp `/props` `total_slots`; Ollama exposes none — manual stays)
        on provider test-connection, cached on the provider record; the manual
        `slots_total` field remains the override (0.5.0)
      - [x] concurrency governor: our requests use at most **75% of the configured
        slots**, leaving headroom so other processes can run in parallel
      - [x] **status strip under the chat**: active model, slot usage (in-flight/total),
        governor cap, context estimate vs. window and the auto-compaction controls
- [x] **Always-visible activity status** (user request 2026-12-06): a long
      operation must never look like a freeze — while anything runs (provider
      probe/test, compaction, streaming, later agent tasks) the app shows a
      persistent "working" signal naming what is happening (status-bar
      indicator + the strip), cleared when it finishes; generalises the
      Phase 3 running-agents note to every operation (0.5.0, 2026-12-07)
- [x] Claude **subscription connect** button: `claude setup-token` flow driven
      from the provider manager, token stored in Rust (keyring/vault), presence
      badge; manual token entry stays as fallback (0.3.0, 2026-12-06)
- [x] Debug-mandatory dev launch: `npm run dev:debug` (WebKit inspector 9998,
      `RUST_LOG=debug`, tee to /tmp/aistudio-dev.log) (0.3.0, 2026-12-06)
- [x] Security review agent pass on the provider/network layer (input bounds, no secrets in logs) (0.5.0, 2026-12-07)

## Phase 1b — Local AI Tools Discovery (module `core.tools`)

Auto-discover AI tools running on the local machine or LAN and offer them to the
environment with one click, so local capabilities (text, image, audio) are found
and used naturally instead of hand-configured.

- [x] **Discovery scanner** (Rust): probe known endpoints for well-known tools —
      Ollama (`/api/tags`), llama.cpp server (`/props`, models via `/v1/models`),
      LM Studio / any OpenAI-compatible server (`/v1/models`), ComfyUI
      (`/system_stats`), AUTOMATIC1111/Forge (`/sdapi/v1/options`), Imagination
      Studio (`/api/state`, incl. its host-allow + access-key gates) — plus the
      user-registered probe list (0.6.0, 2026-12-07; the ComfyUI and
      Imagination Studio response shapes were verified against live servers)
- [x] **Local AI Tools panel** (mirrors the familiar tools-picker UX): one row per
      detected tool with live **Connected** status, the models it serves, a
      **Use** action, and a **+ Register Tool** form for custom endpoints
      (name, base URL, API flavor) (0.6.0, 2026-12-07)
- [x] Detected tools feed the provider bus directly: a discovered Ollama/llama.cpp/
      LM Studio endpoint becomes a usable text provider via "Use in chat"
      (openai_compat record, model list carried over, key through the provider
      keyring flow); image/audio tools (ComfyUI, A1111, Imagination Studio) are
      discovered and reported as capabilities — consumption by the
      skills/agent layer lands in Phase 3 (0.6.0, 2026-12-07)
- [x] Re-scan on demand + optional background rescan (new tool appears without restart);
      results cached with last-seen timestamps (Rescan button, module settings
      "scan when opened" / "auto-rescan every minute while open", persisted
      last-seen stamps) (0.6.0, 2026-12-07)
- [x] Privacy: scanning is LAN-local only (no external telemetry) — localhost
      default ports plus user-registered URLs, never a subnet sweep; probes
      carry no credentials and follow no redirects; registered tools' keys go
      through the OS keyring like all other providers (0.6.0, 2026-12-07)
- [x] Security review of the scanner: probe timeouts (2 s connect / 4 s per
      probe, 8 s overall per candidate), no request amplification (one GET
      per endpoint, one follow-up models fetch for identified servers,
      bounded concurrency, no redirects, no credentials), user-confirmed
      registration of arbitrary URLs (0.6.0, 2026-12-07)

## Phase 1c — Skills Module (model-agnostic context)

A module that lets users load **external Skills** — reusable instruction/capability
packages — and use them with **whatever model is active**, cloud or local.

- [x] Skill format: Markdown file with YAML frontmatter (`name`, `description`,
      optional `group`/`tags`); a skill may also be a directory containing `SKILL.md`
      (verified 2026-12-07: flat frontmatter parser — no YAML dependency; loose files
      need a `name` to count as a skill, `SKILL.md` falls back to the directory name)
- [x] Skill sources: user adds **directories** (scanned for skill files) or **single
      files**; sources managed in the module's settings (schema-driven list)
      (deviation: the settings schema has no list type — sources are managed in the
      library view itself via add-directory/add-file, persisted in the Rust registry)
- [x] **Library layout (main-area view):** skill library with a group navigation rail
      (left) and the skill list (right) — built for overview, not a flat dump
- [x] **Topic groups:** skills are grouped by topic; group comes from the frontmatter
      `group` field, falling back to the containing folder name (so `skills/writing/*.md`
      groups as "writing"); an "Ungrouped" bucket catches the rest. Groups are
      collapsible, show active/total counts, and can be **toggled as a whole**
      (enable/disable all skills in a group) in addition to per-skill toggles
- [x] Library extras: search/filter by name+description, per-skill preview pane,
      sort by group/name
- [x] Registry: per-skill **activate/deactivate toggle** (persisted); disabled skills
      never reach a model (batch toggles; default-on per the rules precedent)
- [x] **Deletion sync:** on rescan (manual button + automatic on app start — the
      chat view's `/name` picker preload is the single startup scan, a duplicate
      shell scan was removed 2026-12-08; FS-watcher via `notify` crate stays
      deferred per user decision 2026-12-08), skills whose source file no
      longer exists are removed from the registry automatically — no stale
      entries (pruning skips entries under uncleanly-scanned sources, so a
      transient failure never re-enables them)
- [x] Model-agnostic delivery: enabled skills are exposed to the provider bus and
      injected into the active model's context (system-prompt section or skill tool
      call) — identical behavior for Claude/OpenAI/Gemini/Ollama/local
      (final shape before release: explicit `/name` invocation in the chat
      composer; the invoked skill — or one of its reference documents, the
      Markdown files beside its `SKILL.md`, loadable under names derived from
      their file names — is assembled as the system-prompt section appended
      after the rules section; the per-skill toggle gates `/name` resolution
      as available/hidden; auto-injection of enabled skills was removed)
- [x] UI: module `core.skills` — main-area library view (group rail + list + preview),
      add-directory / add-file buttons, rescan; activity-bar entry opens it
- [x] Rust: `commands/skills.rs` (scan, frontmatter parse, source management) with the
      same path-validation + size-cap posture as `commands/fs.rs` (plus the rules.rs
      read posture: bounded reads, O_NONBLOCK, symlink-escape guard, atomic registry
      writes under a command mutex)

## Phase 1d — Web Access (default on)

Local models only know their training data; the user wants the internet
reachable from chat without extra setup ("must be usable by default",
2026-12-06). The studio ships its own fetch/search capability on the provider
bus — no external service, no API keys.

- [x] **Web tool on the provider bus** (Rust, `commands/web.rs`):
      `web_search` (keyless DuckDuckGo HTML endpoint — user decision
      2026-12-07; the endpoint challenges some networks, and the tool then
      degrades to a retry/fetch hint the model can act on — confirmed as the
      final fallback posture on 2026-12-08: no configurable endpoint, no
      keyed API) and `web_fetch`
      (page → markdown-ish text via `scraper` + own extractor), with the same
      size-cap/timeout posture as `commands/fs.rs` *(live smoke test
      `cargo test --lib web_live -- --ignored` verified fetch end-to-end)*
- [x] **Tool-call loop per wire protocol**: Anthropic tool use, OpenAI
      `tools`, and llama.cpp server tool calls (gx10 jinja template) so the
      model can decide to look things up; results re-enter the turn as tool
      results *(the loop plumbing itself landed in 0.7.0 for the workspace
      file tools — openai_compat + anthropic map, bounded rounds, results
      re-enter as tool messages; 1d reuses it for the web tools; the gx10
      jinja template path live-verified 2026-12-08: models on gx10 llama.cpp
      issued web_fetch and run_command calls that the loop dispatched and the
      user confirmed working)*
- [x] **Default on for every provider**, with a per-conversation toggle in
      the composer bar (next to auto-compact) and an explicit opt-out in
      Settings; Rust fails closed — the frontend computes the flag, an
      absent flag means no web tools
- [x] **Citations**: URLs named in an answer render as host chips under the
      bubble; the tool descriptions instruct the model to cite
      fetched/searched URLs and never invent them. Chip click opens the URL
      in the default browser through `open_external_url`, which runs the
      SAME outbound guard as fetch before handing the URL to the desktop
      environment (user decision 2026-12-08: guarded opener over
      copy-on-click; no capability widening — the guard lives in our own
      command)
- [x] **Safety**: outbound URL guard (http/https only, no embedded
      credentials, DNS-resolved and every answer checked against
      loopback/private/link-local/CGNAT/metadata/documentation/multicast/
      reserved space — the chosen address is PINNED on the connection,
      closing the rebind window), manual redirects capped at 3 with every
      hop re-guarded, download/text/result caps, request timeout, no cookie
      store, no auth leakage
- [x] Security review pass on the web module before it ships (global rule §5)
      (2026-12-08: no HIGH findings — SSRF guard, DNS pinning, per-hop
      re-guard, caps and parse isolation all confirmed sound; two MEDIUMs
      fixed: page-supplied title/URL head fields now capped at 1 KiB, and
      guard-time DNS resolution got a 10 s timeout)

## Phase 1e — Rules (global / project / provider instructions)

Chat currently sends raw messages only — no instruction context is picked
up anywhere (verified 2026-12-06). Rules close that gap: standing
instructions the model must see on every turn, scoped like the user
expects from their agent tools.

- [x] **Three scopes**, combined in order (later wins on conflict, all are
      sent): **global** (user-level rules file in the app config dir, edited
      from the chat strip — the user moved it out of Settings 2026-12-06:
      rules are always loaded), **project** (`AGENTS.md` recognized as the
      emerging cross-tool standard, plus `NORN.md`), **provider** (per-provider
      instructions on the provider record, e.g. "answer in this model's house
      style")
- [x] **Delivery** is the Phase 1c injection path, seeded here: rules become a
      system-prompt section on the provider bus, identical behavior for
      Anthropic/OpenAI-compat/Gemini/Ollama (Anthropic `system` blocks — the
      billing block stays first; OpenAI-compat gets a leading system message;
      Gemini a `systemInstruction` field)
- [x] **Discovery & visibility**: project rules are detected on workspace
      open; the chat strip shows which rule scopes are active (chips). Per the
      user (2026-12-06) there is no Settings surface — the strip's rules menu
      is the only control point
- [x] **Controls**: per-scope enable/disable toggles (persisted), size caps
      (128 KiB per source) with an explicit warning when rules are truncated,
      and a one-click "disable all rules" for a clean turn
- [x] Rust: rule-file loading in `commands/rules.rs` with the same
      path-validation + size-cap posture as `commands/fs.rs`; no rule file is
      ever read from outside configured scopes
- [x] Injection mechanism shipped with 1e (Phase 1c can reuse it for skills);
      project scope becomes most useful once Phase 2 workspaces exist, but
      ships with plain folders first

## Phase 1f — Command Tooling (shell on the provider bus)

Chat can read/write files inside the workspace (0.7.0) but cannot run any
command — the model cannot curl an endpoint, run a build, or check git state.
A `run_command` tool closes that gap: curl and other shell commands used
directly from chat, under explicit user control.

- [x] **`run_command` tool on the provider bus** (Rust, `commands/exec.rs`):
      argv-form execution (no shell-string interpolation), stdout/stderr
      captured and re-entering the turn as a tool result; rides the 0.7.0 tool
      loop (openai_compat + anthropic), gemini wire format stays tools-less
      for now — shipped 0.10.0 (2026-12-08)
- [x] **Explicit user approval**: the bubble shows the exact argv + cwd before
      execution; allow/deny per command, with an opt-in "always allow this
      command" per conversation (exact-argv match only) — never a silent
      blanket allow; approval timeout auto-denies, Stop kills the wait
- [x] **Safety posture**: 64 KiB cap per output stream + 30 s timeout with
      kill, cwd = workspace root (home directory when no folder is open —
      the approval card shows the exact cwd per command), child environment
      filtered to an allowlist (no parent secrets), stdin null, no PTY,
      control/bidi/zero-width characters refused in argv (card fidelity)
- [x] **curl and friends work out of the box** — argv-form + PATH is exactly
      that; note: a child process's own network traffic is the user's
      activity under their approval (the 1d URL guard applies to web_fetch,
      it cannot be imposed on arbitrary binaries)
- [x] Security review pass before it ships (global rule §5): no criticals or
      warnings; the one medium (approval-card display spoofing via collapsible
      whitespace / invisible characters) fixed — one quoted line per argument
      plus control/bidi/zero-width chars refused in argv; this closes the
      Phase 3 "run command" tool-loop item

## Phase 1g — Chat attachments: clipboard screenshots & file upload

Chat content is a plain string end to end (frontend store, `ChatMessage`,
persistence); the only pictures today are local-file references rendered as
thumbnail chips. There is no way to get a screenshot or a file INTO a turn.
Attachments close that gap for every provider/model that supports vision or
text input, and say so honestly where it does not.

Inputs (all three, because webview paste/drop support differs per platform):

- [x] **Paste**: Ctrl/Cmd+V in the chat input; webview paste event carries the
      image where the platform provides it, otherwise read the clipboard
      natively (arboard `read_image` via a Rust command) — plus an explicit
      "screenshot" button as the always-working fallback
- [x] **Attach button**: native file dialog (multi-select) on the composer
- [x] **Drag & drop**: Tauri window drag-drop events (OS paths; webview
      `File.path` is unreliable) dropped onto the chat pane

Pipeline:

- [x] Attachment model on the composer: chip row (thumbnail for images,
      name+size for files), remove button; payloads capped BEFORE they reach
      IPC (image ≤ 8 MiB, file ≤ 2 MiB, inline text ≤ 256 KiB), mime
      allowlist; dialog/drop paths read through `readImageFile`
- [x] `ChatMessage` (Rust) + frontend message shape gain an optional
      `attachments` list (serde default; persistence validator accepts and
      sanitizes it); payloads never logged, never in error strings
- [x] Wire mapping per provider, gated by a capability table (static known
      vision models + a per-provider override; no auto-probe in this phase):
      anthropic image blocks (png/jpeg/webp/gif), PDF `document` blocks
      (≤ 8 MiB — the API's document type), text blocks; openai_compat
      `image_url` data URLs (this is the llama.cpp/qwen vision path), gemini
      `inline_data` parts; text files inline as fenced, named blocks
      everywhere. The composer's kind detection decides what ships: images,
      PDFs (anthropic only this phase), plain text
- [x] Unsupported model: image attach skipped with a visible status reason,
      and a clear backend error if attachments ever reach a provider without
      vision — never a silent drop
- [x] Token awareness: attachment bytes join the context estimate and the
      auto-compaction budget (base64 len / 4); compaction drops old
      attachments, keeps their text
- [x] Persistence without blowing the localStorage quota: images persist as
      the downscaled payload (≤ 1024 px JPEG — still usable as vision input),
      small text files inline, larger files (PDFs) as name+size placeholder
      chips (data stripped on disk, kept in memory for the session)
- [x] Conversation render: sent attachments as thumbnail chips above the
      message text
- [x] i18n en/de; gates green; tests: per-provider wire fixtures, cap and mime
      refusals, persistence round-trip
- [x] Version bump for the phase (0.19.0)

Live test target: the gx10 llama.cpp qwen4 vision model (paste a screenshot,
the turn describes it); unsupported-model notice on a text-only model.

Out of scope here: provider file APIs (OpenAI `/v1/files`), PDFs to providers
without a native document type, binary office formats (.docx/.xlsx — they
need client-side text extraction, a job of their own), audio/video uploads,
clipboard WRITE, automatic vision probing.

## Phase 2 — GitHub Integration

Planned 2026-12-08 with the planner agent; approved by the user the same
day (start 2a; no force-push ever, pull merges; GHE = one base-URL setting).
Decisions: git2 crate as the engine (shell git only as a read-only `gh`
discovery probe); hand-rolled reqwest REST for GitHub (~8 endpoints, GHE via
base-URL setting); credentials in the existing vault (provider `github`,
token never crosses IPC); module split `core.git` (local, standalone) +
`core.github` (auth/remote); commit graph as hand-rolled SVG + TS lane
algorithm; clone discovery-first (repo list one-click into the open
workspace, existing clones in recent folders offered as "open").
User-facing additions: git status in the folder pane (per-file markers +
branch header, live via the watcher channel) and a graphical repository
page (commit bubbles with attached PR/issue discussion).
Kept extras: credential health probe, tags/releases in graph, per-file
history (lite). Deferred: blame, stash, hooks, CI-status-per-commit, remote
management, conflict-resolution UI, LFS/submodules (detected + reported,
never silent); chat-agent git tools wait for Phase 3 (tool loop ready).

### 2a — Local git core + explorer status (read-only) · 0.11.0
- [x] Rust `commands/git.rs`: `git_status(path)` — branch, head,
      ahead/behind (LOCAL upstream ref, no fetch), per-file entries +
      Rust-computed dir rollup, `repo_root` for frontend path mapping,
      truncated flag + 2000-entry cap; spawn_blocking + shared fs.rs
      `validate_path`; 8 git2 fixture-repo tests. (Deviation from the plan:
      one command instead of `git_detect` + `git_status` — status carries
      `is_repo`, so a second command would be dead code.)
- [x] Frontend `stores/git.svelte.ts`: status cache + O(1) repo-relative
      lookup maps; refresh on workspace open + `workspace://changed` (own
      800 ms coalesced debounce) + manual refresh button; latest-wins
      sequence guard; best-effort (stale status beats an error storm)
- [x] Explorer: per-file status dot + rolled-up dir markers + deleted
      strikethrough (24 px rows untouched, colors from theme vars incl. the
      new `--fg-warning`), pane git bar with branch/detached sha, ↑↓ sync
      counts, submodules/truncated hints, Strato `git` icon
- [x] i18n en/de (224/224); gates green; manual: edit a file, markers
      update live (verified during the 2026-12-08 git live test: the
      orange status dot appeared beside the edited file without refresh)

### 2b — GitHub auth + clone · 0.12.0
- [x] PAT storage via the existing vault (provider `github`; no new secret
      IPC); one-shot `gh` credential import (best-effort, manual fallback)
- [x] Auth status/health probe (`/user` + rate limit); `core.github` module
      with GHE base-URL setting — deviation: `/user` runs as the save-time
      verification gate (a 401 deletes the dead token); rate limits map to
      one stable error message, no persisted counter (the probe cadence
      would need a UI surface worth the noise)
- [x] Discovery-first repo list + one-click clone into the open workspace;
      git2 credential callback (token never in argv/env/logs/error strings)
      — the callback offers the token only to the exact configured https
      host; http/ssh clone URLs are refused
- [x] Offline clone test from a local file:// fixture; secret-leak grep of
      new error paths — deviation: the leak check is a unit assertion on
      every error-producing path (sanitize_token + a failed clone), which
      is stronger than a source grep; the frontend never holds a token

### 2c — Commit / push / pull / diff + branch switcher · 0.13.0
- [x] `git_diff` (hunk-bounded, size-capped), stage/unstage, commit
      (message-capped), pull (merge, never rebase), push (never force),
      branch list + checkout (dirty-tree conflict refused + listed)
- [x] Source-control sidebar section: changed files, diff viewer, commit
      box, branch switcher in the explorer header, sync buttons
- [x] Fixture-repo tests incl. push/pull against a local bare repo
- Deviations (2026-12-08): the diff viewer lives inside the SCM sidebar pane
      (resizable 180–720 px), not the main area; the branch switcher replaces
      the git-bar branch label only when the repo has more than one local
      branch (single-branch repos keep the plain label). libgit2's safe
      checkout strategy silently updates nothing once HEAD has moved, so
      checkout force-checks out AFTER the dirty-tree pre-check (which now also
      covers untracked files colliding with branch-added paths); libgit2's
      merge only stages a result, so pull writes its own merge commit on both
      parents (fast-forwards move the ref directly); the first push only
      requires `branch.<name>.remote` and records the merge ref itself.

### 2d — Graphical repository page (commit graph) · 0.14.0
- [x] `git_log` (topological revwalk, paged 500), `git_commit_files`,
      `git_tag_list`
- [x] `core.git` module: virtualized commit rows (lane bubble column +
      subject/author/date/SHA/refs/comment chip) + SVG lane overlay +
      detail pane (message, changed files, tags); Strato icons
- [x] Lane algorithm as a pure TS function (linear, branch+merge fixtures)

      Deviations: the comment chip slot renders with 2e's comment data (no
      comment source exists yet); the graph decorates LOCAL refs only (local
      branches, peeled tags, HEAD — remote names would repaint every fetch);
      virtualization is dependency-free windowing over a fixed 26px row; the
      activity-bar entry reuses the existing Strato git mark instead of a new
      icon; lane tests run under `npm test` via node --test (native TS
      stripping, no framework dep). `git_log` walks all local branch heads +
      HEAD so side branches render as lanes.

### 2e — PRs + issues via REST, comments on the graph · 0.15.0
- [x] `github_pr_list/create`, `github_issue_list/comment`,
      `github_commit_comments(sha)`, `github_rate_limit`; per-endpoint byte
      caps; 401/403 → stable re-auth error (no retry loops)
- [x] PR/issue lists + PR-create card; graph comment chips lazy-fetch and
      cache per SHA; "not available" states on rate limit

      Deviations: the failure shape is a structured `GithubApiFailure` with a
      stable code (input|auth|rate|http|network) instead of a bare string —
      the UI maps codes to states and never retries in a loop; a 403 is only
      a re-auth error when GitHub's own body does not say "rate limit" (the
      body is kept, capped, for that check); the Repository page became tabs
      (Graph | Pull requests | Issues) so the graph keeps its module entry;
      owner/repo resolve backend-side from the origin remote
      (`github_repo_origin`) and the graph hides its GitHub extras without
      one; the comment chip shows only once a sha's comments are cached
      (lazy per selection — no request per visible row); comment bodies are
      display-capped at 2000 chars and lists at 50 rows.

      Live-test finding (2026-12-08): the PR card's head/base became
      dropdowns of the remote's branches (`github_branch_list`) with
      automatic prefill (base = remote main, head = the current branch when
      pushed) — GitHub answers 422 "head invalid" for a head/base that does
      not exist on the remote, and free text invited exactly that. A
      single-branch remote now explains itself instead of leaving Create
      silently disabled.
      Live-test finding (2026-12-08, later in the session): issue rows became
      click targets opening an inline detail (body + comments via the new
      `github_issue_comments`) — the tiny comment icon was hard to hit, and
      posted comments were never displayed because no read path existed. PR
      rows got the same treatment (click the text for body + comments, the
      globe icon stays as the browser link).

### 2f — Correctness + security review pass · 0.16.0
- [x] Specialist review of every git/credential path (vault interactions,
      git2 credential callback, clone target path traversal, symlink
      escape, log-leak grep, network-path unwrap audit, rate-limit abuse)
- [x] README/ROADMAP/version roll-up; audit allowlist entries documented
      with why + re-check date

      Findings fixed: (1) the model-facing file tools resolved paths
      lexically only — a symlink planted inside the workspace (`docs/secret
      -> /etc`) could carry a model-supplied read or write outside it;
      `resolve_in_root` now refuses symlink targets (including dangling
      ones) and requires the deepest existing ancestor to canonicalise
      inside the workspace. (2) A clone target that was a symlink to an
      empty directory passed validation and libgit2 would clone through it;
      `validate_target` now refuses symlink targets. Clean: vault (atomic
      0600 write before rename, no plaintext on disk, no IPC command
      returns a secret), the git2 credential callback and `token_for_url`
      (exact https host match, double-guarded), the `gh` subprocess (cleared
      env, stdout/stderr captured separately so the token never shares a
      string with error text), log-leak grep (no secret-bearing log
      statement; provider error bodies are server-generated and capped),
      network-path unwrap audit (unwraps only in tests), rate-limit abuse
      (per-endpoint byte caps, no retry loops). No audit allowlist entries
      exist — CI runs `cargo audit` and `npm audit --audit-level=high` as
      hard gates, so there is nothing to document with a re-check date.
      Deviation: the review ran inline rather than via specialist subagents
      (the inference gateway 500'd on agent context size twice).

### 2.5 — Explorer file management (user request 2026-12-08)
- [x] Backend `fs_create_dir`, `fs_create_file`, `fs_rename`, `fs_delete`:
      shared `validate_path`, in-flight-write guard; delete is PERMANENT
      (no trash system) with a UI confirmation — 51b34c6
- [x] Explorer UI: new file / new folder actions, inline rename, delete with
      confirm; git status refresh after every op so markers update live
- [x] Drag & drop move: drop a row onto a directory → `fs_rename`; refusing
      drops into a row's own subtree; same guards
- [x] Right-click row menu with rename / permanent delete (user follow-up
      2026-12-08: "no explorer features yet with right click")
- [x] i18n en/de; gates green; single version bump covering the whole
      post-2f finding batch (SCM op feedback, PR 422 detail, this phase) —
      i18n + gates done in 51b34c6; the live-test batch after 0.17.0 (graph
      history refresh, SSH identity key, commit comment box, stage
      deletions, port 1424) landed in 0.18.0, pushed 2026-12-08

### 2.6 — Welcome screen: recent project folders (user request 2026-12-08)
- [x] Heading renamed to "Recent project folders" / "Zuletzt geöffnete
      Projektordner" (i18n, rides the post-2f batch)
- [x] Each entry shows its folder path under the name in a smaller, muted
      font — resolved 2026-12-08: the markup existed since 4556088 but the
      card was a `<button>` with `display: flex` and the path span carried
      `overflow: hidden`; inside a webview button that stack collapsed the
      span to zero height (reproduced headless, height 0 → 12 after the
      fix). Card is now a `role="button"` div with block spans

## Phase 3 — Agent Workflows

Execution plan agreed 2026-12-09 (planner pass + user decisions: detail view =
main-area module; write approval = ask per write + per-conversation allow;
search = `ignore`+`regex` crates; cadence = one version per sub-phase).
Order 3a → 3b → 3c → 3d → 3e → 3f; 3d and 3e are independent and can move.

Already shipped (do not redo): file tools + `run_command` + the tool loop and
live tool log (0.7.0 / 1f); the run-command approval machinery (1f); the
app status-bar activity signal and chat strip skeleton (0.5.0); compaction's
retention of superseded messages (the rewind substrate); the CI audit pipeline
and `audit.toml`.

### 3a — Complete the tool loop (→ 0.20.0)
Closes the per-provider tool-use loop; grounds the approval classes.
- [x] `search` tool (new `commands/search.rs`): workspace-confined via the
      file tools' `resolve_in_root`, capped (query length, max matches, byte
      caps), gitignore/hidden-aware, binary-skip, read-only (auto-approve);
      `ignore` + `regex` crates
- [x] Gemini tool wire: `functionDeclarations` → `functionCall`/
      `functionResponse`; drop the `tools_enabled` Gemini exclusion; fixtures
- [x] Approval action classes (read/search auto; **write asks**, per-call plus
      a per-conversation class-level allow; command keeps exact-argv allow);
      `ApprovalRequest` carries class + target
- [x] UI: search tool-target text, approval card shows class + target; i18n en/de

### 3b — Agent task layer + follow view (→ 0.21.0)
Closes the status strip / "follow the agent" item as strip + click-to-open
detail over ONE data source. The backbone 3c/3d run on.
- [x] Rust `commands/agents.rs` task registry (`AgentTask` with parent/status/
      detail) + the turn-runner extracted from `chat.rs` so workflows reuse the
      governor, approval parking and cancellation; `chat_stream` IPC unchanged
      (deviation: chat turns register server-side in the runner, not via local
      frontend registration — same single-task-tree goal, less wire traffic)
- [x] `agent://tasks` push events + `agent_tasks_snapshot` IPC for late attach
- [x] Frontend `stores/agents.svelte.ts`: the single task-tree store (workflow
      tasks from events; chat turns via lightweight local registration around
      the existing send/close points — no rewrite of chat send)
- [x] Clickable strip segment in ChatView ("N running — label" + approval-wait)
      and `ui.setActivity` so the app bar keeps the never-freeze signal
- [x] Detail view: `core.agents` module + `AgentsView.svelte` (main surface)
      rendering the working tree conversation → task → step/tool with status,
      elapsed, live detail, tool log, per-task Stop

### 3c — Specialist review agents (→ 0.22.0)
- [x] Built-in workflow registry: Security, Performance, Correctness,
      Vulnerability scan (English model-facing prompts; structured findings:
      severity/file/line/description/suggestion)
- [x] Targets: current worktree diff (capped, reuse `scm.rs`) or a single file
- [x] Runs are `agent_stream` tasks on any user-picked provider, attached to
      the active conversation (deviation: runs reuse `start_turn` from the
      extracted runner — same machinery as chat turns, no separate stream
      command)
- [x] Findings UI: severity-chipped list, click opens the file at the line;
      launch form in AgentsView

### 3d — Audit pipeline in-app (→ 0.23.0)
Stack-aware: the pipeline detects the workspace toolchain and runs a
fixed-argv stage per detected chain; polyglot repos get every matching
chain; a manifest-less repo (plain HTML/CSS/JS) degrades to review-only
instead of refusing. Design calls (user, 2026-12-09): Rust-side engine;
review agents as an optional chained stage.
- [x] `commands/audit.rs` stack detection from root markers (Cargo.toml;
      package.json + lockfile kind picking npm/pnpm/yarn; go.mod;
      pyproject.toml/requirements.txt) deriving the stage list; the stage
      table is fixed argv Rust-side, the wire carries stage ids only —
      never model/user argv
- [x] Fixed-argv runners: `cargo clippy --all-targets -- -D warnings`,
      `cargo audit` (workspace `audit.toml` respected natively),
      `npm|pnpm|yarn audit --audit-level=high`, `go vet ./...` +
      `govulncheck ./...`, `ruff check` + `pip-audit`; a missing binary
      marks the stage "skipped: tool not installed", never a failed run;
      per-stage timeouts (10 min build-class / 5 min audit-class),
      capped output
- [x] Parsers to findings: clippy diagnostics, `cargo audit --json`,
      package-manager audit JSON, `go vet` text; unparseable output still
      shows as a raw tail
- [x] Rust-side engine: stages run sequentially on blocking threads,
      progress pushed to the frontend; the run survives tab switches and
      view close
- [x] One approval per run: the launch form lists the detected stages
      (pre-checked) and Run is that single approval; no per-stage cards
- [x] Optional chained stage: after the deterministic stages, the 3c
      review workflows run on the worktree diff, one after another, and
      append their findings to the same report
- [x] Optional "write findings file" toggle (default off): on, the run
      writes the aggregated findings — every deterministic stage plus the
      chained reviews — to `audit-findings.md` at the workspace root;
      the toggle sits in the launch form, so the single Run approval also
      covers the file write
- [x] Never overwrite an existing report silently: when the file already
      exists, the launch form asks which the user wants — append (the new
      run lands as a dated `## Run …` section in the same file, findings
      grouped per run) or start a fresh file
      (`audit-findings-<timestamp>.md`); the choice travels with the same
      single Run approval
- [x] UI: AgentsView Audit tab — per-tool cards (ok/warn/fail/skipped),
      severity chips revealing file:line like 3c, raw-tail disclosure,
      summary counts, Re-run for the loop-until-clean flow
- [x] i18n en/de; gates + cargo/npm audit + review passes before commit

### 3e — Conversation memory + rewind (→ 0.24.0)
- [x] `commands/checkpoints.rs`: per-conversation snapshots in the config dir
      (`<config>/checkpoints/<conversation-id>.json`), one bounded document per
      conversation holding the newest 10 snapshots; atomic temp+rename writes;
      each snapshot stores the full serialized message list (mirroring the
      localStorage view) with a timestamp and an auto/manual flag
- [x] Checkpoint IPC: list / create / delete; restore is frontend-side — the
      popover offers Restore after a confirm, and the frontend takes a safety
      snapshot of the current state first so a restore is itself reversible
- [x] Auto snapshot before every auto-compaction turn (the frontend fires
      `create(auto)` at the start of the compact mode) + manual "Snapshot now"
- [x] Checkpoints popover in the conversation toolbar: timestamped rows with
      auto/manual chip, message count, Restore and Delete
- [x] `commands/memory.rs`: per-conversation doc at `<config>/memory/
      <conversation-id>.md`; `memory_path` IPC hands the real path to the code
      editor (normal open/edit/save flow, on by default, empty until written);
      the runner injects it into the system section for chat turns only, after
      rules and skills, capped at 16 KiB with a visible truncation note,
      best-effort (a read error warns and skips, never fails the turn)
- [x] i18n en/de for the popover and memory button; version bump 0.24.0

### 3f — Model-managed memory notes (→ 0.25.0)
The write side of the 3e memory doc: the model itself decides what to
remember. Design calls (user, 2026-12-09): no approval card (like
`report_finding`); append-only section in the memory `.md` (not a structured
JSON store) — the model never rewrites or deletes user content and "forgets"
by writing a correction note.
- [x] `memory_note {text}` tool (≤2000 chars, chat turns only): appends a
      timestamped bullet under a `## Model notes` heading in the conversation's
      memory doc; heading created on first note; atomic temp+rename write;
      refusals (empty/overlong/full doc) go back to the model as the tool
      result, never fail the turn
- [x] Append bound: doc past 256 KiB refuses new notes until the user trims
      it in the editor (the size gate runs before the read)
- [x] Injection two-sided when notes exist: head of the user doc + tail of
      the newest notes (both char-boundary safe), middle-omitted marker;
      docs without notes keep the 3e head-only cut; the tail is read with a
      seek, never a full-file read
- [x] Tool gated like the other surfaces: offered and dispatched only on
      chat turns with a conversation scope, so a hallucinated call on any
      other turn hits the unknown-tool error
- [x] Tests for the note builder (heading once, newline folding, bounds) and
      the two-sided cap; gates + cargo/npm audit + review passes before commit

Deferred (not on this checklist): chat-agent git tools (`run_command` covers
git), reading GitHub-Actions results, chat-composer review launch, MCP /
multi-agent orchestration / codebase RAG (long-term).

## Phase 4 — Project Workspaces

Plan agreed 2026-12-09 (planner pass + user decisions: old chats stay in a
Global group and are assigned from the Projects page with confirm; one
folder per project, the path is the identity; clicking a project opens its
chat surface; tabs switch first, parallel streaming lands in 4c). The rail
gains a Projects button; the "No folder" status text becomes the project
name plus a quick switcher. Multi-root workspaces and multi-window are
out: watcher/git/exec/file tools are single-root throughout and
localStorage is shared across webviews.

### 4a — Project foundation, Projects page, session restore, overlay fix (→ 0.26.0)
- [x] `stores/workspaces.svelte.ts`: project registry (path = identity,
      label, lastOpened), current project, per-project session state (last
      main view, open conversation ids, editor tab paths); versioned
      localStorage key, per-field validation like settings (C9 pattern)
- [x] One-time discover-and-confirm import of `norn.recentFolders` into the
      registry (count shown); the old key keeps working and is never deleted
      silently
- [x] `core.projects` main-surface module + rail button (top of the fixed
      group, Strato icon): project list (add via dialog, open, rename label,
      remove with confirm), missing-folder flag with re-link prompt,
      per-project chat counts
- [x] `ui.openWorkspace` becomes project-aware: sets the current project and
      restores its session (view, conversation selection, editor tab paths
      re-read from disk in a capped batch), re-arms watcher and git; startup
      auto-restores the last project, welcome only when none
- [x] Project-based chats (pulled from 4b: the field is what the Projects
      page counts and what makes a project more than a folder):
      `Conversation.workspace?: string`, additive (absent = legacy global);
      the send path uses the conversation's workspace for `workspace_root`
      and `project_root`, falling back to the live UI state
- [x] Status bar shows the project name + quick switcher (extends the
      existing signal, does not replace it)
- [x] Overlay fix: the image viewer's return-to slot generalized to the
      editor — closing the last tab lands on the project's last view, never
      welcome; rail re-click toggles to welcome only when no project is open
- [x] i18n en/de; gates + cargo/npm audit + review passes before commit

### 4b — Chat tabs + project hygiene (→ 0.27.0)
- [x] Chat tab bar replaces the conversation `<select>`; new chats land in
      the current project; the Projects page lists per-project chats live
- [x] Tabs switch, but one stream runs at a time until 4c (honest UI copy)
- [x] Tree-reload guard scoped to the current project; conversation delete
      offers memory/checkpoint cleanup with confirm (fixes the existing
      orphan drift); project-aware conversation cap/eviction
- [x] i18n en/de; gates + audit + review passes

### 4c — Parallel turns + workspace polish (→ 0.28.0)
- [x] `streaming`/`sending`/queue/approval from single slot to a
      per-conversation map; per-tab send/stop/approval; status strip counts
      N running turns (isolated refactor, keeps the race guards)
- [x] Tab drag-reorder + middle-click close; per-project default
      provider/model; Agents view project filter
- [x] i18n en/de; gates + audit + review passes

## Phase 5 — Rules page + shared global rules (→ 0.29.0)

User request: the Rules menu opened a config-dir `global.md`, but the usual
global agent rules file is `AGENTS.md` — the same file Claude-style agents
read. Decision (asked 2026-12-10): the global scope becomes
`~/.agents/AGENTS.md`, with a one-time migration from the old config-dir
file (content copied, the old file kept, a status note announces the move).
Plus a Rules page where every rule source is visible, openable and editable.

- [x] Global scope switches to `~/.agents/AGENTS.md`; `rules_global_path`
      and `rules_global_ensure` follow; one-time copy migration from the
      config dir when the target is absent (legacy file never deleted),
      `global_migrated` flag on the report, announced once per run
- [x] `core.rules` main-surface module + rail button (below Projects, Strato
      document icon): Global row (path, chars/truncation/error from the
      report, create when missing, open in editor), Project rows for
      `AGENTS.md`/`NORN.md` under the open workspace (missing/create/open),
      Provider rows with instruction preview opening the provider manager;
      per-scope toggles mirror the strip's rules menu
- [x] Session memory never records the rules page as a project view
      (project-independent settings)
- [x] p521 lockfile bump (cargo audit advisory via `age`, scrypt-only use)
- [x] i18n en/de; gates + audit + review passes

## Phase 6 — Work surfaces & review batch (0.30.x – 0.31.0)

Shipped after Phase 5 in two batches: the 0.30.x agent-UX batch and the
0.31.0 work-surface batch (PR #12, released 2026-12-12).

- [x] **Decision cards & mid-turn queue** (0.30.x): `ask_user` option cards
      park a turn; messages typed while a turn runs queue up and go out when
      it ends
- [x] **ComfyUI image generation** (0.30.x): `generate_image` on connected
      ComfyUI servers with checkpoint-verified diffusion families
- [x] **Targeted file edits** (0.31.0): `edit_file` changes single passages
      of a file instead of rewriting it whole; long files read in parts
- [x] **Change review & summary rail** (0.31.0): every write is journaled
      with a kept backup; the review shows its diff and takes it back. The
      projects page carries the summary rail: the changes of each project
      with their undo, the files the model created, the workspace's folders,
      the rule sources and memory docs that steer it, and its write, command
      and auto-approve state; the chat keeps a one-line pointer so a turn
      with hundreds of files never buries the answer
- [x] **Terminal panel** (0.31.0): the output of the model's commands under
      the chat, background programs listed and stopped, output memory-only
- [x] **Web preview panel** (0.31.0): a CDP-driven browser beside the chat in
      desktop or phone view; the model reads, clicks, types and screenshots
      it; guarded same-tab navigation, empty profile deleted afterwards
- [x] **MCP servers** (0.31.0): program or HTTP MCP tools join the tool loop;
      every call asks first, "always" holds for one tool in one conversation,
      tool names stay unique across servers
- [x] **Projects as a session tree** (0.31.0): the sidebar's Projects page
      groups every session under its project with live/waiting dots, relink
      for moved folders, chat assignment and removal
- [x] **Programs started from chat** (0.31.0): background programs with
      process-group kill and a shutdown when the window closes
- [x] **Auto-approve semantics** (0.31.0): auto mode skips every write card
      in the workspace, changes stay journaled and undoable; files that can
      run code or steer the project ask outside auto mode and say why; the
      agent's own working files never ask

## Phase 7 — Settings rework (0.32.0)

- [x] Sectioned settings page — General, AI & Models, Tools & Permissions,
      Integrations, Workspace, Agents & Rules, Modules, About — behind an
      internal nav, with a settings search and one autosave indicator.
- [x] Module settings render in the section their manifest declares
      (`settingsSchema[].section`); the Modules page is grouped on/off
      switches (Core / Workspace / Agents / Integrations), versions on
      About.
- [x] MCP autosave: debounced config write, per-row secrets save (secrets
      cannot be read back), empty state with "Add server".
- [x] Switch controls everywhere; live status (GitHub Connected badge,
      Scan now, "Asks every time" badge).

Next (0.33.0 candidate, planned with the user 2026-12-12): **fixed work
base** — a once-set folder (e.g. `D:\Projects`) stored as a setting; "New
Project" asks for a name and creates the folder under the base
automatically, existing folders elsewhere can still be added by hand.

## Phase 8 — Fixed work base (0.33.0)

- [x] Work base setting (`workBase` in the settings store, absolute paths
      only) with a set/change/reset row in Settings → Workspace.
- [x] "New Project" with a work base set asks for a name and creates
      `<workBase>/<name>` via the `project_create` command (name
      validation, no clobbering, verified under the base); the folder
      dialog stays the path for existing folders from anywhere.

## Phase 9 — Context guard (0.34.0)

Long conversations overflowed the model's context window and the model
started hallucinating: the compaction trigger could be disarmed by an
unknown window, every turn inherited the ACTIVE chat's window, and a
paused summary turn could apply partial text or livelock.

- [x] Context-window governor: local openai_compat servers auto-probe on
      save, at startup, and after a model change; unknown windows budget
      against a conservative fallback floor (status-strip warning); live
      `/slots` occupancy feeds the effective window (shared KV pool
      formula, TTL-cached, dead-server-tolerant); manual overrides pass
      through untouched.
- [x] Per-conversation wire window: send() and auto-resume resolve the
      window for the provider+model the history actually goes to; the
      threshold coupling (trigger 0.7 < pause 0.85 = backend 850‰) is
      enforced by a cross-language source-scanning test.
- [x] Overflow defence: backend pause at 85% with a paused-retry summary
      (partial text never applied, replaceable-history retry, second pause
      leaves the history untouched), cycle guard, stranded queue flushes,
      Stop honoured on every path, ownership guards against stream
      overwrite.
- [x] Hardening: the joined system section is capped at 25% of the window
      with a visible truncation marker charged against the cap; attachment
      payloads ride the backend token estimate; local endpoints get
      `max_tokens=32768`; a base_url re-point drops the probe cache so the
      new server is re-probed.
- [x] (0.34.1) Pool-mode verification: the per-slot `n_ctx` reported by
      `/slots` verifies the unified-KV assumption on every measurement — a
      static-split server, or an unverifiable one on a multi-slot record,
      refuses the slot adjustment and keeps the static posture, so a single
      conversation is never budgeted against a pool the server does not
      share.

## Phase 10 — Turn fidelity (0.35.0–0.35.1)

Incident 2026-12-13: the model answered an actionable task with a
hallucinated tool narration and ZERO tool calls, and the context strip
appeared to "reset" at turn end — two estimation bases (in-turn chars/4
wire guess vs post-turn server calibration) oscillating around every turn.

- [x] Calibrated live estimate: the backend anchors its streamed estimate
      on the provider's real input tokens (both directions — dense content
      no longer pauses early on an inflated guess, sparse content no longer
      pauses late); the frontend strip blends the calibrated base with the
      backend's growth, so it can never jump DOWN at turn end.
- [x] No-tool-use flag: a turn that ends with zero tool rounds while tools
      were available is stamped and marked in the bubble ("no tool use");
      a bounded fabrication-guard nudge (cap 1) holds such a turn once and
      demands the real work or an explicit no-tool statement.

## Long-Term Vision (post-MVP)

- [x] MCP (Model Context Protocol) client support (0.31.0: program and HTTP
      servers, per-tool "always" per conversation)
- [ ] Multi-agent orchestration (planner → workers → reviewer chains)
- [ ] Codebase RAG / semantic search over open projects
- [ ] Local model lifecycle management (download, serve, monitor via Ollama/llama.cpp APIs)
- [ ] External module distribution: install from folder/git repo/registry, signature
      verification, module auto-update (extends the Phase 0 module contract)
- [ ] Media-generation lab hooks (image/video model endpoints as providers)
- [x] Auto-update mechanism (Tauri updater, 0.49.0): signed `latest.json`
      feed from the release job; in-app install for AppImage/NSIS/MSI with
      confirm + progress + cancel; notice-only for deb/rpm/pacman/DMG
- [ ] Per-model context windows: the probe-cached window is provider-scoped,
      but Ollama's `/api/show` reports per-model values — a model-window map
      (schema + resolution + UI) would stop a smaller model's window applying
      to a larger one (Phase 1 audit round 9; the harm direction is mostly
      safe: compaction fires early, never late). Round 17 sharpened the other
      edge: a stamped window is refused for a per-conversation model override,
      and the connection test only ever probes the provider's default model —
      so override-model conversations on local servers show "window unknown"
      (auto-compaction inactive) until the user sets a provider override,
      which applies to every model. A probe-on-model-switch or a window map
      would close it; both are design decisions, surfaced not improvised

---

## Phase 0 Review Follow-ups (specialist review 2026-12-05 — scheduled, not blocking)

Fixed in the review pass: C1/P1 (per-keystroke editor rebuild), S1/S2 (temp-file
collision + permission loss on save), C2 (openFile duplicate/stale-tab race),
C3 (symlinked dirs unreadable), C7 (lazy-load failures cached & stale view),
S3 read-side (bounded reads via `take`), C8 (sorted cap + truncation flag),
C10 (Windows path separators in tab names).

Landed in the 2026-12-08 follow-up batch (unreleased):

- [x] S4: remove unused `opener:default` capability — already satisfied: no
      opener plugin or capability exists anywhere in the crate
- [x] S5: capabilities narrowed to `core:event` + `dialog:allow-open/save`
      (the frontend uses no other core API); runtime check on next dev run
- [x] S7: cyclic-symlink flag in `list_dir`; the explorer refuses to expand
      such nodes instead of growing an infinite tree
- [x] S8: in-flight guard per path in `write_text_file` — a second save for
      the same path is rejected while one runs
- [x] S9: saves carry the mtime they read; Rust refuses when the disk moved
      in between, and returns the fresh mtime for the next save
- [x] S10: identifier `dev.aistudio.app` → `app.nornstudio`, with a one-time
      config-dir copy of anything the new dir lacks
- [x] C5: theme attribute applied at module scope, before the first paint
- [x] C6: dirty-tab confirm on tab close + Rust-side window-close guard
      (`app://confirm-close` → confirm → `close_window_confirmed`)
- [x] C9: localStorage validated per field; one corrupt field falls back
      alone, the rest of the settings survive
- [x] C11/C12: status-bar dismiss button; tab close tooltip reflects dirty state
- [x] C13: shared `classExt` handles dotfiles, Makefile-style names and
      multi-suffix names for mime + editor language detection
- [x] C14: `persist()` catches quota errors (settings stay in memory, dev log)
- [x] C15: already satisfied — the shell imports the same `ICON_SETTINGS`
      constant the manifest registers, no duplicated markup
- [x] P2: explorer tree windowed (fixed 24 px rows + overscan); 1000-row
      directories render only the visible slice
- [x] P3: settings writes debounced 250 ms, flushed on `pagehide`
- [x] P4: CM6 chrome themed via `EditorView.theme()` over CSS variables +
      dark token colours from CSS — theme flips no longer rebuild the view
- [x] P5: all fs commands run their blocking bodies on `spawn_blocking`

Extra hardening found while gating this batch: `web_fetch` now refuses
pathological pages before parsing — a linear nesting pre-scan (refusal above
200 levels) plus a 10 s parse bound on a blocking thread. html5ever's parser
and the DOM drop both recurse per nesting level, so deeply-nested hostile
pages could hang or abort the process beyond the download cap; the walker is
additionally depth-capped with an iterative text collector.

## Future ideas (not scheduled)

- **Video generation path** — the gx10 ComfyUI also holds video models
  (ltx-2.5-22b-distilled, minimax_h3). `generate_image` refuses them on
  purpose; when a video surface is built, it should follow the same shape:
  per-family verified graphs resolved against the server's loader lists,
  family-specific sampler defaults, and a saved-file path returned to the
  model. The MOSS start-frame scripts under
  `~/Videos/AI/the-last-library-tests/` are a working reference for the
  image-side companion (text encoder, VAE, guidance) wiring.

## Working Agreements

- One phase at a time; pause and re-approve on architectural pivots (global rule §8).
- Version starts at `0.1.0` when Phase 0 closes; CHANGELOG updated per release.
- Every completed feature verified with a build check before marking `[x]`.