# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

Everything in 0.1.0 is the history up to the first release, summarized from the git log.

## [Unreleased]

## [0.2.0] - 2026-12-22

### Added

- English everywhere. The bot, the console, the gateway's notices and the instructions for the agents used to be mostly Russian; now they follow the system language (Russian if the system lists it, English otherwise) or `AGENTSFLOW_LANG`. `home init` and `team init` write their files in that language.
- Proxy for what the gateway sends out and starts: HTTP, HTTPS, SOCKS5 and Tor (`tor` is `socks5h://127.0.0.1:9050`). Set with `--proxy URL` (on `serve`, `flow`, `watch`, `doctor`, `claude`, `codex`), `AGENTSFLOW_PROXY` or `[proxy]` in `agentsflow.toml` (`url`, `telegram`, `github`, `agents`, `no_proxy`). It carries the bot's Telegram traffic and file transfers, the watcher's messages (not its local alive check), `gh` and the network `git` calls, and sets `HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY` and `NO_PROXY` (with loopback) for Claude, Codex and ACP agents. A department can have its own `proxy = "..."` or `proxy = "off"` in `department.toml`.
- The proxy address may hold a login and password, which are masked everywhere: log, errors, `/api/state`, `doctor`, Telegram and `Debug` output. `/api/state` has a `proxy` object, the page and the bot's "Team" screen show a proxy line, `home check` validates the settings, and `agentsflow doctor` reports the proxy, with `--live` whether its port accepts connections and whether Telegram answers through it.
- A configured proxy that does not answer is never bypassed: the request fails and the log names the (masked) proxy. The gateway cannot make an agent CLI use a proxy, and many Node-based CLIs ignore `socks5://` in `HTTPS_PROXY`; see the README.
- Department runs survive a gateway crash or restart. A run keeps a journal (`runs/<task>/state.json`, written atomically) with the current step, loop counters, outputs of finished steps, spend, active time and outward actions; after a start the task continues from the interrupted step in a fresh session, without running finished steps again. Budget and timeout count on from what was spent, downtime excluded; `max_parallel` and monthly limits apply.
- `on_restart = "resume" | "notify"` in a department's `[limits]`. A step that already did something outward, a second cut-off of the same step, or `notify` waits for the owner with the three choices of a silent run (wait, restart the step, stop). A journal that cannot be read is moved aside as `state.broken.json` and the task goes to the owner.
- A graceful stop (Ctrl+C, service stop) keeps the journal, so a planned restart continues the runs too.
- `home check` warns about a `live = true` department that continues runs by itself after a restart.
- Outbound notifications: `[[notify]]` tables in `agentsflow.toml` and the repeated `serve --notify URL` flag send the events Telegram reports to the owner (`needs_owner`, `result`, `stuck`, `error`, and optionally `task_created`, `spend_warning`) to Slack, Discord, Mattermost, ntfy or a JSON endpoint, with `events` and `departments` filters and an optional `X-Agentsflow-Signature: sha256=…` HMAC header (`secret_env`). Notifications carry no agent output, diffs, file contents or command text, and mentions are defused per format. The webhook URL is a credential: it can be read from an environment variable (`url_env`) and is never printed (host only) in the log, errors, `/api/state`, `doctor` or `home check`. Delivery runs in the background per destination with a bounded queue, a 10 s timeout and up to three tries for network errors, 5xx and 429. `doctor --home DIR --live` sends one test notification per destination, `home check` validates the table, and `/api/state` shows `notify: [{host, format, events}]`.
- A daily reminder about tasks that wait for the owner.

### Fixed

- `agentsflow doctor` on Windows found the shell script that npm puts next to `gemini.cmd` and `opencode.cmd` and reported that it could not start; it now picks the `.cmd` file.
- A bot message is not lost or repeated when the gateway restarts, and notices already delivered to Telegram are not sent again.
- A failure to write the board or a run journal is reported to the owner instead of passing unnoticed; the journal write is retried first.

### Changed

- The default language is no longer always Russian: on a system without Russian the bot and the console switch to English. Set `AGENTSFLOW_LANG=ru` to keep Russian.
- The README is now a short introduction in English; the full reference moved to `docs/reference.md` and `docs/reference.en.md`.
- After a restart the owner gets one message about all interrupted runs (continued and waiting for a decision) instead of one per run.

## [0.1.0] - 2026-11-16

### Added

#### Gateway, agents and workflows

