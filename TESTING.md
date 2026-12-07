# Norn Studio — Smoke Test Checklist

Working checklist to validate **Phase 1 (0.5.0)**, the **activity-status
signal**, and **Phase 1b (Local AI Tools Discovery)** together, so nothing is
missed. Tick items as we go through them.

Launch the dev app with `npm run dev:debug` (WebKit inspector on 9998,
`RUST_LOG=debug`, log tee'd to `/tmp/aistudio-dev.log`).

Servers used in these tests: gx10 llama.cpp, a local Ollama / LM Studio if
running, and any ComfyUI / A1111 / Imagination Studio instance on the LAN.

---

## Phase 1 — Context awareness & auto-compaction (0.5.0)

### Context-window resolution
- [ ] Manual override on a provider: the strip shows the override as the window.
- [ ] Official endpoint (`api.openai.com`): heuristic window chosen by model family (no probe sent).
- [ ] Self-hosted lookalike (a path/host that merely contains `api.openai.com`): **not** treated as official — traditional `system` role, no official-window guess.
- [ ] llama.cpp server: test-connection detects `n_ctx / total_slots`; the strip shows the per-slot window.
- [ ] Ollama: test-connection caches a **runtime** `num_ctx`; a declared-only maximum is reported as such and **not** cached.
- [ ] Unknown window: the strip shows the "window unknown" warning and auto-compaction is inactive.
- [ ] Changing a provider's model drops the probe-cached window (it is not reused for the new model).

### Auto-compaction
- [x] Grow a conversation past ~80% of the window: compaction fires **before** the next reply.
- [x] A "Compacting context…" indicator is visible; the summary renders as a distinct centered "Summary" bubble.
- [ ] The status message reports how many messages were replaced (success green, auto-clears).
- [x] Per-conversation opt-out works (no compaction fires when it is off).
- [ ] Compaction failure: history untouched, the turn still proceeds, the error is shown.
- [ ] Stop during compaction: the whole send cancels cleanly (no orphan stream / governor slot).

### Slot awareness
- [ ] llama.cpp with `-np N`: test detects `total_slots`; the strip shows in-flight/total and the governor cap (75%).
- [ ] A manual `slots_total` override is respected over the probe.

### In-chat images *(awaiting your verification)*
- [ ] Generated/received images render as thumbnails; clicking one opens the built-in viewer at full size.

---

## Activity status (status bar)
- [ ] Provider test: spinner + "Testing ⟨name⟩…" appears; clears when the test ends.
- [ ] Compaction: "Compacting context…" appears in the status bar.
- [ ] Streaming: "Generating response…" appears; clears when the reply finishes.
- [ ] Overlapping operations list together (e.g. a provider test while a reply streams).
- [ ] No stuck spinner after Stop, a failure, or deleting the conversation.

### Chat continuity & defaults (added 2026-12-07)
- [ ] Restart the app: the last open conversation and the last picked provider
      are restored (provider select shows it, strip shows its models).
- [x] Provider… → **Set as default**: with no pick and no conversation open,
      the next new chat starts on the default provider; the row shows a
      "Default" badge afterwards.
- [ ] **Use in chat** on the llama.cpp tool: the record gains its context
      window from the probe (llama.cpp `/props`), the strip shows the window
      and auto-compaction is active for it (no "window unknown" warning).
- [ ] A corrupted provider record is quarantined with a status message
      (storage key `ai-studio.providers.quarantine`) instead of vanishing.

---

## Phase 1b — Local AI Tools Discovery (`core.tools`)

### Panel & scanning
- [x] The activity bar has a new server icon (between Chat and Settings); opening
      it shows the Local AI Tools panel and auto-scans on open (module setting).
- [x] With nothing registered, the header reads "Probed 6 endpoints" — the scan
      touches only the localhost defaults (Ollama 11434, LM Studio 1234,
      llama.cpp 8080, ComfyUI 8188, A1111 7860, Imagination Studio 7870).
- [ ] A local Ollama / llama.cpp / LM Studio, when running, is found on the
      localhost defaults: text row with Connected badge, model chips and a
      **Use in chat** button (llama.cpp rows also show its `n_ctx · slots` detail).
- [x] **ComfyUI** is found via the host scan (`gx10`) or a registered endpoint
      (the localhost default only matches a local instance): row shows the
      detail line (version · device · VRAM) and a Generation tool tag.
- [ ] **Imagination Studio** shows the access-key badge — the scanner sees its
      401 `access:"key"` reply. Note: the studio refuses hosts outside its
      allow list with a 403, so register it by IP (e.g. `http://192.168.2.64:7870`),
      not by an alias.
- [ ] Re-scan (button) picks up tools started/stopped since the last scan without
      an app restart; the status bar shows the spinner + "Scanning for local AI
      tools…" while it runs and clears after.

### Host scan (added 2026-12-07)
- [x] **Scan another computer**: typing `gx10` and pressing "Scan host" probes
      the well-known tool ports there and lists what it finds — llama.cpp with
      model chips + **Use**, ComfyUI with detail row + Generation tag — under a
      "Found on gx10:" header.
- [ ] A pasted URL with an explicit port (`http://gx10:9000`-style) also gets
      that port probed on top of the known list.
- [ ] An unresolvable/typo'd host shows "No AI tools found on …" — no crash,
      no stale rows, previous results are replaced only on success.
- [ ] **Register** on a host-scan result row persists it: the button disappears,
      a normal Rescan now finds the tool, and an offline row appears if it dies.

### Use & registration
- [x] **Use in chat** on a text tool creates the provider (name = tool name, model
      = first model found); Provider… shows it, the key field uses the keyring
      flow, and the chat model picker lists the tool's models.
- [ ] Using the same tool again updates the same provider record (no duplicate).
- [ ] **+ Register tool**: a custom endpoint (name, base URL, API flavor) is added
      and probed immediately; invalid URLs / empty names / duplicates are refused
      with a status message; the row appears (or stays "Not found").
- [ ] An offline registered endpoint keeps its row with "Last seen …"; Remove works.
- [ ] Module settings: "Scan when opened" off = no auto-scan; "Auto-rescan while
      open" re-probes every minute while the panel is open.

### Privacy & security
- [ ] Scanning contacts only the localhost defaults, registered URLs, and the
      one host typed into the host-scan field — no subnet sweep, no external
      calls (the probed count stays small and matches what was entered).
- [ ] A dead/slow endpoint never stalls the scan (2 s connect / 4 s total per probe).
- [ ] Persisting a tool happens only through user action — the Register button
      on a discovered row or the explicit form; a host scan lists but never
      persists. Probes send no credentials and follow no redirects.