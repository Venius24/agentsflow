//! Outgoing notifications: the events the owner would get in Telegram, sent
//! to Slack, Discord, Mattermost, ntfy or a plain JSON endpoint.
//!
//! The destination is a third party and its URL is a credential, so two rules
//! hold everywhere in this file:
//! - a notification carries only gateway-authored text and a few short
//!   fields (task title, department, spend). Never agent output, a diff, file
//!   contents or a command line;
//! - the URL is never printed, logged or put into an error: only the host.

use crate::{
    home::{NotifyConfig, NotifyTarget},
    hub::Hub,
    i18n::{Lang, default_lang},
};
use agentsflow_events::{
    AgentId, Envelope, Event, Risk, RuleStatus, TaskSnapshot, TaskStatus, WorkInfo, WorkState,
    WorkflowStatus,
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::Notify, task::JoinHandle};

/// Notifications waiting for one destination; the oldest is dropped beyond it.
const QUEUE_LIMIT: usize = 100;

// ---------------------------------------------------------------- the message

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    NeedsOwner,
    Result,
    Stuck,
    Error,
    TaskCreated,
    SpendWarning,
    /// `doctor --live` only; never selectable in `events`.
    Test,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::NeedsOwner => "needs_owner",
            Self::Result => "result",
            Self::Stuck => "stuck",
            Self::Error => "error",
            Self::TaskCreated => "task_created",
            Self::SpendWarning => "spend_warning",
            Self::Test => "test",
        }
    }
    /// ntfy priority.
    fn priority(self) -> &'static str {
        match self {
            Self::NeedsOwner | Self::Stuck | Self::Error => "high",
            Self::TaskCreated => "low",
            Self::Result | Self::SpendWarning | Self::Test => "default",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Notification {
    pub kind: Kind,
    pub title: String,
    /// One or two lines.
    pub text: String,
    pub department: Option<String>,
    pub task_id: Option<String>,
    pub task_title: Option<String>,
    pub spend_usd: Option<f64>,
    pub timestamp_ms: u64,
    lang: Lang,
}

impl Notification {
    /// `title` and `text` are written by the gateway. Whatever is passed in is
    /// still cut and cleaned when the payload is built, but agent output does
    /// not belong here.
    pub fn new(lang: Lang, kind: Kind, title: &str, text: &str, timestamp_ms: u64) -> Self {
        Self {
            kind,
            title: title.to_owned(),
            text: text.to_owned(),
            department: None,
            task_id: None,
            task_title: None,
            spend_usd: None,
            timestamp_ms,
            lang,
        }
    }
    fn department(mut self, department: &str) -> Self {
        self.department = Some(department.to_owned());
        self
    }
    fn task(mut self, id: &str, title: &str) -> Self {
        self.task_id = Some(id.to_owned());
        self.task_title = Some(title.to_owned());
        self
    }
    fn spend(mut self, usd: f64) -> Self {
        self.spend_usd = Some(usd);
        self
    }

    /// The message `doctor --live` sends to every destination.
    pub fn test(lang: Lang) -> Self {
        Self::new(
            lang,
            Kind::Test,
            tr(lang, "Проверка уведомлений", "Notification test"),
            tr(
                lang,
                "Это проверочное сообщение agentsflow: настройка работает.",
                "This is a test message from agentsflow: the setup works.",
            ),
            now_ms(),
        )
    }

    pub fn payload(&self, format: &str) -> Payload {
        let clean = Clean::of(self);
        match format {
            "slack" => clean.slack(),
            "discord" => clean.discord(),
            "ntfy" => clean.ntfy(),
            _ => clean.json(),
        }
    }
}

fn tr(lang: Lang, ru: &'static str, en: &'static str) -> &'static str {
    match lang {
        Lang::Ru => ru,
        Lang::En => en,
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis().min(u128::from(u64::MAX)) as u64)
}

/// A request body and the headers that go with it.
#[derive(Debug)]
pub struct Payload {
    pub body: Vec<u8>,
    pub content_type: &'static str,
    pub headers: Vec<(&'static str, String)>,
}

/// Every field cut, cleaned and mention-proof: what actually leaves the machine.
struct Clean {
    kind: Kind,
    title: String,
    lines: Vec<String>,
    department: Option<String>,
    task_id: Option<String>,
    task_title: Option<String>,
    spend_usd: Option<f64>,
    timestamp_ms: u64,
    lang: Lang,
}

impl Clean {
    fn of(n: &Notification) -> Self {
        let field = |value: &Option<String>, max| {
            value
                .as_deref()
                .map(|v| plain(v, max))
                .filter(|v| !v.is_empty())
        };
        Self {
            kind: n.kind,
            title: plain(&n.title, 120),
            lines: n
                .text
                .lines()
                .map(|line| plain(line, 240))
                .filter(|line| !line.is_empty())
                .take(2)
                .collect(),
            department: field(&n.department, 80),
            task_id: field(&n.task_id, 80),
            task_title: field(&n.task_title, 160),
            spend_usd: n.spend_usd.filter(|n| n.is_finite() && *n >= 0.0),
            timestamp_ms: n.timestamp_ms,
            lang: n.lang,
        }
    }

