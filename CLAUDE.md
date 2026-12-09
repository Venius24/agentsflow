# agentsflow

Rust gateway for a team of Claude Code and Codex CLI agents (repo Venius24/agentsflow). This file is read by both Claude Code (`CLAUDE.md`) and Codex (`AGENTS.md`, a symlink to it).

## Layout
- `crates/events`, `crates/adapters`, `crates/gateway`: Cargo workspace (edition 2024, Rust 1.85+).
- `web/index.html`: the whole UI, one file, no build step, no external dependencies.
- `workflows/`: workflow definitions. `deploy/`: service, autostart and local run scripts.
- `docs/departments.md`: departments mode (`serve --home`): tasks come as plain text from Telegram, an orchestrator hands them to departments.
- `specs/`, `PRODUCT.md`, `CHANGELOG.md`.

## Commands
- Build and test: `cargo build`, `cargo test` (run from the repo root).
- Run locally: `target\debug\agentsflow.exe serve --home C:/Users/Wonde/agentsflow-home` (add Telegram flags as in `serve-telegram.ps1`).

## Rules
- Work on the `work` branch. It already contains every `mg/*` branch; do not start from `master` (it is an empty initial commit locally, and origin/master lacks departments mode).
- Keep the UI in the single `web/index.html`; do not add a build step or external dependencies.
- Interface texts are Russian first, English second; docs and API are English or language-neutral.
- A gateway started from a session or Terminal tab dies with the Claude app. Use `deploy/autostart.ps1` for a lasting run.
- Do not commit secrets (`.env`, tokens, files under `agentsflow-home`).
