# Norn Studio

A fast, standalone desktop development environment that integrates AI agents
and LLM models from multiple providers — Claude, OpenAI, Gemini, Ollama, and
any OpenAI-compatible endpoint (including remote llama.cpp hosts) — with
GitHub as a first-class citizen.

Built with [Tauri 2](https://tauri.app) (Rust) and
[SvelteKit 3](https://svelte.dev) (Svelte 5, strict TypeScript). One binary,
one start: the Rust backend and the UI load together; every feature ships as
an **extensible module** you can activate and configure in
Settings → Modules.

## Status

Phase 0 (app skeleton) complete — see [ROADMAP.md](ROADMAP.md) for the full
plan and progress.

## Development

```sh
npm install          # frontend dependencies (use npm ci for reproducible builds)
npm run dev:debug    # run the app with mandatory debugging (inspector + log)
npm run check        # svelte-check (strict TypeScript)
npm run tauri build  # release bundle (.deb / .AppImage / .rpm on Linux)
```

Quality gates (run before every commit):

```sh
cd src-tauri && cargo check && cargo clippy -- -D warnings && cargo audit
npm audit --audit-level=high
```

## Branches & releases

- **`develop`** is the integration branch: all work, pull requests and issue
  fixes land here; it is the repository's default branch.
- **`main`** only advances via controlled releases merged from `develop` —
  never with everyday commits. A release is a reviewed PR `develop` → `main`.

## License

MIT