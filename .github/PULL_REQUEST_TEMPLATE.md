<!--
Norn Studio branch model:
- `develop` is the integration branch — every pull request must base against
  it (Issues belong to the develop workflow, too).
- `main` only advances via controlled releases merged from `develop`;
  direct pushes to `main` are reserved for release moments.
-->

## What

<!-- One paragraph: what this change does. -->

## Why

<!-- The motivation: bug report, user request, roadmap item (link issues). -->

## Checks

- [ ] Base branch is `develop`, not `main`
- [ ] Gates pass locally: `cargo test` + `cargo clippy -D warnings` in
      `src-tauri`, `npm run check`, and audits stay clean (unfixable findings
      are surfaced, never silently allow-listed)