    /// "Task: title · dept · $0.12", each part escaped by `escape`.
    fn meta(&self, escape: impl Fn(&str) -> String) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(title) = &self.task_title {
            parts.push(format!(
                "{}: {}",
                tr(self.lang, "Задача", "Task"),
                escape(title)
            ));
        }
        if let Some(department) = &self.department {
            parts.push(format!(
                "{}: {}",
                tr(self.lang, "Отдел", "Department"),
                escape(department)
            ));
        }
        if let Some(spend) = self.spend_usd {
            parts.push(format!(
                "{}: ${spend:.2}",
                tr(self.lang, "Потрачено", "Spent")
            ));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    fn json(&self) -> Payload {
        #[derive(Serialize)]
        struct Body<'a> {
            schema: u8,
            event: &'static str,
            title: &'a str,
            text: String,
            department: Option<&'a str>,
            task_id: Option<&'a str>,
            task_title: Option<&'a str>,
            spend_usd: Option<f64>,
            timestamp: String,
            timestamp_ms: u64,
            gateway_version: &'static str,
        }
        let body = Body {
            schema: 1,
            event: self.kind.name(),
            title: &self.title,
            text: self.lines.join("\n"),
            department: self.department.as_deref(),
            task_id: self.task_id.as_deref(),
            task_title: self.task_title.as_deref(),
            spend_usd: self.spend_usd,
            timestamp: crate::export::format_ts(self.timestamp_ms),
            timestamp_ms: self.timestamp_ms,
            gateway_version: env!("CARGO_PKG_VERSION"),
        };
        Payload {
            body: serde_json::to_vec(&body).expect("notification is serializable"),
            content_type: "application/json",
            headers: Vec::new(),
        }
    }

    fn slack(&self) -> Payload {
        let mut out = format!("*{}*", slack_escape(&self.title));
        for line in &self.lines {
            out.push('\n');
            out.push_str(&slack_escape(line));
        }
        if let Some(meta) = self.meta(slack_escape) {
            out.push_str(&format!("\n_{meta}_"));
        }
        Payload {
            body: serde_json::json!({ "text": out }).to_string().into_bytes(),
            content_type: "application/json",
            headers: Vec::new(),
        }
    }

    fn discord(&self) -> Payload {
        let mut out = format!("**{}**", discord_escape(&self.title));
        for line in &self.lines {
            out.push('\n');
            out.push_str(&discord_escape(line));
        }
        if let Some(meta) = self.meta(discord_escape) {
            out.push_str(&format!("\n*{meta}*"));
        }
        // No mention is parsed whatever the text says, and no link is expanded.
        let body = serde_json::json!({
            "content": out,
            "allowed_mentions": { "parse": [] },
            "flags": 4,
        });
        Payload {
            body: body.to_string().into_bytes(),
            content_type: "application/json",
            headers: Vec::new(),
        }
    }

    fn ntfy(&self) -> Payload {
        let mut out = self.lines.join("\n");
        if let Some(meta) = self.meta(str::to_owned) {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&meta);
        }
        Payload {
            body: out.into_bytes(),
            content_type: "text/plain; charset=utf-8",
            headers: vec![
                ("Title", header_text(&self.title)),
                ("Priority", self.kind.priority().to_owned()),
            ],
        }
    }
}

/// One line of plain text: controls and line breaks become spaces, the cut is
/// marked, and every `@` is broken with a zero-width space so that `@here`,
/// `@channel`, `@everyone` and `<@123>` mention nobody in any service. What
/// the diagnostic log would mask is masked here too.
fn plain(value: &str, max: usize) -> String {
    let value = crate::diag::redact(value);
    let flat: String = value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    let mut chars = flat.chars().peekable();
    for _ in 0..max {
        let Some(c) = chars.next() else { break };
        out.push(c);
        // `<!here>`, `<@U1>` and `<#C1>` are mentions in Slack and Discord.
        if c == '@' || (c == '<' && chars.peek().is_some_and(|n| matches!(n, '!' | '@' | '#'))) {
            out.push('\u{200b}');
        }
    }
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

/// Slack's mrkdwn: `& < >` are the control characters of links and mentions
/// (`<!here>`, `<@U1>`, `<https://x|y>`); `*`, `_`, `~` and the backtick
/// format text, so look-alikes stand in for them.
fn slack_escape(value: &str) -> String {
    let mut out = String::new();
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '*' => out.push('∗'),
            '~' => out.push('∼'),
            '`' => out.push('ʼ'),
            c => out.push(c),
        }
    }
    out
}

