//! `agentsflow doctor`: проверка окружения и, по желанию, живой прогон обоих агентов.
//! Живой прогон ловит смену формата вывода Claude или Codex, которую тесты без настоящих CLI не видят.

use crate::i18n::{say, sayf};
use agentsflow_adapters::{
    Agent,
    acp::{AcpOptions, AcpSession},
    claude::{ClaudeOptions, ClaudeSession},
    codex::{CodexOptions, CodexSession},
};
use agentsflow_events::Event;
use std::{path::PathBuf, process::Command, time::Duration};

const LIVE_PROMPT: &str = "Reply with the single word ok. Do not use any tools.";
const LIVE_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, PartialEq)]
pub struct Options {
    pub live: bool,
    pub codex_bin: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub proxy: Option<crate::proxy::RawUrl>,
    /// `--notify`, repeated: outgoing webhooks to check besides those of the home.
    pub notify: Vec<crate::home::NotifyConfig>,
}

impl Options {
    pub fn parse(args: &[String]) -> Option<Self> {
        let mut options = Self {
            live: false,
            codex_bin: None,
            home: None,
            proxy: None,
            notify: Vec::new(),
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--live" => options.live = true,
                "--proxy" => {
                    options.proxy = Some(
                        args.next()
                            .filter(|v| !v.is_empty() && !v.starts_with("--"))
                            .map(|v| crate::proxy::RawUrl::new(v.as_str()))?,
                    )
                }
                "--notify" => {
                    let value = args
                        .next()
                        .filter(|v| !v.is_empty() && !v.starts_with("--"))?;
                    options
                        .notify
                        .push(crate::home::NotifyConfig::from_flag(value));
                }
                "--home" => {
                    options.home = Some(
                        args.next()
                            .filter(|v| !v.is_empty() && !v.starts_with("--"))?
                            .into(),
                    );
                }
                "--codex-bin" => {
                    let value = args
                        .next()
                        .filter(|v| !v.is_empty() && !v.starts_with("--"))?;
                    options.codex_bin = Some(value.into());
                }
                _ => return None,
            }
        }
        Some(options)
    }
}

/// One line of the report: `✔` passed, `✖` failed, `·` informational.
#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    Ok(String),
    Fail(String),
    Info(String),
}

impl Line {
    pub fn render(&self) -> String {
        match self {
            Self::Ok(text) => format!("✔ {text}"),
            Self::Fail(text) => format!("✖ {text}"),
            Self::Info(text) => format!("· {text}"),
        }
    }
}

/// The file names a command may have, in the order to try them. On Windows npm
/// puts a shell script without an extension next to `name.cmd`: it cannot be
/// started, so names with an extension go first.
fn command_names(name: &str, windows: bool) -> Vec<String> {
    if windows {
        vec![
            format!("{name}.exe"),
            format!("{name}.cmd"),
            name.to_owned(),
        ]
    } else {
        vec![name.to_owned()]
    }
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let names = command_names(name, cfg!(windows));
    std::env::split_paths(&path)
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|candidate| candidate.is_file())
}

