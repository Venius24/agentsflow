# agentsflow

**English** · [Русский](README.ru.md)

Text a task to a Telegram bot. A team of Claude Code and Codex agents on your own computer does it, reviews it, and brings you the result to accept.

![One message becomes two tasks: a bug fix goes through a doer and a reviewer, then an announcement waits for the owner](docs/media/demo.gif)

*A real run, sped up. One message became two tasks. Codex found the bug, fixed it and added a test, Claude reviewed it, and the announcement stopped to wait for the owner.*

agentsflow is one program (Rust, no database, no cloud service). It starts the `claude` and `codex` command-line tools you already have and signed in to, and runs them as departments with rules, memory and budgets.

## How it works

1. **You write in plain words**, in Telegram or on the local web page. One message can hold several unrelated tasks.
2. **An orchestrator sorts it.** It splits the message into tasks, picks a department for each, and asks you first when the work would otherwise be guesswork.
3. **A department does the work** in fresh sessions: one agent does it, another reviews it, and comments go back until the review passes or the round limit is reached. By default Codex writes and Claude reviews.
4. **You accept what matters.** Internal results are accepted by the orchestrator. Anything that leaves your computer (a post, a letter, a change in someone else's system) is marked external and waits for you.

## Install

You need the [Claude Code](https://code.claude.com/docs) and [Codex](https://github.com/openai/codex) command-line tools, installed and signed in.

```sh
# Linux and macOS: installs to ~/.local/bin
curl -fsSL https://raw.githubusercontent.com/Venius24/agentsflow/master/install.sh | sh
```

```powershell
# Windows (PowerShell): installs to %LOCALAPPDATA%\agentsflow\bin
irm https://raw.githubusercontent.com/Venius24/agentsflow/master/install.ps1 | iex
```

The script downloads the latest release, verifies its SHA-256 checksum and changes nothing else on your system. You can also take an archive from [Releases](https://github.com/Venius24/agentsflow/releases) or [build from source](docs/reference.en.md#install).

## First task

```sh
agentsflow doctor                 # are git, claude and codex found?
agentsflow home init ~/home       # settings, orchestrator and a general department
agentsflow serve --home ~/home    # prints a link to the local page
```

Open the link, press "New task" and write what you need. If a task fits no department, the orchestrator proposes a new one and waits for your yes.

To use it from your phone, create a bot with @BotFather and start with:

```sh
export AGENTSFLOW_TELEGRAM_TOKEN=...     # from @BotFather
export AGENTSFLOW_TELEGRAM_USERS=...     # your numeric ID, from @userinfobot
agentsflow serve --home ~/home --telegram
```

To keep it running on a server, see [the VPS guide](docs/vps.en.md).

Only want two agents side by side on one project, without departments? `agentsflow serve --cwd path/to/project`.

## What you get

- **Departments.** Each has its own rules, memory, agents, workflow, budget and schedule, in plain text files in a git repository. Agents propose new rules, and only you approve them.
- **Budgets.** A limit per task and per month. A task that goes over its limit stops and tells you.
- **Work that survives a restart.** If the program or the computer goes down, a task continues from the interrupted step. If that step had already done something outside, it asks you first.
- **Silence is noticed.** An agent that hangs is restarted once, then you are asked.
- **A command guard.** Known destructive commands (`rm -rf` outside the project, `git push --force`, `git reset --hard`, disk and SQL wipes) are denied or need your double confirmation.
- **GitHub in and out.** A failed CI run, a labelled issue or a `/agent` comment can become a task. The result can come back as a draft pull request, which only you merge.
- **The same controls in Telegram and on the page:** tasks, files, results, diffs, approvals, spend. There are notifications for Slack, Discord, Mattermost and ntfy too.

![The task board: the bug fix is done, the announcement waits for the owner](docs/media/board.png)

## What it costs

agentsflow is free. The agents spend your own Claude and Codex plans or API credit. In our runs, sorting a message costs about $0.08 and a short department task $0.20–0.40 at Claude's reported prices. Codex reports tokens but no price, so its work counts toward the dollar budget only after you set prices in `agentsflow.toml`.

## Limits you should know

- **The guard is not a sandbox.** It recognizes known dangerous commands by their text. A script that does the harm by itself will get past it. Run agentsflow where you would run Claude Code or Codex on their own.
- **Your Telegram account becomes a key to your computer.** Allow only yourself and turn on two-factor authentication.
- It serves one owner on one machine. There are no user accounts, and the page listens on `127.0.0.1` only.
- It depends on the output formats of `claude` and `codex`, and an update of either can break it. After an update run `agentsflow doctor --live`.
- The project is young, version 0.2. Please [report what breaks](https://github.com/Venius24/agentsflow/issues).

The full threat model is in [SECURITY.md](SECURITY.md).

## Documentation

- [Departments](docs/departments.en.md): how tasks run, `department.toml`, memory, schedules, GitHub, Telegram
- [Reference](docs/reference.en.md): commands, teams, permissions, proxy, notifications, workflows, HTTP API
- [Server installation](docs/vps.en.md)
- [Contributing](CONTRIBUTING.md) and [changelog](CHANGELOG.md)

The interface, the bot and the docs are in English and Russian. The language follows your system, or `AGENTSFLOW_LANG=en`.

## License

[MIT](LICENSE)