/// Discord's markdown: a backslash before every character that formats text,
/// makes a link or a mention.
fn discord_escape(value: &str) -> String {
    let mut out = String::new();
    for c in value.chars() {
        if "\\*_~`|>[]()<#".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// HTTP header values travel as ASCII: anything else goes as an RFC 2047
/// encoded word, which ntfy decodes.
fn header_text(value: &str) -> String {
    if value.is_ascii() {
        value.to_owned()
    } else {
        format!("=?UTF-8?B?{}?=", base64(value.as_bytes()))
    }
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

// ------------------------------------------------------- events to messages

pub type Pending = Box<dyn Fn(&AgentId, &str) -> bool>;

/// Turns the hub's durable events into notifications, at the same points where
/// the Telegram bridge speaks to the owner.
pub struct Mapper {
    lang: Lang,
    /// Whether a permission request still waits for the owner.
    pending: Pending,
    /// Department id to title; empty without `--home`.
    departments: BTreeMap<String, String>,
    start_ms: u64,
    work_seen: HashMap<String, String>,
    status_seen: HashMap<String, TaskStatus>,
    draft_seen: HashSet<String>,
}

impl Mapper {
    pub fn new(
        lang: Lang,
        pending: Pending,
        departments: BTreeMap<String, String>,
        start_ms: u64,
    ) -> Self {
        Self {
            lang,
            pending,
            departments,
            start_ms,
            work_seen: HashMap::new(),
            status_seen: HashMap::new(),
            draft_seen: HashSet::new(),
        }
    }

    fn note(&self, kind: Kind, ts: u64, title: &str, text: &str) -> Notification {
        Notification::new(self.lang, kind, title, text, ts)
    }

    pub fn handle(&mut self, envelope: &Envelope) -> Vec<Notification> {
        let ts = envelope.ts_ms;
        let l = self.lang;
        match &envelope.event {
            Event::PermissionRequest {
                id, tool, guard, ..
            } => {
                if !(self.pending)(&envelope.agent, id) {
                    return Vec::new();
                }
                let agent = envelope.agent.as_str();
                let n = match guard {
                    Some(note) => self.note(
                        Kind::NeedsOwner,
                        ts,
                        tr(
                            l,
                            "Опасная команда ждёт решения",
                            "A dangerous command awaits your decision",
                        ),
                        &format!(
                            "{agent}: {} {} (guard: {})",
                            tr(l, "инструмент", "tool"),
                            tool,
                            note.rule
                        ),
                    ),
                    None => self.note(
                        Kind::NeedsOwner,
                        ts,
                        tr(l, "Агент просит разрешение", "An agent asks for permission"),
                        &format!("{agent}: {} {tool}", tr(l, "инструмент", "tool")),
                    ),
                };
                vec![n]
            }
            Event::Mail {
                from,
                to,
                subject,
                body,
                ..
            } if *to == AgentId::orchestrator() => self.mail(ts, from, subject, body),
            Event::Rule {
                target,
                id,
                status: RuleStatus::Proposed,
                ..
            } => {
                let share = crate::rules::is_share(id);
                let n = self.note(
                    Kind::NeedsOwner,
                    ts,
                    if share {
                        tr(
                            l,
                            "Предложен факт для памяти проекта",
                            "A project memory fact is proposed",
                        )
                    } else {
                        tr(l, "Предложено правило", "A rule is proposed")
                    },
                    &format!(
                        "{target}: {}",
                        tr(l, "ждёт вашего решения", "awaits your decision")
                    ),
                );
                vec![if self.departments.contains_key(target) {
                    n.department(target)
                } else {
                    n
                }]
            }
            Event::Task { task } => match &task.work {
                Some(work) => self.work(ts, task, work),
                None => self.board(ts, task),
            },
            Event::Workflow {
                name,
                status,
                detail,
                ..
            } if matches!(status, WorkflowStatus::Finished | WorkflowStatus::Failed)
                && name != "orchestrator"
                && !self.departments.contains_key(name) =>
            {
                let n = match status {
                    WorkflowStatus::Finished => self.note(
                        Kind::Result,
                        ts,
                        tr(l, "Workflow завершён", "Workflow finished"),
                        name,
                    ),
                    _ if detail == "stopped" => return Vec::new(),
                    _ if detail.starts_with("until not satisfied") => self.note(
                        Kind::Stuck,
                        ts,
                        tr(l, "Ревью не пройдено", "The review did not pass"),
                        name,
                    ),
                    _ => self.note(
                        Kind::Error,
                        ts,
                        tr(l, "Workflow завершился с ошибкой", "Workflow failed"),
                        name,
                    ),
                };
                vec![n]
            }
            Event::Done { reason } => {
                // Department agents ("отдел:агент:задача") report through their task.
                if reason == "error" && !envelope.agent.as_str().contains(':') {
                    vec![self.note(
                        Kind::Error,
                        ts,
                        tr(
                            l,
                            "Ход агента завершился ошибкой",
                            "An agent turn ended with an error",
                        ),
                        envelope.agent.as_str(),
                    )]
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    /// Letters to the owner. Their bodies are agent output and never go out;
    /// the gateway's own notices are recognised by subject and retold in fixed words.
    fn mail(&self, ts: u64, from: &AgentId, subject: &str, body: &str) -> Vec<Notification> {
        let l = self.lang;
        if from.as_str() == crate::runs::NOTICE_FROM {
            if !subject.contains("лимит") && !subject.contains(" limit ") {
                return Vec::new();
            }
            let exhausted = subject.contains("исчерпан") || subject.contains("used up");
            let spent = number_after(body, "потратил $").or_else(|| number_after(body, " spent $"));
            let limit = number_after(body, " из $").or_else(|| number_after(body, " of $"));
            let text = match (spent, limit) {
                (Some(spent), Some(limit)) => match l {
                    Lang::Ru => format!("Потрачено ${spent:.2} из ${limit:.2} за месяц."),
                    Lang::En => format!("Spent ${spent:.2} of ${limit:.2} this month."),
                },
                _ => tr(l, "Месячный лимит отдела.", "The department monthly limit.").to_owned(),
            };
            let mut n = self.note(
                Kind::SpendWarning,
                ts,
                if exhausted {
                    tr(
                        l,
                        "Месячный лимит отдела исчерпан",
                        "Department monthly limit reached",
                    )
                } else {
                    tr(
                        l,
                        "Месячный лимит отдела кончается",
                        "Department monthly limit is running out",
                    )
                },
                &text,
            );
            if let Some(spent) = spent {
                n = n.spend(spent);
            }
            if let Some((id, _)) = self
                .departments
                .iter()
                .find(|(_, title)| body.contains(&format!("«{title}»")))
            {
                n = n.department(id);
            }
            return vec![n];
        }
        // The orchestrator speaks to the owner all day; departments run on
        // their own. Only a team without departments writes to the owner itself.
        if from.as_str() == crate::orchestrator::FROM || !self.departments.is_empty() {
            return Vec::new();
        }
        vec![self.note(
            Kind::NeedsOwner,
            ts,
            tr(l, "Агент написал вам", "An agent wrote to you"),
            from.as_str(),
        )]
    }

    /// A task of a department: the same transitions Telegram reports once each.
    fn work(&mut self, ts: u64, task: &TaskSnapshot, work: &WorkInfo) -> Vec<Notification> {
        let l = self.lang;
        let mut out = Vec::new();
        let base = |kind: Kind, title: &str, text: &str| {
            let n = Notification::new(l, kind, title, text, ts)
                .department(&work.department)
                .task(&task.id, &task.title);
            if work.cost_usd > 0.0 {
                n.spend(work.cost_usd)
            } else {
                n
            }
        };
        if work.comment_draft.is_some() {
            if self.draft_seen.insert(task.id.clone()) {
                out.push(base(
                    Kind::NeedsOwner,
                    tr(
                        l,
                        "Комментарий ждёт вашего слова",
                        "A comment awaits your approval",
                    ),
                    tr(
                        l,
                        "Отдел подготовил комментарий: опубликовать?",
                        "The department drafted a comment: publish it?",
                    ),
                ));
            }
        } else {
            self.draft_seen.remove(&task.id);
        }
        let open_questions = work.questions.iter().filter(|q| q.answer.is_none()).count();
        let stuck = (work.state == WorkState::Stuck).then(|| stuck_note(l, work));
        let signature = format!(
            "{:?}|{}|{}|{}|{}|{}",
            work.state,
            work.owner_review,
            open_questions,
            work.proposal.is_some(),
            work.silent_since_ms.is_some(),
            stuck.as_ref().map_or("", |(_, text)| text.as_str()),
        );
        let previous = self.work_seen.insert(task.id.clone(), signature.clone());
        if previous.as_ref() == Some(&signature) {
            return out;
        }
        match work.state {
            WorkState::Queued if previous.is_none() && task.created_ms >= self.start_ms => {
                out.push(base(
                    Kind::TaskCreated,
                    tr(l, "Новая задача", "A task was created"),
                    tr(
                        l,
                        "Задача стоит в очереди отдела.",
                        "The task is queued in the department.",
                    ),
                ));
            }
            WorkState::Waiting if work.proposal.is_some() => out.push(base(
                Kind::NeedsOwner,
                tr(l, "Предложен новый отдел", "A new department is proposed"),
                tr(
                    l,
                    "Оркестратор предлагает отдел для этой задачи.",
                    "The orchestrator proposes a department for this task.",
                ),
            )),
            WorkState::Waiting if open_questions > 0 => out.push(base(
                Kind::NeedsOwner,
                tr(l, "Вопрос к вам", "A question for you"),
                &match l {
                    Lang::Ru => format!("Вопросов без ответа: {open_questions}."),
                    Lang::En => format!("Unanswered questions: {open_questions}."),
                },
            )),
            // Internal results are accepted by the orchestrator.
            WorkState::Review if work.risk == Risk::Internal && !work.owner_review => {}
            WorkState::Review => out.push(base(
                Kind::NeedsOwner,
                if work.risk == Risk::External {
                    tr(
                        l,
                        "Результат уйдёт наружу: нужна ваша приёмка",
                        "The result goes outside: your acceptance is needed",
                    )
                } else {
                    tr(
                        l,
                        "Результат ждёт приёмки",
                        "A result awaits your acceptance",
                    )
                },
                tr(
                    l,
                    "Откройте задачу и примите результат или верните его.",
                    "Open the task to accept the result or send it back.",
                ),
            )),
            WorkState::Running if work.silent_since_ms.is_some() => out.push(base(
                Kind::NeedsOwner,
                tr(l, "Запуск молчит", "A run has gone quiet"),
                tr(
                    l,
                    "Решите: подождать, перезапустить шаг или остановить.",
                    "Decide whether to wait, restart the step or stop it.",
                ),
            )),
            WorkState::Done if task_is_top_level(work) => out.push(base(
                Kind::Result,
                tr(l, "Задача готова", "A task is done"),
                tr(
                    l,
                    "Результат сохранён, откройте задачу.",
                    "The result is saved: open the task.",
                ),
            )),
            WorkState::Stuck => {
                if let Some((Some(kind), text)) = stuck {
                    out.push(base(
                        kind,
                        if kind == Kind::Error {
                            tr(l, "Запуск завершился ошибкой", "A run failed")
                        } else {
                            tr(l, "Задача застряла", "A task is stuck")
                        },
                        &text,
                    ));
                }
            }
            _ => {}
        }
        out
    }

    /// A card of the shared board (a team without departments).
    fn board(&mut self, ts: u64, task: &TaskSnapshot) -> Vec<Notification> {
        let l = self.lang;
        let previous = self
            .status_seen
            .insert(task.id.clone(), task.status.clone());
        if previous.as_ref() == Some(&task.status) {
            return Vec::new();
        }
        let who = format!(
            "{}: {}",
            tr(l, "Исполнитель", "Assignee"),
            task.assignee.as_ref().map_or("-", AgentId::as_str)
        );
        let make = |kind, title: &str, text: String| {
            self.note(kind, ts, title, &text)
                .task(&task.id, &task.title)
        };
        match task.status {
            TaskStatus::Review => vec![make(
                Kind::NeedsOwner,
                tr(l, "Задача сдана на проверку", "A task is in review"),
                who,
            )],
            TaskStatus::Blocked => vec![make(
                Kind::Stuck,
                tr(l, "Задача застряла", "A task is blocked"),
                who,
            )],
            TaskStatus::Backlog | TaskStatus::Todo
                if previous.is_none() && task.created_ms >= self.start_ms =>
            {
                vec![make(
                    Kind::TaskCreated,
                    tr(l, "Новая задача", "A task was created"),
                    who,
                )]
            }
            _ => Vec::new(),
        }
    }
}

/// An order placed by another task only feeds that task.
fn task_is_top_level(work: &WorkInfo) -> bool {
    work.parent.is_none()
}

/// `stuck_reason` is the gateway's wording, but some reasons end in what the
/// agent said. Known reasons are retold in fixed words; an unknown one is a
/// failure and its text stays home. `None` for the kind: nothing to report.
fn stuck_note(lang: Lang, work: &WorkInfo) -> (Option<Kind>, String) {
    let reason = work.stuck_reason.as_deref().unwrap_or("");
    let is = |starts: &[&str]| starts.iter().any(|start| reason.starts_with(start));
    let known =
        |ru: &'static str, en: &'static str| (Some(Kind::Stuck), tr(lang, ru, en).to_owned());
    if is(&["ревью не пройдено", "the review did not pass"]) {
        known(
            "Ревью не пройдено за отведённые круги.",
            "The review did not pass within the allowed rounds.",
        )
    } else if is(&["превышено число шагов", "the workflow ran out of steps"]) {
        known(
            "Превышено число шагов workflow.",
            "The workflow ran out of steps.",
        )
    } else if is(&["вышло время", "time ran out"]) {
        known(
            "Вышло время, отведённое на задачу.",
            "The task ran out of time.",
        )
    } else if is(&["превышен бюджет", "task budget of"]) {
        known("Превышен бюджет задачи.", "The task budget was exceeded.")
    } else if is(&["кончился месячный", "the department's monthly limit"]) {
        known(
            "Кончился месячный лимит отдела.",
            "The department's monthly limit is used up.",
        )
    } else if is(&["сервер перезапущен", "the server restarted"]) {
        known(
            "Запуск оборвал перезапуск сервера.",
            "A restart of the gateway cut the run off.",
        )
    } else if is(&[
        "зависимость",
        "заказ другому отделу",
        "dependency ",
        "order for another department",
    ]) {
        known(
            "Зависимость отменена или заказ не принят.",
            "A dependency was cancelled or an order was refused.",
        )
    } else if reason.is_empty() {
        known("Задача остановлена.", "The task was stopped.")
    } else if is(&[
        "остановлено",
        "сервер остановлен",
        "молчал",
        "stopped",
        "the server stopped",
        "silent",
    ]) {
        // The owner stopped it (also from the card of a silent run), or the
        // gateway is shutting down.
        (None, String::new())
    } else {
        (
            Some(Kind::Error),
            tr(
                lang,
                "Запуск не удался. Подробности на странице, в карточке задачи.",
                "The run failed. The details are on the task card in the page.",
            )
            .to_owned(),
        )
    }
}

fn number_after(text: &str, marker: &str) -> Option<f64> {
    let rest = text.split_once(marker)?.1;
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

// ---------------------------------------------------------------- delivery

#[derive(Clone, Copy, Debug)]
pub struct Policy {
    pub timeout: Duration,
    pub tries: u32,
    /// Wait before the second try; doubles for the third.
    pub backoff: Duration,
    /// The longest `Retry-After` that is honoured.
    pub retry_after_cap: Duration,
}

impl Policy {
    pub const DEFAULT: Self = Self {
        timeout: Duration::from_secs(10),
        tries: 3,
        backoff: Duration::from_secs(1),
        retry_after_cap: Duration::from_secs(30),
    };
    /// One try, no waiting: `doctor --live` wants the answer, not persistence.
    pub const ONCE: Self = Self {
        tries: 1,
        ..Self::DEFAULT
    };
}

/// Why a delivery failed. Never carries the URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Status(u16),
    Timeout,
    Network,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Status(code) => write!(f, "HTTP {code}"),
            Self::Timeout => f.write_str("timeout"),
            Self::Network => f.write_str("network error"),
        }
    }
}

pub fn client(policy: Policy) -> anyhow::Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder();
    // Webhooks leave the machine like Telegram does: with a proxy set they go
    // through it and never directly. Loopback destinations stay direct.
    let proxy = crate::proxy::current();
    if let Some(url) = proxy.url() {
        let via = reqwest::Proxy::all(url)
            .map_err(|_| anyhow::anyhow!("invalid proxy"))?
            .no_proxy(reqwest::NoProxy::from_string("localhost,127.0.0.1,::1"));
        builder = builder.no_proxy().proxy(via);
    }
    builder
        .timeout(policy.timeout)
        // A redirect would carry the body to a place the owner did not choose.
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("agentsflow/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| anyhow::anyhow!("cannot create an HTTP client"))
}

/// Sends one notification. Retries network errors, timeouts, 5xx and 429 (a
/// `Retry-After` in seconds is honoured up to the cap); other answers are final.
/// Returns the HTTP status of the success.
pub async fn deliver(
    client: &reqwest::Client,
    target: &NotifyTarget,
    format: &str,
    notification: &Notification,
    policy: Policy,
) -> Result<u16, Failure> {
    let payload = notification.payload(format);
    let signature = target
        .secret
        .as_ref()
        .map(|key| format!("sha256={}", hex(&hmac_sha256(key, &payload.body))));
    let mut attempt = 0;
    loop {
        attempt += 1;
        let mut request = client
            .post(&target.url)
            .header(reqwest::header::CONTENT_TYPE, payload.content_type)
            .body(payload.body.clone());
        for (name, value) in &payload.headers {
            request = request.header(*name, value);
        }
        if let Some(signature) = &signature {
            request = request.header("X-Agentsflow-Signature", signature);
        }
        // `retry`: None is final; Some(wait) is a retry, with the server's wish if any.
        let (failure, retry) = match request.send().await {
            Ok(response) => {
                let status = response.status();
                if status.is_success() {
                    return Ok(status.as_u16());
                }
                let wait = response
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.trim().parse::<u64>().ok())
                    .map(Duration::from_secs);
                let retryable = status.as_u16() == 429 || status.is_server_error();
                (Failure::Status(status.as_u16()), retryable.then_some(wait))
            }
            Err(error) if error.is_timeout() => (Failure::Timeout, Some(None)),
            Err(_) => (Failure::Network, Some(None)),
        };
        let Some(wait) = retry.filter(|_| attempt < policy.tries) else {
            return Err(failure);
        };
        let wait = wait.map_or_else(
            || policy.backoff * 2u32.pow(attempt - 1),
            |wait| wait.min(policy.retry_after_cap),
        );
        tokio::time::sleep(wait).await;
    }
}

/// Bounded FIFO between the event loop and one destination's sender.
struct Queue {
    state: Mutex<QueueState>,
    wake: Notify,
    limit: usize,
}

struct QueueState {
    items: VecDeque<Notification>,
    closed: bool,
    /// The overflow was already logged and the queue has not emptied since.
    warned: bool,
}

/// What `push` did.
#[derive(Debug, PartialEq, Eq)]
enum Pushed {
    Kept,
    /// The oldest was dropped to make room; the first time since the queue was last empty.
    DroppedFirst,
    Dropped,
}

impl Queue {
    fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new(QueueState {
                items: VecDeque::new(),
                closed: false,
                warned: false,
            }),
            wake: Notify::new(),
            limit,
        }
    }
    fn push(&self, notification: Notification) -> Pushed {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut pushed = Pushed::Kept;
        if state.items.len() >= self.limit {
            state.items.pop_front();
            pushed = if std::mem::replace(&mut state.warned, true) {
                Pushed::Dropped
            } else {
                Pushed::DroppedFirst
            };
        }
        state.items.push_back(notification);
        drop(state);
        self.wake.notify_one();
        pushed
    }
    /// The next notification; `None` once the queue is closed and empty.
    async fn next(&self) -> Option<Notification> {
        loop {
            {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(item) = state.items.pop_front() {
                    return Some(item);
                }
                state.warned = false;
                if state.closed {
                    return None;
                }
            }
            self.wake.notified().await;
        }
    }
    fn close(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
        self.wake.notify_one();
    }
    #[cfg(test)]
    fn len(&self) -> usize {
        self.state.lock().unwrap().items.len()
    }
}

/// What `/api/state` and `home check` show of a destination: never the URL.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Info {
    pub host: String,
    pub format: String,
    pub events: Vec<String>,
}

/// One destination: a bounded queue and a background task that sends from it.
pub struct Destination {
    info: Info,
    departments: Vec<String>,
    queue: Arc<Queue>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Destination {
    pub fn start(config: &NotifyConfig, target: NotifyTarget) -> anyhow::Result<Self> {
        Self::spawn(config, target, Policy::DEFAULT, QUEUE_LIMIT)
    }

    fn spawn(
        config: &NotifyConfig,
        target: NotifyTarget,
        policy: Policy,
        limit: usize,
    ) -> anyhow::Result<Self> {
        let client = client(policy)?;
        let queue = Arc::new(Queue::new(limit));
        let info = Info {
            host: target.host.clone(),
            format: config.format.clone(),
            events: config.events.clone(),
        };
        let worker = tokio::spawn(send_loop(
            queue.clone(),
            client,
            target,
            config.format.clone(),
            policy,
        ));
        Ok(Self {
            info,
            departments: config.departments.clone(),
            queue,
            task: Mutex::new(Some(worker)),
        })
    }

    pub fn info(&self) -> &Info {
        &self.info
    }

    /// Whether the `events` and `departments` filters let this one through.
    pub fn wants(&self, notification: &Notification) -> bool {
        self.info
            .events
            .iter()
            .any(|event| event == notification.kind.name())
            && (self.departments.is_empty()
                || notification
                    .department
                    .as_ref()
                    .is_some_and(|department| self.departments.contains(department)))
    }

    /// Queues the notification if this destination wants it. Never waits.
    pub fn offer(&self, notification: &Notification) {
        if !self.wants(notification) {
            return;
        }
        if self.queue.push(notification.clone()) == Pushed::DroppedFirst {
            crate::server_diag!(
                "notify: the queue for {} is full, the oldest notifications are dropped",
                self.info.host
            );
        }
    }

    /// Stops accepting, lets what is queued go out for at most `wait`.
    pub async fn finish(&self, wait: Duration) {
        self.queue.close();
        let task = self.task.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut task) = task {
            if tokio::time::timeout(wait, &mut task).await.is_err() {
                task.abort();
            }
        }
    }
}

impl Drop for Destination {
    fn drop(&mut self) {
        self.queue.close();
    }
}

async fn send_loop(
    queue: Arc<Queue>,
    client: reqwest::Client,
    target: NotifyTarget,
    format: String,
    policy: Policy,
) {
    while let Some(notification) = queue.next().await {
        if let Err(failure) = deliver(&client, &target, &format, &notification, policy).await {
            crate::server_diag!(
                "notify: delivery to {} failed ({failure}); the {} notification is dropped",
                target.host,
                notification.kind.name()
            );
        }
    }
}

// ---------------------------------------------------------------- the notifier

/// All destinations and the task that feeds them from the hub.
pub struct Notifier {
    destinations: Arc<Vec<Destination>>,
    stop: tokio::sync::watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl Notifier {
    /// Subscribes to the hub (events from now on, not the history) and starts
    /// a sender per destination. Must run inside a `LocalSet`. `None` without destinations.
    pub fn start(
        configs: &[NotifyConfig],
        targets: Vec<NotifyTarget>,
        hub: &Hub,
        pending: Pending,
        departments: BTreeMap<String, String>,
    ) -> anyhow::Result<Option<Self>> {
        if configs.is_empty() {
            return Ok(None);
        }
        let destinations = configs
            .iter()
            .zip(targets)
            .map(|(config, target)| Destination::start(config, target))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let destinations = Arc::new(destinations);
        let (_history, events) = hub.subscribe();
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let mapper = Mapper::new(default_lang(), pending, departments, now_ms());
        let task = tokio::task::spawn_local(pump(events, mapper, destinations.clone(), stopped));
        Ok(Some(Self {
            destinations,
            stop,
            task: Some(task),
        }))
    }

    pub fn info(&self) -> Vec<Info> {
        self.destinations.iter().map(|d| d.info().clone()).collect()
    }

    /// Stops listening and gives what is already queued a few seconds to leave.
    pub async fn shutdown(mut self) {
        let _ = self.stop.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        for destination in self.destinations.iter() {
            destination.finish(Duration::from_secs(5)).await;
        }
    }
}

impl Drop for Notifier {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

async fn pump(
    mut events: tokio::sync::broadcast::Receiver<Envelope>,
    mut mapper: Mapper,
    destinations: Arc<Vec<Destination>>,
    mut stopped: tokio::sync::watch::Receiver<bool>,
) {
    use tokio::sync::broadcast::error::RecvError;
    loop {
        tokio::select! {
            biased;
            _ = stopped.changed() => break,
            event = events.recv() => match event {
                Ok(envelope) => {
                    for notification in mapper.handle(&envelope) {
                        for destination in destinations.iter() {
                            destination.offer(&notification);
                        }
                    }
                }
                // A burst the loop did not keep up with: carry on from the next event.
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            },
        }
    }
}

// ------------------------------------------------------- SHA-256 and HMAC

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// FIPS 180-4. No SHA-2 crate is a direct dependency, and this is short.
fn sha256(input: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut data = input.to_vec();
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&(input.len() as u64).wrapping_mul(8).to_be_bytes());
    for chunk in data.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, bytes) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes(bytes.try_into().expect("four bytes"));
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (value, add) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *value = value.wrapping_add(add);
        }
    }
    let mut result = [0; 32];
    for (bytes, value) in result.chunks_exact_mut(4).zip(state) {
        bytes.copy_from_slice(&value.to_be_bytes());
    }
    result
}

/// RFC 2104 with SHA-256.
fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&sha256(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = block.map(|v| v ^ 0x36).to_vec();
    inner.extend_from_slice(message);
    let mut outer = block.map(|v| v ^ 0x5c).to_vec();
    outer.extend_from_slice(&sha256(&inner));
    sha256(&outer)
}

// ------------------------------------------------------------------- tests

#[cfg(test)]
mod tests;