fn version(bin: &std::path::Path) -> Result<String, String> {
    let output = Command::new(bin)
        .arg("--version")
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(sayf!(
            "код выхода {:?}",
            "exit code {:?}",
            output.status.code()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_owned())
}

fn tool_line(label: &str, bin: Option<PathBuf>, hint: &str) -> (Line, Option<PathBuf>) {
    match bin {
        None => (
            Line::Fail(sayf!(
                "{label}: не найден. {hint}",
                "{label}: not found. {hint}"
            )),
            None,
        ),
        Some(bin) => match version(&bin) {
            Ok(text) => (
                Line::Ok(format!("{label}: {text} ({})", bin.display())),
                Some(bin),
            ),
            Err(error) => (
                Line::Fail(sayf!(
                    "{label}: {} не запускается: {error}",
                    "{label}: {} does not start: {error}",
                    bin.display()
                )),
                None,
            ),
        },
    }
}

async fn live_turn<A: Agent>(label: &str, mut agent: A) -> Line {
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(LIVE_TIMEOUT, async {
        agent.send(LIVE_PROMPT).await?;
        let (mut said, mut usage) = (false, false);
        loop {
            for event in agent.next_events().await? {
                match event {
                    Event::Message { delta: false, .. } => said = true,
                    Event::Usage { .. } => usage = true,
                    Event::PermissionRequest { id, .. } => agent.respond(&id, false).await?,
                    Event::Error { message } => anyhow::bail!(
                        "{}",
                        sayf!("ошибка агента: {message}", "agent error: {message}")
                    ),
                    Event::Done { .. } => return Ok::<_, anyhow::Error>((said, usage)),
                    _ => {}
                }
            }
        }
    })
    .await;
    let _ = agent.shutdown().await;
    let seconds = started.elapsed().as_secs_f32();
    match result {
        Err(_) => Line::Fail(sayf!(
            "{label}: нет ответа за {} с",
            "{label}: no answer in {} s",
            LIVE_TIMEOUT.as_secs()
        )),
        Ok(Err(error)) => Line::Fail(format!("{label}: {error:#}")),
        Ok(Ok((false, _))) => Line::Fail(sayf!(
            "{label}: ход закончился без ответа, возможно изменился формат вывода",
            "{label}: the turn ended without an answer, the output format may have changed"
        )),
        Ok(Ok((true, usage))) => Line::Ok(sayf!(
            "{label}: живой ход прошёл за {seconds:.1} с{}",
            "{label}: live turn passed in {seconds:.1} s{}",
            if usage {
                say(", расход токенов получен", ", token usage received")
            } else {
                ""
            }
        )),
    }
}

fn team_uses(team: &crate::team::Team, name: &str) -> bool {
    team.members.iter().any(|member| {
        matches!(
            (name, member.kind),
            ("gemini", agentsflow_events::AgentKind::Gemini)
                | ("opencode", agentsflow_events::AgentKind::Opencode)
        ) || (member.kind == agentsflow_events::AgentKind::Acp
            && member
                .command
                .as_ref()
                .and_then(|c| c.first())
                .and_then(|c| std::path::Path::new(c).file_stem())
                .is_some_and(|c| c.to_string_lossy().eq_ignore_ascii_case(name)))
    })
}

/// The proxy lines of the report. Everything printed is masked. Whether the
/// proxy's port accepts connections is always asked (a local, cheap look);
/// with `live` there is also
/// one real request to the Telegram API
/// through it (never around it).
async fn proxy_lines(settings: &crate::proxy::Settings, live: bool) -> Vec<Line> {
    let (Some(url), Some(label)) = (settings.url(), settings.masked()) else {
        return vec![Line::Info("proxy: not configured".into())];
    };
    let yes_no = |on: bool| if on { "on" } else { "off" };
    let state = settings.state();
    let mut lines = vec![Line::Info(format!(
        "proxy: {label} (Telegram {}, GitHub {}, agents {})",
        yes_no(state["telegram"] == true),
        yes_no(state["github"] == true),
        yes_no(state["agents"] == true),
    ))];
    if let Some((scheme, host, port)) = reqwest::Url::parse(url).ok().and_then(|parsed| {
        Some((
            parsed.scheme().to_owned(),
            parsed.host_str()?.trim_matches(['[', ']']).to_owned(),
            parsed.port_or_known_default().or(match parsed.scheme() {
                "socks5" | "socks5h" => Some(1080),
                _ => None,
            })?,
        ))
    }) {
        let kind = if scheme.starts_with("socks") {
            "SOCKS port"
        } else {
            "port"
        };
        let connected = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::TcpStream::connect((host.as_str(), port)),
        )
        .await
        .is_ok_and(|result| result.is_ok());
        let text = format!(
            "proxy {kind} {port}: {}",
            if connected {
                "accepts connections"
            } else {
                "not reachable"
            }
        );
        lines.push(if connected {
            Line::Info(text)
        } else {
            Line::Fail(text)
        });
    }
    if !live {
        return lines;
    }
    let api = std::env::var("AGENTSFLOW_TELEGRAM_API")
        .ok()
        .filter(|api| !api.trim().is_empty())
        .unwrap_or_else(|| "https://api.telegram.org".into());
    match crate::proxy::client(Some(url), Duration::from_secs(15)) {
        Ok(client) => match client
            .get(format!("{}/", api.trim_end_matches('/')))
            .send()
            .await
        {
            Ok(response) => lines.push(Line::Ok(format!(
                "proxy {label}: Telegram reachable (HTTP {})",
                response.status().as_u16()
            ))),
            Err(error) => lines.push(Line::Fail(format!(
                "proxy {label}: Telegram not reachable: {}",
                crate::proxy::describe_error(&error.without_url(), url)
            ))),
        },
        Err(error) => lines.push(Line::Fail(format!("proxy: {error}"))),
    }
    lines
}

