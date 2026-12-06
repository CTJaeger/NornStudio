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
npm run tauri dev    # run the app with hot reload
npm run check        # svelte-check (strict TypeScript)
npm run tauri build  # release bundle (.deb / .AppImage / .rpm on Linux)
```

Quality gates (run before every commit):

```sh
cd src-tauri && cargo check && cargo clippy -- -D warnings && cargo audit
npm audit --audit-level=high
```

## License

MIT