# Norn Studio

A fast, standalone desktop development environment that puts AI agents and
LLM models from multiple providers — Claude, OpenAI, Gemini, Ollama, and any
OpenAI-compatible endpoint (including remote llama.cpp hosts) — to work on
your code: chat turns can read and write files in an open workspace, search
and fetch the web, run shell commands behind per-command approval, and draw
on reusable skills and instruction rules.

Built with [Tauri 2](https://tauri.app) (Rust) and
[SvelteKit 3](https://svelte.dev) (Svelte 5, strict TypeScript). One binary,
one start: the Rust backend and the UI load together; every feature ships as
an **extensible module** you can activate and configure in
Settings → Modules.

## What's in it

- **Provider registry & chat** — per-conversation provider/model selection,
  streaming answers, a live slot/throughput strip, per-conversation context
  windows probed from local servers, and auto-compaction that keeps long
  conversations inside the window.
- **Workspace file tools** — with a folder open, the model can list, read and
  write files through a tool loop; every change shows up live in the explorer
  tree. Writes are guarded against clobbering external edits, and the model
  changes single passages of a file (`edit_file`) instead of writing it whole.
- **Change review & summary rail** — every write is journaled with a kept
  backup, so the change review can show its diff and take it back; the
  projects page carries a summary rail on the right: the changes of each
  project with their undo, the files the model created, the workspace's
  folders, the rule sources and memory docs that steer it, and its write,
  command and auto-approve state.
- **Terminal & web preview** — a panel below the chat shows the output of the
  commands the model runs and stops programs it leaves running; a panel
  beside the chat drives a real browser in a desktop or phone view, which the
  model reads, clicks, types through and screenshots.
- **MCP servers** — tools of outside MCP servers (program or HTTP address)
  join the tool loop; every call asks first, "always" holds for one tool in
  one conversation.
- **Local AI tools discovery** — scans the machine (and registered hosts) for
  Ollama, llama.cpp, LM Studio, ComfyUI and Imagination Studio endpoints,
  probes their capabilities, registers text servers as providers in one
  click, and tells every chat turn which endpoints are connected — including
  a `generate_image` tool that renders images on the connected ComfyUI
  server — checkpoints plus five verified diffusion families (ming/qwen
  with native transparency, z-image, flux3-klein, moss) — and returns the
  saved file's path.
- **Web access** — `web_search` and `web_fetch` tools behind a strict
  outbound guard: http/https only, no embedded credentials, every DNS answer
  checked against loopback/private/link-local/metadata/reserved space, the
  chosen address pinned on the connection, redirects re-guarded hop by hop.
  Citation chips under answers open through the same guard.
- **Command tooling** — the model can propose shell commands; each one waits
  for your explicit approval in a card before it runs, or a per-conversation
  "auto-approve" toggle skips the cards (it covers file writes too; without
  it, writes ask).
- **Decision cards & mid-turn queue** — the model can park a turn on an
  option card (`ask_user`: topic, radio options with one-line descriptions,
  free-text line), and messages typed while a turn runs queue up (badge +
  provisional bubbles) and go out when the turn ends. During a turn the
  latest tool call stays visible as one line, full log one click away.
- **Skills** — Markdown skill documents from registered sources, delivered to
  any model and invocable in chat with `/name`.
- **Rules** — three instruction scopes injected into every turn: the global
  agent rules at `~/.agents/AGENTS.md`, the open project's `AGENTS.md` /
  `NORN.md`, and per-provider instructions. The Rules page lists every
  source with its size and read state, opens or creates the files, and the
  chat strip carries the per-scope toggles.
- **Agents & audits** — a follow view with the live task tree (conversation →
  task → tool steps, per-task stop), specialist review workflows, and a
  stack-aware audit pipeline: detected toolchains become fixed-argv stages
  whose findings open in the editor at the line.
- **Checkpoints & memory** — up to ten rewind snapshots per conversation
  (taken before every auto-compaction), and an optional per-conversation
  memory doc injected into turns after rules and skills.
- **Project workspaces** — register folders as projects; each keeps its own
  chats, tabs, default provider/model and last view. Chat tabs stream in
  parallel, reorder by drag, and close with middle-click. The Projects page
  shows every project as a tree with its sessions, and opens the summary
  rail beside it.
- **Code editor** — CodeMirror 6 with syntax highlighting for JS/TS, Rust,
  Python, Markdown, YAML, CSS, HTML/XML, SQL, C/C++ and shell scripts in
  both themes, plus save, wrap and open-at-line.
- **Source control** — a GitHub-style SCM pane (stage/unstage, commit,
  diff viewer, branch switcher, pull/push) and a Repository page: the commit
  graph with lanes and merge curves, plus the origin repo's open pull
  requests and issues with inline comments. GitHub credentials live in the
  same vault as provider keys and never leave the machine.

## Status

Version 0.35.0 — Phases 0 through 5 complete (skeleton, provider registry &
chat, local tools discovery, skills, web access, rules, command tooling,
source control, GitHub integration, commit graph, the agent follow view with
its audit pipeline, conversation checkpoints and memory docs, project
workspaces with parallel chat turns, and the Rules page over the shared
global rules file), plus the full specialist-review follow-up batches, the
0.30.x agent-UX batch (decision cards, mid-turn message queue, ComfyUI image
generation, raised tool-round ceiling), the 0.31.0 batch (targeted file
edits with change review and undo, the project summary rail, terminal and
web preview panels, MCP server tools, and programs started straight from
chat), the 0.32.0 settings rework, the 0.33.0 fixed work base, the
0.34.0 context guard (auto-probed provider windows, a per-conversation wire
window, and overflow defence that survives its own pauses), and the
0.35.0 turn-fidelity batch (a calibrated live context estimate that anchors
on the provider's real token counts, and a no-tool-use flag with a
bounded fabrication-guard nudge). See
[ROADMAP.md](ROADMAP.md) for the plan and progress.

## Development

```sh
npm install          # frontend dependencies (use npm ci for reproducible builds)
npm run dev:debug    # run the app with mandatory debugging (inspector + log)
npm run check        # svelte-check (strict TypeScript)
npm run tauri build  # release bundle (.deb / .AppImage / .rpm on Linux)
```

Quality gates (run before every commit):

```sh
cd src-tauri && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test && cargo audit
npm run check && npm audit --audit-level=high
```

## Branches & releases

- **`develop`** is the integration branch: all work, pull requests and issue
  fixes land here; it is the repository's default branch.
- **`main`** only advances via controlled releases merged from `develop` —
  never with everyday commits. A release is a reviewed PR `develop` → `main`.

### In-app updates (maintainers)

The release job signs the packages the updater can install in place
(AppImage, NSIS, MSI) with a minisign key and attaches a `latest.json`
feed; the app offers them from the About page. Auto-update works from the
release AFTER the one that ships this step — the packages it replaces carry
no updater yet, so releases up to 0.49.0 keep the manual flow.

- **Key:** `~/.config/norn-updater/norn-updater.key{,.pub}`, generated with
  `minisign -G -W` (minisign 2 — SLH-DSA, no password). Do NOT use
  `tauri signer generate`: its key format is unreadable by the minisign CLI
  and its signatures are rejected. The public key is the base64 of the
  `.pub` file in `tauri.conf.json` (`plugins.updater.pubkey`); `scripts/
  sign-update.sh` reads it from there and verifies every signature with it
  before the feed is written.
- **Secret:** `UPDATE_SIGNING_KEY` = the file contents of the private key,
  set as a repository secret. Only the release job sees it; the build jobs
  never do. A release without the secret fails closed — no unsigned feed
  ever ships.
- **Backup:** keep the private key offline (password manager). Lost key =
  no future in-app updates, only manual ones.
- **Testing:** a debug build takes any feed address via `NORN_UPDATE_URL`.

## License

MIT