/// The outgoing webhooks of the report: each one's host, format and events, and
/// with `--live` one test notification per destination. The URL is never shown.
async fn notify_lines(
    configs: &[crate::home::NotifyConfig],
    live: bool,
    policy: crate::notify::Policy,
) -> Vec<Line> {
    let mut lines = Vec::new();
    let lang = crate::i18n::default_lang();
    for (index, config) in configs.iter().enumerate() {
        let target = match config.resolve() {
            Ok(target) => target,
            Err(error) => {
                lines.push(Line::Fail(sayf!(
                    "уведомления #{}: {error:#}",
                    "notifications #{}: {error:#}",
                    index + 1
                )));
                continue;
            }
        };
        let what = sayf!(
            "{} (формат {}, события {})",
            "{} (format {}, events {})",
            target.host,
            config.format,
            config.events.join(",")
        );
        if !live {
            lines.push(Line::Info(sayf!(
                "уведомления: {what}; тестовое сообщение: doctor --live",
                "notifications: {what}; to send a test message: doctor --live"
            )));
            continue;
        }
        let client = match crate::notify::client(policy) {
            Ok(client) => client,
            Err(error) => {
                lines.push(Line::Fail(sayf!(
                    "уведомления: {}: {error:#}",
                    "notifications: {}: {error:#}",
                    target.host
                )));
                continue;
            }
        };
        let test = crate::notify::Notification::test(lang);
        lines.push(
            match crate::notify::deliver(&client, &target, &config.format, &test, policy).await {
                Ok(code) => Line::Ok(sayf!(
                    "уведомления: {what}: доставлено (HTTP {code})",
                    "notifications: {what}: delivered (HTTP {code})"
                )),
                Err(failure) => Line::Fail(sayf!(
                    "уведомления: {what}: не доставлено ({failure})",
                    "notifications: {what}: not delivered ({failure})"
                )),
            },
        );
    }
    lines
}

