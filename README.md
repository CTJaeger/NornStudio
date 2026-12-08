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
  tree. Writes are guarded against clobbering external edits.
- **Local AI tools discovery** — scans the machine (and registered hosts) for
  Ollama, llama.cpp, LM Studio and Imagination Studio endpoints, probes their
  capabilities, and registers them as providers in one click.
- **Web access** — `web_search` and `web_fetch` tools behind a strict
  outbound guard: http/https only, no embedded credentials, every DNS answer
  checked against loopback/private/link-local/metadata/reserved space, the
  chosen address pinned on the connection, redirects re-guarded hop by hop.
  Citation chips under answers open through the same guard.
- **Command tooling** — the model can propose shell commands; each one waits
  for your explicit approval in a card before it runs.
- **Skills** — Markdown skill documents from registered sources, delivered to
  any model and invocable in chat with `/name`.
- **Rules** — global, project and provider instruction files injected into
  every turn, with a per-scope toggle in the chat strip.
- **Source control** — a GitHub-style SCM pane (stage/unstage, commit,
  diff viewer, branch switcher, pull/push) and a Repository page: the commit
  graph with lanes and merge curves, plus the origin repo's open pull
  requests and issues with inline comments. GitHub credentials live in the
  same vault as provider keys and never leave the machine.

## Status

Version 0.16.0 — Phases 0 through 2f complete (skeleton, provider registry &
chat, local tools discovery, skills, web access, rules, command tooling,
source control, GitHub integration, commit graph and a specialist security
review of every git/credential path), plus the full specialist-review
follow-up batches. Agent workflows are next; see [ROADMAP.md](ROADMAP.md)
for the plan and progress.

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

## License

MIT