- Russian and English web page, with a language switch.
- Live message and thinking text via transient SSE events, with `AGENTSFLOW_STREAM=off` as a fallback.
- A changes view for agent sessions and department tasks, with file and line comments.
- ACP client for Gemini, OpenCode and configurable ACP commands.
- Cargo workspace with an event model, a Claude Code adapter and a Codex adapter behind one `Agent` trait, and a hub with an SSE server and a web page.
- Workflow engine: steps, handoff between agents, review loops (the verdict must be the last line of the output), diffs synthesized for Claude edits, and headless `agentsflow flow`.
- Event journal (`.agentsflow/events.jsonl`, on by default; `--log FILE`, `--no-log`) and restoring the last events after a restart.
- Agent mail: mailboxes, the MCP tools `send_mail` and `check_inbox`, a mail workflow step, personal agent tokens, a compose form on the page, `cc` in mail steps, the `mail-team` workflow and `serve --mail-thread-limit`.
- Session export to Markdown or JSONL.
- A Stop button that interrupts the current turn of one agent.
- Team roster: any number of named agents (1 to 6) with roles, models and effort, the `pair` and `trio` presets, and `team init`, `team check`, `team show`.
- Per-member access: `mode` (`ask`, `auto`, `smart`, `bypass`) and `sandbox`, with `smart` mode that lets safe requests pass and sends guard-flagged ones to the owner.
- Command guard that refuses destructive shell commands before they are allowed.
- Task board: shared task cards for the orchestrator and the agents, MCP tools `list_my_tasks` and `update_task`, dispatch to an assignee by mail.
- Dashboard and kanban views, agent statistics, token and cost statistics.
- `agentsflow doctor` with a live check, and a test on a recorded real Claude turn that catches a change in the CLI output format.
- Agent errors with restart, a health endpoint, a diagnostic server log, and Codex token usage.
- Project picker: `serve --projects` switches the whole team to another folder from the page or Telegram.
- The program version is shown by `--version`, in `/api/state`, on the page and in Telegram.
- MIT license.

#### Telegram

- English bot interface, selectable per chat.
- Telegram bridge with notifications and permission buttons.
- A control panel with the same capabilities as the web page: team, requests, board, mail, workflows, statistics, log, export and help screens.

#### Departments mode (`serve --home`)

- Specification for departments and the orchestrator (`specs/001-departments`).
- A home folder with `agentsflow.toml` and departments (`department.toml`), `agentsflow home init` and `home check`.
- Department runs: a run queue, fresh sessions for each task, and budgets.
- An orchestrator that turns the owner's messages into department tasks, asks clarifying questions, proposes new departments, and accepts internal results.
- Department memory and owner-approved rules (committed to git and revertible), and a spend screen.
- Schedules (`[[schedule]]` with cron), and orders between departments.
- Reviewers: softer review, read-only Codex reviewers, and questions that skip review.
- Isolation of department folders, inputs from other departments copied into the run folder, and tokens shown next to dollars.
- Default roster: Codex writes, Sonnet reviews, Haiku takes small tasks, and a fallback agent takes over when the Codex limit is reached.
- Departments work in the owner's repositories, with solo and pair modes, and logins to sites for departments.
- Telegram: files from the owner, results back, and a reader in the chat.
- The "Сцена" ("Scene") page, where you watch department agents think and step in by note, with attaching and downloading task files, a result tab shown as a chat, and unread results.
- Mentor switch.
- Run supervision (restart or ask when a run goes silent), repository events as tasks, and the gateway watchdog (`agentsflow watch`).
- Deployment on a VPS (systemd units) and documentation for departments (`docs/departments.md`, `docs/vps.md`).

#### Release and community

- Release workflow that builds binaries for Linux x86_64, Windows x86_64, and macOS on Apple silicon and Intel, publishes SHA-256 checksums, and creates a GitHub release from a `v*` tag.
- `install.sh` (Linux, macOS) and `install.ps1` (Windows) that install the latest release into a user directory after verifying its checksum.
- English documentation: `README.en.md`, `docs/departments.en.md`, `docs/vps.en.md`, and language switch links in both language versions.
- `CONTRIBUTING.md`, `SECURITY.md`, this changelog, issue templates and a pull request template.

### Changed

- The web page was redesigned: the team overview became a transit diagram, with light and dark themes.
- `.gitattributes` was added so that the repository and checkouts use LF line endings.
- The page no longer drags the view back down while you scroll up.
- In departments mode the page always opens on the "Сцена".
- In departments mode the classic views left the page. The "Сцена" gained "Входящие" ("Inbox": orchestrator replies, task results and notices, with a reply to the orchestrator) and "Отделы и правила" ("Departments and rules": rule proposals, departments with spend and limits, schedules, recent rules, export). Add `?classic=1` to the address to bring back the classic button.

[Unreleased]: https://github.com/Venius24/agentsflow/compare/v0.2.0...master
[0.2.0]: https://github.com/Venius24/agentsflow/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/Venius24/agentsflow/releases/tag/v0.1.0