pub async fn run(options: Options) -> bool {
    let mut lines = Vec::new();
    let config = options
        .home
        .as_ref()
        .and_then(|home| crate::home::Config::load(home).ok())
        .map(|c| c.proxy)
        .unwrap_or_default();
    let env = std::env::var("AGENTSFLOW_PROXY").ok();
    let proxy = crate::proxy::Settings::resolve(options.proxy.as_ref(), env.as_deref(), &config);
    match &proxy {
        Ok(settings) => lines.extend(proxy_lines(settings, options.live).await),
        Err(error) => lines.push(Line::Fail(format!("proxy: {error:#}"))),
    }
    let agent_env = proxy
        .as_ref()
        .map(|settings| settings.agent_env(None))
        .unwrap_or_default();
    let (git, _) = tool_line(
        "git",
        find_on_path("git"),
        say(
            "Нужен для работы агентов с кодом.",
            "Agents need it to work with code.",
        ),
    );
    lines.push(git);
    let (claude, claude_bin) = tool_line(
        "claude",
        find_on_path("claude"),
        say(
            "Установите Claude Code и войдите в аккаунт.",
            "Install Claude Code and sign in.",
        ),
    );
    lines.push(claude);
    let codex_path = agentsflow_adapters::codex::find_binary(options.codex_bin.clone());
    let codex_found = if codex_path.is_absolute() || codex_path.components().count() > 1 {
        Some(codex_path)
    } else {
        find_on_path("codex")
    };
    let (codex, codex_bin) = tool_line(
        "codex",
        codex_found,
        say(
            "Установите Codex или укажите --codex-bin ПУТЬ либо переменную CODEX_BIN.",
            "Install Codex, or give its path with --codex-bin PATH or the CODEX_BIN variable.",
        ),
    );
    lines.push(codex);
    let configured_team = crate::team::Team::load("team.toml").ok();
    let home = match options.home.as_deref() {
        Some(path) => match crate::home::Home::load(path) {
            Ok(home) => Some(home),
            Err(error) => {
                lines.push(Line::Fail(format!("home: {error:#}")));
                None
            }
        },
        None => None,
    };
    let acp_tools = [("gemini", "--acp"), ("opencode", "acp")];
    let mut found_acp = Vec::new();
    for (name, arg) in acp_tools {
        if let Some(bin) = find_on_path(name) {
            let (line, found) = tool_line(name, Some(bin), "");
            lines.push(line);
            if let Some(bin) = found {
                found_acp.push((name, arg, bin));
            }
        } else {
            let required = configured_team
                .as_ref()
                .is_some_and(|team| team_uses(team, name))
                || home.as_ref().is_some_and(|home| {
                    home.departments
                        .values()
                        .any(|department| team_uses(&department.team, name))
                        || matches!(
                            (name, home.config.orchestrator.kind),
                            ("gemini", agentsflow_events::AgentKind::Gemini)
                                | ("opencode", agentsflow_events::AgentKind::Opencode)
                        )
                });
            lines.push(if required {
                Line::Fail(format!("{name}: not found"))
            } else {
                Line::Info(format!("{name}: not found"))
            });
        }
    }
    let telegram = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    lines.push(Line::Info(sayf!(
        "Telegram: токен {}, список пользователей {} (значения не показываются)",
        "Telegram: token {}, user list {} (values are not shown)",
        if telegram("AGENTSFLOW_TELEGRAM_TOKEN") {
            say("задан", "set")
        } else {
            say("не задан", "not set")
        },
        if telegram("AGENTSFLOW_TELEGRAM_USERS") {
            say("задан", "set")
        } else {
            say("не задан", "not set")
        },
    )));
    let mut webhooks = home
        .as_ref()
        .map(|home| home.config.notify.clone())
        .unwrap_or_default();
    webhooks.extend(options.notify.iter().cloned());
    lines.extend(notify_lines(&webhooks, options.live, crate::notify::Policy::ONCE).await);
    if options.live {
        println!(
            "{}",
            sayf!(
                "Живой прогон: каждый агент получает одну короткую задачу, это тратит немного токенов.",
                "Live check: each agent gets one short task, this spends a few tokens."
            )
        );
        let dir = std::env::temp_dir();
        if claude_bin.is_some() {
            match ClaudeSession::start(ClaudeOptions {
                model: Some("haiku".into()),
                cwd: Some(dir.clone()),
                mail: None,
                mcp: None,
                effort: None,
                bypass: false,
                add_dirs: Vec::new(),
                env: agent_env.clone(),
            })
            .await
            {
                Ok(session) => lines.push(
                    live_turn(say("claude (живой ход)", "claude (live turn)"), session).await,
                ),
                Err(error) => lines.push(Line::Fail(sayf!(
                    "claude: не удалось начать сессию: {error:#}",
                    "claude: could not start a session: {error:#}"
                ))),
            }
        }
        if codex_bin.is_some() {
            match CodexSession::start(CodexOptions {
                bin: codex_bin,
                cwd: Some(dir.clone()),
                env: agent_env.clone(),
                ..CodexOptions::default()
            })
            .await
            {
                Ok(session) => lines
                    .push(live_turn(say("codex (живой ход)", "codex (live turn)"), session).await),
                Err(error) => lines.push(Line::Fail(sayf!(
                    "codex: не удалось начать сессию: {error:#}",
                    "codex: could not start a session: {error:#}"
                ))),
            }
        }
        for (name, arg, bin) in found_acp {
            match AcpSession::start(AcpOptions {
                command: vec![bin.to_string_lossy().into_owned(), arg.into()],
                cwd: Some(dir.clone()),
                mail: None,
                diagnostic: Some(|line| crate::diag::diag("WARN", &format!("ACP: {line}"))),
                env: agent_env.clone(),
            })
            .await
            {
                Ok(session) => lines.push(live_turn(name, session).await),
                Err(error) => lines.push(Line::Fail(format!("{name}: {error:#}"))),
            }
        }
    } else {
        lines.push(Line::Info(
            say(
                "Живой прогон агентов: agentsflow doctor --live",
                "To check the agents live: agentsflow doctor --live",
            )
            .into(),
        ));
    }
    for line in &lines {
        println!("{}", line.render());
    }
    !lines.iter().any(|line| matches!(line, Line::Fail(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_prefers_names_that_can_be_started() {
        assert_eq!(
            command_names("gemini", true),
            ["gemini.exe", "gemini.cmd", "gemini"]
        );
        assert_eq!(command_names("gemini", false), ["gemini"]);
    }

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[tokio::test]
    async fn proxy_lines_are_masked_and_a_dead_proxy_is_reported() {
        let none = proxy_lines(&crate::proxy::Settings::default(), true).await;
        assert_eq!(none, [Line::Info("proxy: not configured".into())]);
        let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = dead.local_addr().unwrap().port();
        drop(dead);
        let url = format!("http://alice:hunter2@127.0.0.1:{port}");
        let settings = crate::proxy::Settings::with_url(Some(&url)).unwrap();
        let quiet = proxy_lines(&settings, false).await;
        // Without `--live`: the address and the port, but no request.
        assert_eq!(quiet.len(), 2);
        assert!(matches!(&quiet[1], Line::Fail(t) if t.contains("not reachable")));
        let live = proxy_lines(&settings, true).await;
        let text: Vec<String> = live.iter().map(Line::render).collect();
        let all = text.join("\n");
        assert!(!all.contains("hunter2") && !all.contains("alice"), "{all}");
        assert!(all.contains("http://***:***@127.0.0.1"), "{all}");
        assert!(
            live.iter()
                .any(|line| matches!(line, Line::Fail(t) if t.contains("not reachable"))),
            "{all}"
        );
        assert!(
            !live.iter().any(|line| matches!(line, Line::Ok(_))),
            "{all}"
        );
    }
    #[test]
    fn parses_options() {
        assert_eq!(
            Options::parse(&args(&[])),
            Some(Options {
                live: false,
                codex_bin: None,
                home: None,
                proxy: None,
                notify: Vec::new()
            })
        );
        assert_eq!(
            Options::parse(&args(&["--live", "--codex-bin", "x"])),
            Some(Options {
                live: true,
                codex_bin: Some("x".into()),
                home: None,
                proxy: None,
                notify: Vec::new()
            })
        );
        assert!(Options::parse(&args(&["--codex-bin"])).is_none());
        assert!(Options::parse(&args(&["--bogus"])).is_none());
    }

    #[test]
    fn detects_home_department_agents() {
        let root = std::env::temp_dir().join(format!("agentsflow-doctor-{}", uuid::Uuid::new_v4()));
        let department = root.join("departments").join("general");
        std::fs::create_dir_all(&department).unwrap();
        std::fs::write(root.join("agentsflow.toml"), "").unwrap();
        std::fs::write(department.join("department.toml"), "id = \"general\"\ntitle = \"General\"\ndescription = \"Test\"\n[[agent]]\nid = \"a\"\nkind = \"gemini\"\nroles = [\"doer\"]\n[[agent]]\nid = \"b\"\nkind = \"opencode\"\nroles = [\"reviewer\"]\n[[step]]\nid = \"do\"\nagent = \"a\"\nprompt = \"{brief}\"\n").unwrap();
        let home = crate::home::Home::load(&root).unwrap();
        let team = &home.departments["general"].team;
        assert!(team_uses(team, "gemini") && team_uses(team, "opencode"));
        assert_eq!(
            Options::parse(&args(&["--home", "my-home"])).unwrap().home,
            Some("my-home".into())
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn missing_tool_is_a_failure_with_a_hint() {
        let (line, bin) = tool_line("claude", None, "Установите.");
        assert!(bin.is_none());
        assert_eq!(line, Line::Fail("claude: не найден. Установите.".into()));
        assert_eq!(line.render(), "✖ claude: не найден. Установите.");
    }

    #[test]
    fn broken_binary_is_reported() {
        let (line, bin) = tool_line(
            "codex",
            Some(PathBuf::from("definitely-not-a-real-binary")),
            "",
        );
        assert!(bin.is_none());
        assert!(matches!(line, Line::Fail(text) if text.contains("не запускается")));
    }

    struct Scripted(Vec<Event>);
    impl Agent for Scripted {
        async fn send(&mut self, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn next_events(&mut self) -> anyhow::Result<Vec<Event>> {
            Ok(std::mem::take(&mut self.0))
        }
        async fn respond(&mut self, _: &str, _: bool) -> anyhow::Result<()> {
            Ok(())
        }
        async fn shutdown(self) -> anyhow::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn live_turn_detects_missing_answer_and_errors() {
        let message = Event::Message {
            role: agentsflow_events::Role::Assistant,
            text: "ok".into(),
            delta: false,
        };
        let done = Event::Done {
            reason: "success".into(),
        };
        let line = live_turn("a", Scripted(vec![message.clone(), done.clone()])).await;
        assert!(matches!(line, Line::Ok(text) if text.contains("живой ход прошёл")));
        let line = live_turn("a", Scripted(vec![done])).await;
        assert!(matches!(line, Line::Fail(text) if text.contains("без ответа")));
        let line = live_turn(
            "a",
            Scripted(vec![Event::Error {
                message: "boom".into(),
            }]),
        )
        .await;
        assert!(matches!(line, Line::Fail(text) if text.contains("boom")));
    }

    async fn hook(status: u16) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = seen.clone();
        let app = axum::Router::new().route(
            "/hook/credential",
            axum::routing::post(move |body: String| {
                let sink = sink.clone();
                async move {
                    sink.lock().unwrap().push(body);
                    axum::http::StatusCode::from_u16(status).unwrap()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/hook/credential", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (url, seen)
    }

    #[tokio::test]
    async fn live_check_sends_one_test_notification_per_destination() {
        let (ok_url, ok_seen) = hook(200).await;
        let (bad_url, bad_seen) = hook(404).await;
        let configs = [
            crate::home::NotifyConfig::from_flag(&ok_url),
            crate::home::NotifyConfig::from_flag(&format!("slack={bad_url}")),
            crate::home::NotifyConfig::from_flag("env:AGENTSFLOW_TEST_URL_NOT_SET_3"),
        ];
        let lines = notify_lines(&configs, true, crate::notify::Policy::ONCE).await;
        assert_eq!(lines.len(), 3);
        assert!(
            matches!(&lines[0], Line::Ok(text) if text.contains("127.0.0.1") && text.contains("доставлено (HTTP 200)"))
        );
        assert!(
            matches!(&lines[1], Line::Fail(text) if text.contains("не доставлено (HTTP 404)") && text.contains("slack"))
        );
        assert!(
            matches!(&lines[2], Line::Fail(text) if text.contains("AGENTSFLOW_TEST_URL_NOT_SET_3"))
        );
        for line in &lines {
            let shown = line.render();
            assert!(
                !shown.contains("credential") && !shown.contains("/hook"),
                "{shown}"
            );
        }
        // One try each (a 404 is final anyway), and the body is the test message.
        let body: serde_json::Value = serde_json::from_str(&ok_seen.lock().unwrap()[0]).unwrap();
        assert_eq!(body["event"], "test");
        assert_eq!(ok_seen.lock().unwrap().len(), 1);
        assert!(bad_seen.lock().unwrap()[0].contains("\"text\""));
    }

    #[tokio::test]
    async fn without_live_nothing_is_sent() {
        let (url, seen) = hook(200).await;
        let lines = notify_lines(
            &[crate::home::NotifyConfig::from_flag(&url)],
            false,
            crate::notify::Policy::ONCE,
        )
        .await;
        assert!(
            matches!(&lines[0], Line::Info(text) if text.contains("127.0.0.1") && text.contains("--live"))
        );
        assert!(!lines[0].render().contains("credential"));
        assert!(seen.lock().unwrap().is_empty());
        assert!(
            Options::parse(&args(&[
                "--home",
                "h",
                "--live",
                "--notify",
                "https://ntfy.sh/t"
            ]))
            .is_some_and(|o| o.notify.len() == 1 && o.live)
        );
        assert!(Options::parse(&args(&["--notify"])).is_none());
    }
}
