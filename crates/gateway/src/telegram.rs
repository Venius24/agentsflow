use crate::i18n::{self, Lang, tr};
use crate::{
    hub::{Hub, HubError, NewTask, ResolutionOrigin},
    runtime::Agents,
    team::Team,
};
use agentsflow_events::{AgentId, Envelope, Event, Role, WorkflowStatus};
use anyhow::{Result, bail};
use frankenstein::{AsyncTelegramApi, client_reqwest::Bot};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot, watch};

pub(crate) mod files;
mod reader;
mod screens;

#[derive(Clone)]
pub struct Control {
    pub specs: Vec<crate::workflow::Spec>,
    pub manager: crate::workflow::Manager,
    pub projects: Option<crate::projects::Control>,
    pub announce: Option<String>,
    /// Department runs of `serve --home`.
    pub runs: Option<crate::runs::Runs>,
}

#[derive(Clone)]
pub struct Config {
    token: String,
    users: Vec<i64>,
    api: String,
    prompts: bool,
    client: reqwest::Client,
    /// The proxy of this client, kept to name it in the log (always masked).
    proxy: Option<String>,
}

impl Config {
    pub(crate) fn token(&self) -> &str {
        &self.token
    }
    pub(crate) fn users(&self) -> &[i64] {
        &self.users
    }
    pub(crate) fn api(&self) -> &str {
        &self.api
    }
    pub fn from_env() -> Result<Self> {
        let token = std::env::var("AGENTSFLOW_TELEGRAM_TOKEN").unwrap_or_default();
        let users = std::env::var("AGENTSFLOW_TELEGRAM_USERS").unwrap_or_default();
        let api = std::env::var("AGENTSFLOW_TELEGRAM_API")
            .unwrap_or_else(|_| "https://api.telegram.org".into());
        let mut config = Self::parse(token, &users, api)?;
        config.prompts = std::env::var("AGENTSFLOW_TELEGRAM_PROMPTS").as_deref() != Ok("0");
        Ok(config)
    }

    fn parse(token: String, users: &str, api: String) -> Result<Self> {
        if token.trim().is_empty() {
            bail!("set AGENTSFLOW_TELEGRAM_TOKEN");
        }
        let mut seen = HashSet::new();
        let mut parsed = Vec::new();
        for part in users.split(',') {
            let id = part.trim().parse::<i64>().ok().filter(|id| *id > 0)
                .ok_or_else(|| anyhow::anyhow!("set AGENTSFLOW_TELEGRAM_USERS to numeric user IDs; send a message to @userinfobot to find your ID"))?;
            if seen.insert(id) {
                parsed.push(id);
            }
        }
        let users = parsed;
        if users.is_empty() {
            bail!(
                "set AGENTSFLOW_TELEGRAM_USERS to numeric user IDs; send a message to @userinfobot to find your ID"
            );
        }
        Ok(Self {
            token,
            users,
            api,
            prompts: true,
            client: crate::proxy::client(None, Duration::from_secs(500))?,
            proxy: None,
        })
    }

    /// Base of file downloads; holds the token, so it never goes to a message or log.
    fn file_url(&self) -> String {
        format!("{}/file/bot{}", self.api.trim_end_matches('/'), self.token)
    }

    pub(crate) fn set_proxy(&mut self, url: Option<&str>) -> Result<()> {
        self.client = crate::proxy::client(url, Duration::from_secs(500))?;
        self.proxy = url.map(str::to_owned);
        Ok(())
    }

    /// A transport failure while a proxy is set: said in the log with the
    /// proxy named (masked) and the error stripped of credentials. API
    /// answers (the bot's own errors) are not the proxy's doing.
    fn log_transport_error(&self, action: &str, result: &Result<Value, frankenstein::Error>) {
        let (Some(url), Err(error)) = (&self.proxy, result) else {
            return;
        };
        if matches!(error, frankenstein::Error::Api(_)) {
            return;
        }
        crate::server_diag!(
            "telegram: {action} through proxy {} failed: {}; no direct fallback, retrying",
            crate::proxy::masked(url),
            crate::proxy::describe_error(error, url)
        );
    }

    fn bot(&self) -> Bot {
        Bot::builder()
            .api_url(format!(
                "{}/bot{}",
                self.api.trim_end_matches('/'),
                self.token
            ))
            .client(self.client.clone())
            .build()
    }
}

/// How much of a mail fits into the chat: Telegram allows 4096 characters.
const MAIL_DIRECT_LIMIT: usize = 3500;
const UPDATE_TEXT_LIMIT: usize = 16 * 1024;
const UPDATE_IDS_LIMIT: usize = 2048;

fn limit_update_text(text: &str) -> &str {
    let mut end = text.len().min(UPDATE_TEXT_LIMIT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// A bounded list of ids kept on disk: the updates taken from Telegram, and
/// the gateway's notices already delivered to the owner.
struct SavedIds<T = i64> {
    path: Option<std::path::PathBuf>,
    ids: VecDeque<T>,
}

impl<T> Default for SavedIds<T> {
    fn default() -> Self {
        Self {
            path: None,
            ids: VecDeque::new(),
        }
    }
}

impl<T: Clone + PartialEq + serde::Serialize + serde::de::DeserializeOwned> SavedIds<T> {
    fn open(path: Option<std::path::PathBuf>) -> Self {
        let mut ids = Self {
            path,
            ..Self::default()
        };
        if let Some(path) = &ids.path {
            match std::fs::read(path) {
                Ok(bytes) => match serde_json::from_slice(&bytes) {
                    Ok(saved) => ids.ids = saved,
                    Err(error) => crate::server_diag!(
                        "telegram: список {} повреждён: {error}",
                        path.display()
                    ),
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    crate::server_diag!("telegram: список {} не прочитан: {error}", path.display())
                }
            }
        }
        ids
    }

    fn save(&mut self, id: T) -> std::io::Result<()> {
        use std::io::Write;

        if !self.ids.contains(&id) {
            self.ids.push_back(id);
            while self.ids.len() > UPDATE_IDS_LIMIT {
                self.ids.pop_front();
            }
        }
        if let Some(path) = &self.path {
            let temp = path.with_extension("tmp");
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut file = std::fs::File::create(&temp)?;
            serde_json::to_writer(&mut file, &self.ids)?;
            file.flush()?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(temp, path)?;
        }
        Ok(())
    }
}
const MAIL_PREVIEW_LIMIT: usize = 400;

/// The status screen's line about the proxy (masked); none without a proxy.
fn proxy_line(lang: Lang, settings: &crate::proxy::Settings, token: &str) -> Option<String> {
    let url = settings.masked()?;
    Some(i18n::render(
        lang,
        "🌐 Прокси: {url}",
        &[("url", &message_text(&url, token, 200))],
    ))
}

fn message_text(text: &str, token: &str, limit: usize) -> String {
    let source = redact(text, token);
    let mut result = String::new();
    for c in source.chars() {
        let encoded = match c {
            '&' => "&amp;",
            '<' => "&lt;",
            '>' => "&gt;",
            '"' => "&quot;",
            _ => "",
        };
        let size = if encoded.is_empty() {
            1
        } else {
            encoded.chars().count()
        };
        if result.chars().count() + size > limit {
            break;
        }
        if encoded.is_empty() {
            result.push(c);
        } else {
            result.push_str(encoded);
        }
    }
    result
}

fn redact(text: &str, token: &str) -> String {
    let mut source = text.replace(token, "[redacted]");
    while let Some(start) = source.to_ascii_lowercase().find("token=") {
        let end = source[start..]
            .find(|c: char| c.is_whitespace() || c == '&')
            .map_or(source.len(), |i| start + i);
        source.replace_range(start..end, "[redacted]");
    }
    source
}

struct TemporaryCommand(std::path::PathBuf);
impl Drop for TemporaryCommand {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn menu_keyboard_for(lang: Lang) -> Value {
    json!({"keyboard":[[{"text":tr(lang, "👥 Команда")},{"text":tr(lang, "🔐 Запросы")}],[{"text":tr(lang, "📋 Доска")},{"text":tr(lang, "✉ Почта")}],[{"text":tr(lang, "⚙ Ещё")}]],"resize_keyboard":true,"is_persistent":true})
}

#[cfg(test)]
fn menu_keyboard() -> Value {
    menu_keyboard_for(Lang::Ru)
}

fn bot_commands() -> Value {
    bot_commands_for(i18n::default_lang())
}

fn bot_commands_for(lang: Lang) -> Value {
    json!({"commands":[
        {"command":"team","description":tr(lang, "Команда")},
        {"command":"requests","description":tr(lang, "Запросы на разрешение")},
        {"command":"board","description":tr(lang, "Доска задач")},
        {"command":"task","description":tr(lang, "Новая задача")},
        {"command":"files","description":tr(lang, "Результаты и файлы задач")},
        {"command":"mentor","description":tr(lang, "Наставник: сильная модель ведёт задачи")},
        {"command":"mail","description":tr(lang, "Почта")},
        {"command":"ask","description":tr(lang, "Написать агенту")},
        {"command":"agent","description":tr(lang, "Карточка агента")},
        {"command":"stop","description":tr(lang, "Остановить агента")},
        {"command":"run","description":tr(lang, "Запустить workflow")},
        {"command":"stats","description":tr(lang, "Статистика")},
        {"command":"log","description":tr(lang, "Что делал агент")},
        {"command":"export","description":tr(lang, "Экспорт переписки")},
        {"command":"mute","description":tr(lang, "Тишина")},
        {"command":"unmute","description":tr(lang, "Включить звук")},
        {"command":"status","description":tr(lang, "Состояние команды")},
        {"command":"more","description":tr(lang, "Другие действия")},
        {"command":"help","description":tr(lang, "Помощь")},
        {"command":"lang","description":tr(lang, "Язык")}
    ]})
}

/// Minutes east of UTC for the times the bot shows, from `utc_offset` of the home.
static DISPLAY_OFFSET_MINUTES: std::sync::OnceLock<i32> = std::sync::OnceLock::new();

pub fn set_display_offset(minutes: i32) {
    let _ = DISPLAY_OFFSET_MINUTES.set(minutes);
}

fn format_time(timestamp_ms: u64, now_ms: u64) -> String {
    format_time_for(Lang::Ru, timestamp_ms, now_ms)
}

fn format_time_for(lang: Lang, timestamp_ms: u64, now_ms: u64) -> String {
    format_time_at_for(
        lang,
        timestamp_ms,
        now_ms,
        DISPLAY_OFFSET_MINUTES.get().copied().unwrap_or(0),
    )
}

#[cfg(test)]
fn format_time_at(timestamp_ms: u64, now_ms: u64, offset_minutes: i32) -> String {
    format_time_at_for(Lang::Ru, timestamp_ms, now_ms, offset_minutes)
}

fn format_time_at_for(lang: Lang, timestamp_ms: u64, now_ms: u64, offset_minutes: i32) -> String {
    let shift = |ms: u64| ms.saturating_add_signed(i64::from(offset_minutes) * 60_000);
    let seconds = shift(timestamp_ms) / 1000;
    let days = seconds / 86_400;
    let time = format!("{:02}:{:02}", seconds % 86_400 / 3600, seconds % 3600 / 60);
    let today = shift(now_ms) / 86_400_000;
    if days == today {
        return time;
    }
    if days.checked_add(1) == Some(today) {
        return i18n::render(lang, "вчера {time}", &[("time", &time)]);
    }
    let z = days as i64 + 719_468;
    let era = z / 146_097;
    let day = z - era * 146_097;
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day_of_year = day - (365 * year + year / 4 - year / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day_of_month = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = month_index + if month_index < 10 { 3 } else { -9 };
    format!("{day_of_month:02}.{month:02} {time}")
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

#[cfg(test)]
fn resolution_label(origin: Option<ResolutionOrigin>, allow: bool, rule: &str) -> String {
    resolution_label_for(Lang::Ru, origin, allow, rule)
}
fn resolution_label_for(
    lang: Lang,
    origin: Option<ResolutionOrigin>,
    allow: bool,
    rule: &str,
) -> String {
    match origin {
        Some(ResolutionOrigin::Interrupt) => tr(lang, "⏹ Ход остановлен").into(),
        Some(ResolutionOrigin::Guard) => {
            i18n::render(lang, "🛡 Отклонено guard: {rule}", &[("rule", rule)])
        }
        Some(ResolutionOrigin::Response) if allow => tr(lang, "✅ Разрешено на странице").into(),
        Some(ResolutionOrigin::Response) => tr(lang, "⛔ Отклонено на странице").into(),
        _ => tr(lang, "Запрос закрыт").into(),
    }
}

#[cfg(test)]
fn own_decision(allow: bool) -> &'static str {
    own_decision_for(Lang::Ru, allow)
}
fn own_decision_for(lang: Lang, allow: bool) -> &'static str {
    if allow {
        tr(lang, "✅ Разрешено вами")
    } else {
        tr(lang, "⛔ Отклонено вами")
    }
}

fn spent_for(lang: Lang, usd: f64, input: u64, output: u64) -> String {
    let cost = format!("${usd:.2}");
    if input == 0 && output == 0 {
        return cost;
    }
    i18n::render(
        lang,
        "{cost} · {input} → {output} токенов",
        &[
            ("cost", &cost),
            ("input", &crate::ledger::tokens_short(input)),
            ("output", &crate::ledger::tokens_short(output)),
        ],
    )
}

#[cfg(test)]
async fn send(bot: &Bot, chat: i64, text: &str) -> std::result::Result<Value, frankenstein::Error> {
    bot.request(
        "sendMessage",
        Some(json!({"chat_id":chat,"text":text,"parse_mode":"HTML"})),
    )
    .await
}

#[derive(Clone)]
struct Outgoing {
    text: String,
    key: Option<u64>,
    critical: bool,
    buttons: Option<Value>,
    /// Id of the gateway's notice this message delivers.
    notice: Option<String>,
}
struct Pending {
    agent: AgentId,
    id: String,
    messages: HashMap<i64, Vec<i64>>,
    detail: String,
    guarded: bool,
    confirming: HashSet<i64>,
    texts: HashMap<i64, String>,
}
struct Screen {
    key: u64,
    message: i64,
    agent: Option<AgentId>,
    rendered: String,
    refresh: bool,
    requests: bool,
    updated: tokio::time::Instant,
}
struct Draft {
    agent: AgentId,
    text: Option<String>,
    expires: tokio::time::Instant,
    key: u64,
    message: Option<i64>,
}
struct Bridge {
    pending_switch: Option<crate::projects::SwitchTicket>,
    project_lists: HashMap<i64, Vec<std::path::PathBuf>>,
    hub: Hub,
    config: Config,
    bot: Bot,
    agents: Agents,
    team: Team,
    pending: HashMap<u64, Pending>,
    guard_notes: HashMap<(AgentId, String), (String, String)>,
    queues: HashMap<i64, VecDeque<Outgoing>>,
    dropped: HashMap<i64, usize>,
    last_sent: HashMap<i64, tokio::time::Instant>,
    retry_at: HashMap<i64, tokio::time::Instant>,
    failures: HashMap<i64, u32>,
    started: HashMap<AgentId, tokio::time::Instant>,
    next_key: u64,
    rejected: u64,
    screens: HashMap<i64, Screen>,
    recent: HashMap<AgentId, VecDeque<String>>,
    drafts: HashMap<i64, Draft>,
    bypass_confirmed: HashSet<AgentId>,
    muted: HashSet<i64>,
    languages: HashMap<i64, Lang>,
    language_file: Option<std::path::PathBuf>,
    inputs: HashMap<i64, screens::Input>,
    wf: Option<screens::WorkflowView>,
    wf_live: HashMap<i64, (i64, String)>,
    control: Option<Control>,
    mail_seen: HashSet<String>,
    exported: bool,
    task_seen: HashMap<String, agentsflow_events::TaskStatus>,
    /// Last notified state of department tasks.
    work_seen: HashMap<String, String>,
    /// Tasks whose closing comment the owner has been asked about.
    draft_seen: HashSet<String>,
    /// Files of the owner that have not gone to a task yet.
    inbox: HashMap<i64, files::Inbox>,
    fetched_tx: mpsc::UnboundedSender<files::Fetched>,
    fetched_rx: Option<mpsc::UnboundedReceiver<files::Fetched>>,
    update_ids: SavedIds,
    /// Notices of the gateway already delivered: a restart does not repeat them.
    sent_notices: SavedIds<String>,
    update_key: Option<String>,
    retry_update: bool,
}

impl Bridge {
    #[cfg(test)]
    fn new(config: Config, agents: Agents, team: Team) -> Self {
        Self::with_hub(config, agents, team, Hub::new())
    }

    fn with_hub(config: Config, agents: Agents, team: Team, hub: Hub) -> Self {
        let task_seen = hub
            .tasks(true)
            .into_iter()
            .map(|task| (task.id, task.status))
            .collect();
        let work_seen = hub
            .tasks(true)
            .into_iter()
            .filter_map(|task| {
                task.work
                    .as_ref()
                    .map(|work| (task.id.clone(), work_signature(work)))
            })
            .collect();
        let draft_seen = hub
            .tasks(true)
            .into_iter()
            .filter(|task| {
                task.work
                    .as_ref()
                    .is_some_and(|work| work.comment_draft.is_some())
            })
            .map(|task| task.id)
            .collect();
        let (fetched_tx, fetched_rx) = mpsc::unbounded_channel();
        Self {
            pending_switch: None,
            project_lists: HashMap::new(),
            hub,
            bot: config.bot(),
            config,
            agents,
            team,
            pending: HashMap::new(),
            guard_notes: HashMap::new(),
            queues: HashMap::new(),
            dropped: HashMap::new(),
            last_sent: HashMap::new(),
            retry_at: HashMap::new(),
            failures: HashMap::new(),
            started: HashMap::new(),
            next_key: 0,
            rejected: 0,
            screens: HashMap::new(),
            recent: HashMap::new(),
            drafts: HashMap::new(),
            bypass_confirmed: HashSet::new(),
            muted: HashSet::new(),
            languages: HashMap::new(),
            language_file: None,
            inputs: HashMap::new(),
            wf: None,
            wf_live: HashMap::new(),
            control: None,
            mail_seen: HashSet::new(),
            exported: false,
            task_seen,
            work_seen,
            draft_seen,
            inbox: HashMap::new(),
            fetched_tx,
            fetched_rx: Some(fetched_rx),
            update_ids: SavedIds::default(),
            sent_notices: SavedIds::default(),
            update_key: None,
            retry_update: false,
        }
    }
    fn set_language_file(&mut self, path: std::path::PathBuf) {
        if let Ok(bytes) = std::fs::read(&path) {
            if let Ok(saved) = serde_json::from_slice::<HashMap<String, String>>(&bytes) {
                self.languages = saved
                    .into_iter()
                    .filter_map(|(id, lang)| {
                        let id = id.parse().ok()?;
                        let lang = match lang.as_str() {
                            "ru" => Lang::Ru,
                            "en" => Lang::En,
                            _ => return None,
                        };
                        Some((id, lang))
                    })
                    .collect();
            }
        }
        self.language_file = Some(path);
    }

    fn language(&self, chat: i64) -> Lang {
        self.languages
            .get(&chat)
            .copied()
            .unwrap_or_else(i18n::default_lang)
    }

    fn toggle_language(&mut self, chat: i64) -> std::io::Result<Lang> {
        let lang = match self.language(chat) {
            Lang::Ru => Lang::En,
            Lang::En => Lang::Ru,
        };
        let mut languages = self.languages.clone();
        languages.insert(chat, lang);
        if let Some(path) = &self.language_file {
            let saved: HashMap<String, &str> = languages
                .iter()
                .map(|(id, lang)| (id.to_string(), if *lang == Lang::En { "en" } else { "ru" }))
                .collect();
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let bytes = serde_json::to_vec(&saved).map_err(std::io::Error::other)?;
            std::fs::write(path, bytes)?;
        }
        self.languages = languages;
        Ok(lang)
    }

    async fn set_chat_commands(&self, chat: i64, lang: Lang) {
        let mut params = bot_commands_for(lang);
        params["scope"] = json!({"type":"chat", "chat_id":chat});
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            self.bot.request::<_, Value>("setMyCommands", Some(params)),
        )
        .await;
    }

    fn queue(&mut self, chat: i64, text: &str, key: Option<u64>) {
        let text = message_text(text, &self.config.token, 3500);
        self.queue_html(chat, text, key);
    }
    fn queue_html(&mut self, chat: i64, text: String, key: Option<u64>) {
        self.queue_item(chat, text, key, key.is_some());
    }
    fn queue_item(&mut self, chat: i64, text: String, key: Option<u64>, critical: bool) -> bool {
        if !self.config.users.contains(&chat) {
            return false;
        }
        let queue = self.queues.entry(chat).or_default();
        if queue.len() >= 20 {
            if let Some(index) = queue.iter().position(|item| !item.critical) {
                queue.remove(index);
                *self.dropped.entry(chat).or_default() += 1;
            } else if !critical {
                *self.dropped.entry(chat).or_default() += 1;
                return false;
            }
        }
        queue.push_back(Outgoing {
            text,
            key,
            critical,
            buttons: None,
            notice: None,
        });
        true
    }
    #[cfg(test)]
    fn broadcast(&mut self, text: &str, key: Option<u64>) {
        for chat in self.config.users.clone() {
            if key.is_some() || !self.muted.contains(&chat) {
                self.queue(chat, text, key);
            }
        }
    }
    /// The workflow of a department or of the orchestrator.
    fn reports_itself(&self, name: &str) -> bool {
        name == "orchestrator"
            || self
                .control
                .as_ref()
                .and_then(|control| control.runs.as_ref())
                .is_some_and(|runs| runs.home().departments.contains_key(name))
    }

    fn send_buttons(&mut self, chat: i64, text: &str, buttons: Value) {
        if !self.muted.contains(&chat) && self.queue_item(chat, text.to_owned(), None, false) {
            if let Some(item) = self.queues.get_mut(&chat).and_then(VecDeque::back_mut) {
                item.buttons = Some(buttons);
            }
        }
    }
    fn notice_sent(&mut self, id: String) {
        if let Err(error) = self.sent_notices.save(id) {
            crate::server_diag!("telegram: отправленное уведомление не записано: {error}");
        }
    }
    fn handle_event(&mut self, envelope: Envelope) -> Vec<(i64, i64, String)> {
        if envelope.event.is_transient() {
            return Vec::new();
        }
        let agent = envelope.agent;
        let mut edits = Vec::new();
        self.track_workflow(&envelope.event);
        match envelope.event {
            Event::Message {
                role: Role::Assistant,
                text,
                ..
            } => {
                let recent = self.recent.entry(agent).or_default();
                recent.push_back(text);
                while recent.len() > 3 {
                    recent.pop_front();
                }
            }
            Event::Message {
                role: Role::User, ..
            } => {
                self.started.insert(agent, tokio::time::Instant::now());
            }
            Event::PermissionRequest {
                id,
                tool,
                input,
                guard,
            } => {
                let command = input.get("command").and_then(Value::as_str).unwrap_or("");
                if let Some(note) = &guard {
                    self.guard_notes.insert(
                        (agent.clone(), id.clone()),
                        (format!("{} - {}", note.rule, note.reason), command.into()),
                    );
                }
                if !self
                    .agents
                    .get(&agent)
                    .is_some_and(|a| a.state().pending.contains(&id))
                {
                    return edits;
                }
                if self
                    .pending
                    .values()
                    .any(|p| p.agent == agent && p.id == id)
                {
                    return edits;
                }
                self.next_key = self.next_key.wrapping_add(1);
                let key = self.next_key;
                let detail: String = if command.is_empty() {
                    input.to_string()
                } else {
                    command.to_owned()
                };
                let short = message_text(
                    &redact(&detail, &self.config.token)
                        .chars()
                        .take(600)
                        .collect::<String>(),
                    &self.config.token,
                    usize::MAX,
                );
                let safe_agent = message_text(agent.as_str(), &self.config.token, 100);
                let rule = guard
                    .as_ref()
                    .map(|note| message_text(&note.rule, &self.config.token, 100))
                    .unwrap_or_default();
                let reason = guard
                    .as_ref()
                    .map(|note| message_text(&note.reason, &self.config.token, 500))
                    .unwrap_or_default();
                let safe_tool = message_text(&tool, &self.config.token, 100);
                let texts: HashMap<i64, String> = self.config.users.iter().map(|&chat| {
                    let lang = self.language(chat);
                    let text = if guard.is_some() {
                        i18n::render(lang, "⚠️ <b>Опасная команда</b> · {safe_agent}\nПравило: <code>{rule}</code> - {reason}\n<pre>{short}</pre>", &[("safe_agent", &safe_agent), ("rule", &rule), ("reason", &reason), ("short", &short)])
                    } else if !command.is_empty() {
                        i18n::render(lang, "🔐 <b>{safe_agent}</b> просит разрешение\nКоманда в терминале:\n<pre>{short}</pre>", &[("safe_agent", &safe_agent), ("short", &short)])
                    } else {
                        i18n::render(lang, "🔐 <b>{safe_agent}</b> просит разрешение\n{tool}: <code>{short}</code>", &[("safe_agent", &safe_agent), ("tool", &safe_tool), ("short", &short)])
                    };
                    (chat, text)
                }).collect();
                self.pending.insert(
                    key,
                    Pending {
                        agent: agent.clone(),
                        id,
                        messages: HashMap::new(),
                        detail,
                        guarded: guard.is_some(),
                        confirming: HashSet::new(),
                        texts: texts.clone(),
                    },
                );
                for (chat, text) in texts {
                    self.queue_html(chat, text, Some(key));
                }
            }
            Event::PermissionResolved {
                id,
                allow,
                blocked_by_guard,
            } => {
                let note = self.guard_notes.remove(&(agent.clone(), id.clone()));
                if let (true, Some((reason, command))) = (blocked_by_guard, note.as_ref()) {
                    let agent = message_text(agent.as_str(), &self.config.token, 100);
                    let reason = message_text(reason, &self.config.token, 500);
                    let command = message_text(command, &self.config.token, 600);
                    for chat in self.config.users.clone() {
                        self.queue_item(chat, i18n::render(self.language(chat), "⚠️ guard остановил <b>{agent}</b>: <code>{command}</code> ({reason})", &[("agent", &agent), ("command", &command), ("reason", &reason)]), None, true);
                    }
                }
                let keys: Vec<_> = self
                    .pending
                    .iter()
                    .filter(|(_, p)| p.agent == agent && p.id == id)
                    .map(|(key, _)| *key)
                    .collect();
                for key in keys {
                    if let Some(pending) = self.pending.remove(&key) {
                        for (chat, messages) in pending.messages {
                            let label = resolution_label_for(
                                self.language(chat),
                                self.hub.resolution_origin(envelope.seq),
                                allow,
                                note.as_ref()
                                    .map_or("", |(rule, _)| rule.split(" - ").next().unwrap_or("")),
                            );
                            for message in messages {
                                edits.push((
                                    chat,
                                    message,
                                    format!(
                                        "{} · {} · {}: {}",
                                        label,
                                        format_time(now_ms(), now_ms()),
                                        agent,
                                        pending.detail.chars().take(100).collect::<String>()
                                    ),
                                ));
                            }
                        }
                    }
                }
            }
            Event::Mail {
                from,
                to,
                subject,
                body,
                thread,
                id,
            } if to == AgentId::orchestrator() => {
                let notice = (from.as_str() == crate::runs::NOTICE_FROM).then_some(id);
                if let Some(id) = &notice {
                    if self.sent_notices.ids.contains(id) {
                        return edits;
                    }
                    // Muted everywhere: the owner chose not to get it.
                    if self
                        .config
                        .users
                        .iter()
                        .all(|chat| self.muted.contains(chat))
                    {
                        self.notice_sent(id.clone());
                    }
                }
                let limit = from.as_str() == crate::runs::NOTICE_FROM
                    && [" limit ", "лимит"]
                        .iter()
                        .any(|word| subject.contains(word));
                // The orchestrator talks to the owner: its words are the
                // message itself, not a preview of a letter to open.
                let direct = from.as_str() == crate::orchestrator::FROM;
                let size = if direct {
                    MAIL_DIRECT_LIMIT
                } else {
                    MAIL_PREVIEW_LIMIT
                };
                let mut text = message_text(&body, &self.config.token, size);
                let cut = text.chars().count() + 8 >= size;
                if cut {
                    text.push_str("\n…");
                }
                for chat in self.config.users.clone() {
                    let lang = self.language(chat);
                    let mut rows = Vec::new();
                    let result_of = subject
                        .strip_prefix(crate::orchestrator::RESULT_SUBJECT)
                        .or_else(|| subject.strip_prefix(crate::orchestrator::RESULT_SUBJECT_EN))
                        .and_then(|rest| rest.split(':').next());
                    if let Some(row) = result_of.and_then(|id| self.file_row(id, lang)) {
                        rows.push(row);
                    }
                    if !direct || (cut && rows.is_empty()) {
                        let mut row = vec![
                            json!({"text":tr(lang, "Открыть письмо"),"callback_data":format!("s:mt:{thread}:0")}),
                        ];
                        if limit {
                            row.push(json!({"text":tr(lang, "💰 Расходы"),"callback_data":"s:sp"}));
                        }
                        rows.push(row);
                    }
                    let subject = message_text(&subject, &self.config.token, 200);
                    let message = if direct {
                        format!("🧭 <i>{subject}</i>\n{text}")
                    } else {
                        let from = message_text(from.as_str(), &self.config.token, 100);
                        i18n::render(
                            lang,
                            "✉ <b>{from}</b> → вам: <i>{subject}</i>\n{text}",
                            &[("from", &from), ("subject", &subject), ("text", &text)],
                        )
                    };
                    if rows.is_empty() {
                        if !self.muted.contains(&chat) {
                            self.queue(chat, &message, None);
                        }
                    } else {
                        self.send_buttons(chat, &message, json!({ "inline_keyboard": rows }));
                        // A notice always has a button, so it comes this way.
                        if !self.muted.contains(&chat) {
                            if let Some(item) =
                                self.queues.get_mut(&chat).and_then(VecDeque::back_mut)
                            {
                                item.notice.clone_from(&notice);
                            }
                        }
                    }
                }
            }
            Event::Rule {
                target,
                id,
                text,
                status: agentsflow_events::RuleStatus::Proposed,
            } => {
                let who = message_text(&target, &self.config.token, 40);
                let rule = message_text(&text, &self.config.token, 800);
                for chat in self.config.users.clone() {
                    let lang = self.language(chat);
                    let (head, yes) = if crate::rules::is_share(&id) {
                        (
                            tr(lang, "предлагает факт в вашу память проекта"),
                            tr(lang, "✅ В память"),
                        )
                    } else {
                        (tr(lang, "предлагает правило"), tr(lang, "✅ Добавить"))
                    };
                    self.send_buttons(chat,
                    &format!("📜 <b>{who}</b> {head}:

{rule}"),
                    json!({"inline_keyboard":[[{"text":yes,"callback_data":format!("s:rl:{target}:{id}:a")},{"text":tr(lang, "✖ Отклонить"),"callback_data":format!("s:rl:{target}:{id}:r")}]]}),
                );
                }
            }
            Event::Task { task } if task.work.is_some() => {
                let work = task.work.as_ref().expect("guarded");
                // The closing comment waits for the owner's word: asked once.
                if let Some(draft) = &work.comment_draft {
                    if self.draft_seen.insert(task.id.clone()) {
                        let id = &task.id;
                        let title = message_text(&task.title, &self.config.token, 200);
                        let draft = message_text(draft, &self.config.token, 600);
                        let target = work
                            .event
                            .as_ref()
                            .map(|event| message_text(&event.url, &self.config.token, 200))
                            .unwrap_or_default();
                        for chat in self.config.users.clone() {
                            let lang = self.language(chat);
                            self.send_buttons(chat,
                            &i18n::render(lang, "💬 «{title}»: опубликовать комментарий?\n{target}\n\n{draft}", &[("title", &title), ("target", &target), ("draft", &draft)]),
                            json!({"inline_keyboard":[[
                                {"text":tr(lang, "✅ Опубликовать"),"callback_data":format!("s:ta:{id}:cp")},
                                {"text":tr(lang, "✖ Не нужно"),"callback_data":format!("s:ta:{id}:cd")}
                            ],[{"text":tr(lang, "Открыть"),"callback_data":format!("s:t:{id}")}]]}),
                        );
                        }
                    }
                } else {
                    self.draft_seen.remove(&task.id);
                }
                let signature = work_signature(work);
                let previous = self.work_seen.insert(task.id.clone(), signature.clone());
                if previous.as_ref() != Some(&signature) {
                    let title = message_text(&task.title, &self.config.token, 200);
                    let dept = message_text(&work.department, &self.config.token, 40);
                    let summary = message_text(&work.result_summary, &self.config.token, 700);
                    let id = &task.id;
                    for chat in self.config.users.clone() {
                        let lang = self.language(chat);
                        let open =
                            json!({"text":tr(lang, "Открыть"),"callback_data":format!("s:t:{id}")});
                        let again = json!({"text":tr(lang, "🔁 Ещё круг"),"callback_data":format!("s:ta:{id}:rq")});
                        let close = json!({"text":tr(lang, "🗄 Закрыть"),"callback_data":format!("s:ta:{id}:ar")});
                        let note = json!({"text":tr(lang, "✍ С замечанием"),"callback_data":format!("s:ta:{id}:rn")});
                        match work.state {
                            agentsflow_events::WorkState::Waiting => {
                                if let Some(proposal) = &work.proposal {
                                    let name =
                                        message_text(&proposal.title, &self.config.token, 80);
                                    let about = message_text(
                                        &proposal.description,
                                        &self.config.token,
                                        300,
                                    );
                                    let pid = message_text(&proposal.id, &self.config.token, 40);
                                    self.send_buttons(chat,
                                    &i18n::render(lang, "🏢 Оркестратор предлагает отдел <b>{name}</b> (<code>{pid}</code>): {about}\n\nДля задачи «{title}».", &[("name", &name), ("pid", &pid), ("about", &about), ("title", &title)]),
                                    json!({"inline_keyboard":[[{"text":tr(lang, "✅ Создать отдел"),"callback_data":format!("s:ta:{id}:pc")},{"text":tr(lang, "В общий отдел"),"callback_data":format!("s:ta:{id}:pg")}],[close,open]]}),
                                );
                                } else {
                                    let questions: Vec<String> = work
                                        .questions
                                        .iter()
                                        .filter(|q| q.answer.is_none())
                                        .map(|q| {
                                            format!(
                                                "• {}",
                                                message_text(&q.text, &self.config.token, 300)
                                            )
                                        })
                                        .collect();
                                    if !questions.is_empty() {
                                        self.send_buttons(chat,
                                        &i18n::render(lang, "❓ <b>{dept}</b>: «{title}» ждёт ответа\n\n{questions}", &[("dept", &dept), ("title", &title), ("questions", &questions.join("\n"))]),
                                        json!({"inline_keyboard":[[{"text":tr(lang, "✍ Ответить"),"callback_data":format!("s:ta:{id}:ans")}],[close,open]]}),
                                    );
                                    }
                                }
                            }
                            // Internal results are accepted by the orchestrator.
                            agentsflow_events::WorkState::Review
                                if work.risk == agentsflow_events::Risk::Internal
                                    && !work.owner_review => {}
                            agentsflow_events::WorkState::Review => {
                                let who = if work.risk == agentsflow_events::Risk::External {
                                    tr(lang, "уйдёт наружу, нужна ваша приёмка")
                                } else {
                                    tr(lang, "на приёмке")
                                };
                                let mut rows = vec![
                                    vec![
                                        json!({"text":tr(lang, "✅ Принять"),"callback_data":format!("s:ta:{id}:acc")}),
                                        again,
                                    ],
                                    vec![note, open],
                                ];
                                rows.extend(self.file_row(id, lang));
                                self.send_buttons(chat,
                                &i18n::render(lang, "👀 <b>{dept}</b>: «{title}» готово, {who} · {spent}\n\n{summary}", &[("dept", &dept), ("title", &title), ("who", who), ("spent", &spent_for(lang, work.cost_usd, work.input_tokens, work.output_tokens)), ("summary", &summary)]),
                                json!({"inline_keyboard":rows}),
                            );
                            }
                            // The owner has already seen what they accepted,
                            // and an order only feeds the task that placed it.
                            agentsflow_events::WorkState::Done
                                if work.risk == agentsflow_events::Risk::Internal
                                    && !work.owner_review
                                    && work.parent.is_none() =>
                            {
                                if let Some(row) = self.file_row(id, lang) {
                                    self.send_buttons(chat,
                                    &i18n::render(lang, "✅ <b>{dept}</b>: «{title}» готово · {spent}\n\n{summary}", &[("dept", &dept), ("title", &title), ("spent", &spent_for(lang, work.cost_usd, work.input_tokens, work.output_tokens)), ("summary", &summary)]),
                                    json!({"inline_keyboard":[row,[open]]}),
                                );
                                }
                            }
                            // A run that went quiet and is not restarted by itself.
                            agentsflow_events::WorkState::Running
                                if work.silent_since_ms.is_some() =>
                            {
                                let text = match &work.interrupted_step {
                                    // Cut off by a restart of the server; waits before the step.
                                    Some(step) => i18n::render(
                                        lang,
                                        "⏸ <b>{dept}</b>: «{title}» прерван перезапуском сервера на шаге {step}. Что делать с запуском?",
                                        &[
                                            ("dept", &dept),
                                            ("title", &title),
                                            ("step", &message_text(step, &self.config.token, 80)),
                                        ],
                                    ),
                                    None => i18n::render(
                                        lang,
                                        "🔇 <b>{dept}</b>: «{title}» молчит. Что делать с запуском?",
                                        &[("dept", &dept), ("title", &title)],
                                    ),
                                };
                                self.send_buttons(chat,
                                &text,
                                json!({"inline_keyboard":[
                                    [{"text":tr(lang, "⏳ Подождать ещё"),"callback_data":format!("s:ta:{id}:sw")},
                                     {"text":tr(lang, "🔁 Перезапустить шаг"),"callback_data":format!("s:ta:{id}:sr")}],
                                    [{"text":tr(lang, "🛑 Остановить"),"callback_data":format!("s:ta:{id}:ss")}, open]
                                ]}),
                            );
                            }
                            agentsflow_events::WorkState::Stuck => {
                                let reason = message_text(
                                    work.stuck_reason
                                        .as_deref()
                                        .unwrap_or(tr(lang, "без причины")),
                                    &self.config.token,
                                    300,
                                );
                                self.send_buttons(chat,
                                &i18n::render(lang, "🧱 <b>{dept}</b>: «{title}» застряла: {reason}\n\n{summary}", &[("dept", &dept), ("title", &title), ("reason", &reason), ("summary", &summary)]),
                                json!({"inline_keyboard":[[again,close],[note,open]]}),
                            );
                            }
                            _ => {}
                        }
                    }
                }
            }
            Event::Task { task } => {
                let previous = self.task_seen.insert(task.id.clone(), task.status.clone());
                if previous.as_ref() != Some(&task.status) {
                    for chat in self.config.users.clone() {
                        let lang = self.language(chat);
                        let who = message_text(
                            task.assignee
                                .as_ref()
                                .map_or(tr(lang, "исполнитель"), AgentId::as_str),
                            &self.config.token,
                            100,
                        );
                        let title = message_text(&task.title, &self.config.token, 200);
                        let open = json!({"text":tr(lang, "Открыть"),"callback_data":format!("s:t:{}", task.id)});
                        match task.status {
                        agentsflow_events::TaskStatus::Review => self.send_buttons(chat,
                            &i18n::render(lang, "👀 <b>{who}</b> сдал задачу «{title}» на проверку", &[("who", &who), ("title", &title)]),
                            json!({"inline_keyboard":[[open,{"text":tr(lang, "✅ Принять"),"callback_data":format!("s:ta:{}:acc", task.id)}]]}),
                        ),
                        agentsflow_events::TaskStatus::Blocked => self.send_buttons(chat,
                            &i18n::render(lang, "🧱 <b>{who}</b>: задача «{title}» застряла", &[("who", &who), ("title", &title)]),
                            json!({"inline_keyboard":[[open]]}),
                        ),
                        _ => {}
                    }
                    }
                }
            }
            Event::Workflow {
                name,
                status,
                detail,
                ..
            } if matches!(status, WorkflowStatus::Finished | WorkflowStatus::Failed)
                // A task run reports through its card, the orchestrator through
                // its message: a separate line about the workflow is only noise.
                && !self.reports_itself(&name) =>
            {
                for chat in self.config.users.clone() {
                    let lang = self.language(chat);
                    let text = match status {
                        WorkflowStatus::Finished => {
                            i18n::render(lang, "🔁 Workflow «{name}»: завершён", &[("name", &name)])
                        }
                        _ if detail == "stopped" => i18n::render(
                            lang,
                            "⏹ Workflow «{name}»: остановлен",
                            &[("name", &name)],
                        ),
                        _ => i18n::render(
                            lang,
                            "❌ Workflow «{name}»: с ошибкой: {detail}",
                            &[("name", &name), ("detail", &detail)],
                        ),
                    };
                    if !self.muted.contains(&chat) {
                        self.queue(chat, &text, None);
                    }
                }
            }
            Event::Done { reason } => {
                let keys: Vec<_> = self
                    .pending
                    .iter()
                    .filter(|(_, pending)| pending.agent == agent)
                    .map(|(key, _)| *key)
                    .collect();
                for key in keys {
                    if let Some(pending) = self.pending.remove(&key) {
                        for (chat, messages) in pending.messages {
                            for message in messages {
                                edits.push((
                                    chat,
                                    message,
                                    if reason == "interrupted" {
                                        tr(self.language(chat), "⏹ Ход остановлен").into()
                                    } else {
                                        tr(self.language(chat), "Запрос закрыт").into()
                                    },
                                ));
                            }
                        }
                    }
                }
                let elapsed = self.started.remove(&agent).map(|t| t.elapsed().as_secs());
                // Department agents ("отдел:агент:задача") report through their
                // task card, not turn by turn.
                if agent.as_str().contains(':') {
                } else if matches!(reason.as_str(), "error" | "interrupted") {
                    let agent = message_text(agent.as_str(), &self.config.token, 100);
                    for chat in self.config.users.clone() {
                        if !self.muted.contains(&chat) {
                            let text = i18n::render(
                                self.language(chat),
                                "❌ <b>{agent}</b>: ход завершился ошибкой",
                                &[("agent", &agent)],
                            );
                            self.queue_html(chat, text, None);
                        }
                    }
                } else if let Some(secs) = elapsed.filter(|secs| *secs >= 60) {
                    let agent = message_text(agent.as_str(), &self.config.token, 100);
                    for chat in self.config.users.clone() {
                        if !self.muted.contains(&chat) {
                            let text = i18n::render(
                                self.language(chat),
                                "✔ <b>{agent}</b> закончил за {minutes} мин {seconds} с",
                                &[
                                    ("agent", &agent),
                                    ("minutes", &(secs / 60).to_string()),
                                    ("seconds", &(secs % 60).to_string()),
                                ],
                            );
                            self.queue_html(chat, text, None);
                        }
                    }
                }
            }
            _ => {}
        }
        edits
    }
    async fn flush(&mut self) {
        for chat in self.config.users.clone() {
            let now = tokio::time::Instant::now();
            if self
                .last_sent
                .get(&chat)
                .is_some_and(|last| now.duration_since(*last) < Duration::from_secs(1))
                || self.retry_at.get(&chat).is_some_and(|next| *next > now)
            {
                continue;
            }
            let Some(item) = self.queues.get_mut(&chat).and_then(VecDeque::pop_front) else {
                continue;
            };
            if item.key.is_some_and(|key| !self.pending.contains_key(&key)) {
                continue;
            }
            let mut request = json!({"chat_id":chat,"text":item.text,"parse_mode":"HTML"});
            if let Some(key) = item.key {
                if let Some(pending) = self.pending.get(&key) {
                    let mut rows = if pending.guarded {
                        vec![vec![
                            json!({"text":tr(self.language(chat), "⛔ Отклонить"),"callback_data":format!("perm:d:{key}")}),
                            json!({"text":tr(self.language(chat), "Разрешить всё равно…"),"callback_data":format!("perm:c:{key}")}),
                        ]]
                    } else {
                        vec![vec![
                            json!({"text":tr(self.language(chat), "✅ Разрешить"),"callback_data":format!("perm:a:{key}")}),
                            json!({"text":tr(self.language(chat), "⛔ Отклонить"),"callback_data":format!("perm:d:{key}")}),
                        ]]
                    };
                    if pending.detail.chars().count() > 600 {
                        rows.push(vec![
                            json!({"text":tr(self.language(chat), "Показать полностью"),"callback_data":format!("perm:f:{key}")}),
                        ]);
                    }
                    request["reply_markup"] = json!({"inline_keyboard":rows});
                }
            } else if let Some(buttons) = &item.buttons {
                request["reply_markup"] = buttons.clone();
            } else {
                request["reply_markup"] = menu_keyboard_for(self.language(chat));
            }
            let result: Result<Value, _> = self.bot.request("sendMessage", Some(request)).await;
            match result {
                Ok(value) if value.get("ok").and_then(Value::as_bool) == Some(true) => {
                    self.last_sent.insert(chat, now);
                    self.failures.remove(&chat);
                    self.retry_at.remove(&chat);
                    if let Some(id) = item.notice {
                        self.notice_sent(id);
                    }
                    if let (Some(key), Some(message)) = (
                        item.key,
                        value.pointer("/result/message_id").and_then(Value::as_i64),
                    ) {
                        if let Some(pending) = self.pending.get_mut(&key) {
                            pending.messages.entry(chat).or_default().push(message);
                        }
                    }
                    if let Some(count) = self.dropped.remove(&chat).filter(|count| *count > 0) {
                        self.queue(
                            chat,
                            &i18n::render(
                                self.language(chat),
                                "… ещё {count} событий",
                                &[("count", &count.to_string())],
                            ),
                            None,
                        );
                    }
                }
                error => {
                    if !retryable(&error) {
                        continue;
                    }
                    let attempt = self.failures.entry(chat).or_default();
                    *attempt = (*attempt + 1).min(7);
                    if *attempt == 1 {
                        self.config.log_transport_error("sending", &error);
                    }
                    let delay =
                        retry_after(&error).unwrap_or_else(|| (1_u64 << (*attempt - 1)).min(60));
                    self.retry_at.insert(chat, now + Duration::from_secs(delay));
                    self.queues.entry(chat).or_default().push_front(item);
                }
            }
        }
    }
    async fn edit(&self, edits: Vec<(i64, i64, String)>) {
        for (chat, message, text) in edits {
            self.retry_request("editMessageText", json!({"chat_id":chat,"message_id":message,"text":message_text(&text, &self.config.token, 3500),"reply_markup":{"inline_keyboard":[]}})).await;
        }
    }
    async fn answer(&self, id: &str, text: &str) {
        self.retry_request(
            "answerCallbackQuery",
            json!({"callback_query_id":id,"text":text}),
        )
        .await;
    }
    async fn retry_request(&self, method: &str, params: Value) {
        let mut delay = 1;
        loop {
            let result: Result<Value, _> = self.bot.request(method, Some(params.clone())).await;
            if !retryable(&result) {
                return;
            }
            tokio::time::sleep(Duration::from_secs(retry_after(&result).unwrap_or(delay))).await;
            delay = (delay * 2).min(60);
        }
    }
    #[cfg(test)]
    fn screen_content(&self, agent: Option<&AgentId>, key: u64) -> (String, Value) {
        self.screen_content_for(Lang::Ru, agent, key)
    }
    fn screen_content_for(&self, lang: Lang, agent: Option<&AgentId>, key: u64) -> (String, Value) {
        let safe = |s: &str| message_text(s, &self.config.token, 300);
        let status = |id: &AgentId| {
            let state = self.agents.get(id).map(|a| a.state()).unwrap_or_default();
            if state.last_error.is_some() {
                tr(lang, "🔴 ошибка")
            } else if !state.pending.is_empty() {
                tr(lang, "🟡 ждёт вас")
            } else if state.busy {
                tr(lang, "🟢 работает")
            } else {
                tr(lang, "⚪ свободен")
            }
        };
        let mode = |m: &crate::team::Member| match m.mode {
            Some(crate::team::AccessMode::Auto) => tr(lang, "⚡ авто"),
            Some(crate::team::AccessMode::Smart) => tr(lang, "🧠 умный"),
            Some(crate::team::AccessMode::Bypass) => {
                tr(lang, "<b>⚠ BYPASS</b> (без запросов и песочницы)")
            }
            _ => tr(lang, "✋ спрашивает"),
        };
        let task_line = |id: &AgentId| {
            self.hub
                .tasks(false)
                .into_iter()
                .find(|t| {
                    t.assignee.as_ref() == Some(id)
                        && t.status == agentsflow_events::TaskStatus::InProgress
                })
                .map(|t| {
                    let filled = usize::from(t.progress) * 5 / 100;
                    format!(
                        "▸ {} {}{} {}%",
                        safe(&t.title),
                        "▓".repeat(filled),
                        "░".repeat(5 - filled),
                        t.progress
                    )
                })
        };
        if let Some(member) = agent.and_then(|id| self.team.get(id)) {
            let state = self
                .agents
                .get(&member.id)
                .map(|a| a.state())
                .unwrap_or_default();
            let mut text = format!(
                "{} <b>{}</b> - {}\n{:?} · {} · {}\n{} · 🛡 {}",
                status(&member.id),
                safe(member.id.as_str()),
                safe(&member.title),
                member.kind,
                safe(member.model.as_deref().unwrap_or(tr(lang, "по умолчанию"))),
                safe(member.effort.as_deref().unwrap_or(tr(lang, "по умолчанию"))),
                mode(member),
                if member.guard {
                    tr(lang, "включена")
                } else {
                    tr(lang, "выключена")
                }
            );
            if let Some(task) = task_line(&member.id) {
                text.push_str(&format!("\n{task}"));
            }
            if let Some(error) = &state.last_error {
                text.push_str(&i18n::render(
                    lang,
                    "\n🔴 ошибка: {error}",
                    &[("error", &safe(error))],
                ));
            }
            if let Some(recent) = self.recent.get(&member.id) {
                text.push_str(tr(lang, "\n\nПоследнее:"));
                for item in recent {
                    text.push_str(&format!("\n{}", safe(item)));
                }
            }
            let mut rows = vec![vec![
                json!({"text":tr(lang, "← Назад"),"callback_data":format!("ui:team:{key}")}),
            ]];
            if self.config.prompts {
                rows.push(vec![
                    json!({"text":tr(lang, "💬 Написать"),"callback_data":format!("ui:write:{key}")}),
                ]);
            }
            rows.push(vec![
                json!({"text":tr(lang, "📋 Его задачи"),"callback_data":format!("ui:tasks:{key}")}),
            ]);
            if state.busy {
                rows.push(vec![
                    json!({"text":tr(lang, "⏹ Стоп"),"callback_data":format!("ui:stop:{key}")}),
                ]);
            }
            if state.last_error.is_some() {
                rows.push(vec![
                    json!({"text":tr(lang, "🔄 Перезапустить"),"callback_data":format!("ui:restart:{key}")}),
                ]);
            }
            (text, json!({"inline_keyboard":rows}))
        } else {
            let mut text = tr(lang, "<b>👥 Команда</b>").to_owned();
            if let Some(line) = proxy_line(lang, &crate::proxy::current(), &self.config.token) {
                text.push_str(&format!("\n{line}"));
            }
            let mut buttons = Vec::new();
            for (index, member) in self.team.members.iter().enumerate() {
                let state = self
                    .agents
                    .get(&member.id)
                    .map(|a| a.state())
                    .unwrap_or_default();
                text.push_str(&format!(
                    "\n{} <b>{}</b> · {} · {}",
                    status(&member.id),
                    safe(member.id.as_str()),
                    safe(&member.title),
                    mode(member)
                ));
                if state.busy {
                    text.push_str(&format!(
                        "\n{}",
                        task_line(&member.id).unwrap_or_else(|| tr(
                            lang,
                            "▸ работает над запросом"
                        )
                        .into())
                    ));
                }
                if !state.pending.is_empty() {
                    text.push_str(&i18n::render(
                        lang,
                        "\n🟡 ждёт вас: {count} запросов",
                        &[("count", &state.pending.len().to_string())],
                    ));
                }
                buttons.push(json!({"text":member.id.as_str(),"callback_data":format!("ui:agent:{key}:{index}")}));
            }
            let mut rows: Vec<Vec<Value>> = buttons.chunks(2).map(|row| row.to_vec()).collect();
            rows.push(vec![
                json!({"text":tr(lang, "🔄 Обновить"),"callback_data":format!("ui:team:{key}")}),
            ]);
            (text, json!({"inline_keyboard":rows}))
        }
    }
    async fn open_team(&mut self, chat: i64, agent: Option<AgentId>, existing: Option<i64>) {
        self.next_key = self.next_key.wrapping_add(1);
        let key = self.next_key;
        let (text, keyboard) = self.screen_content_for(self.language(chat), agent.as_ref(), key);
        let method = if existing.is_some() {
            "editMessageText"
        } else {
            "sendMessage"
        };
        let mut payload =
            json!({"chat_id":chat,"text":text,"parse_mode":"HTML","reply_markup":keyboard});
        if let Some(message) = existing {
            payload["message_id"] = json!(message);
        }
        let response: Result<Value, _> = self.bot.request(method, Some(payload)).await;
        let message = existing.or_else(|| {
            response
                .ok()
                .and_then(|r| r.pointer("/result/message_id").and_then(Value::as_i64))
        });
        if let Some(message) = message {
            self.screens.insert(
                chat,
                Screen {
                    key,
                    message,
                    agent,
                    rendered: text,
                    refresh: true,
                    requests: false,
                    updated: tokio::time::Instant::now(),
                },
            );
        }
    }
    async fn refresh_screens(&mut self) {
        let screens: Vec<_> = self
            .screens
            .iter()
            .filter(|(_, screen)| {
                screen.refresh && screen.updated.elapsed() >= Duration::from_secs(5)
            })
            .map(|(chat, screen)| {
                (
                    *chat,
                    screen.message,
                    screen.key,
                    screen.agent.clone(),
                    screen.rendered.clone(),
                )
            })
            .collect();
        for (chat, message, key, agent, old) in screens {
            let (text, keyboard) =
                self.screen_content_for(self.language(chat), agent.as_ref(), key);
            if text != old {
                self.retry_request("editMessageText", json!({"chat_id":chat,"message_id":message,"text":text,"parse_mode":"HTML","reply_markup":keyboard})).await;
                if let Some(screen) = self.screens.get_mut(&chat) {
                    screen.rendered = text;
                    screen.updated = tokio::time::Instant::now();
                }
            }
        }
    }
    async fn open_more(&mut self, chat: i64, existing: Option<i64>) {
        self.next_key = self.next_key.wrapping_add(1);
        let key = self.next_key;
        let text = tr(self.language(chat), "<b>⚙ Ещё</b>");
        let mute = if self.muted.contains(&chat) {
            tr(self.language(chat), "🔔 Звук")
        } else {
            tr(self.language(chat), "🔕 Тишина")
        };
        let mut rows = vec![
            vec![
                json!({"text":tr(self.language(chat), "📊 Статистика"),"callback_data":"s:st"}),
                json!({"text":tr(self.language(chat), "⚙ Запуск workflow"),"callback_data":"s:w"}),
            ],
            vec![
                json!({"text":tr(self.language(chat), "📜 Что делал агент"),"callback_data":"s:lg"}),
                json!({"text":tr(self.language(chat), "⬇ Экспорт"),"callback_data":"s:ex"}),
            ],
            vec![
                json!({"text":mute,"callback_data":format!("ui:mute:{key}")}),
                json!({"text":tr(self.language(chat), "ℹ Помощь"),"callback_data":"s:help"}),
            ],
            vec![
                json!({"text":tr(self.language(chat), "Язык"),"callback_data":format!("ui:lang:{key}")}),
            ],
            vec![
                json!({"text":tr(self.language(chat), "← Назад"),"callback_data":format!("ui:team:{key}")}),
            ],
        ];
        if let Some(projects) = self
            .control
            .as_ref()
            .and_then(|control| control.projects.as_ref())
            .filter(|projects| projects.enabled())
        {
            let name = projects
                .list()
                .ok()
                .and_then(|list| list.into_iter().find(|project| project.current))
                .map(|project| project.name)
                .unwrap_or_default();
            rows.insert(
                0,
                vec![json!({"text":i18n::render(self.language(chat), "📁 Проект: {name}", &[("name", &name)]),"callback_data":"s:proj"})],
            );
        }
        let message = self.show(chat, existing, text.into(), rows).await;
        if let Some(message) = message {
            self.screens.insert(
                chat,
                Screen {
                    key,
                    message,
                    agent: None,
                    rendered: text.into(),
                    refresh: false,
                    requests: false,
                    updated: tokio::time::Instant::now(),
                },
            );
        }
    }
    async fn open_requests(&mut self, chat: i64, existing: Option<i64>) {
        self.next_key = self.next_key.wrapping_add(1);
        let key = self.next_key;
        let mut pending: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, request)| {
                self.agents
                    .get(&request.agent)
                    .is_some_and(|actor| actor.state().pending.contains(&request.id))
            })
            .collect();
        pending.sort_by_key(|(id, _)| **id);
        let mut text = tr(self.language(chat), "<b>🔐 Запросы</b>").to_owned();
        let mut rows = Vec::new();
        for (request_key, request) in pending {
            text.push_str(&format!(
                "\n{}: {}",
                message_text(request.agent.as_str(), &self.config.token, 40),
                message_text(&request.detail, &self.config.token, 120)
            ));
            rows.push(vec![json!({"text":i18n::render(self.language(chat), "Показать: {agent}", &[("agent", request.agent.as_str())]),"callback_data":format!("ui:request:{key}:{request_key}")})]);
        }
        if rows.is_empty() {
            text = tr(self.language(chat), "Ничего не ждёт вашего решения ✔").into();
        }
        rows.insert(
            0,
            vec![json!({"text":tr(self.language(chat), "← Назад"),"callback_data":format!("ui:team:{key}")})],
        );
        rows.push(vec![
            json!({"text":tr(self.language(chat), "🔄 Обновить"),"callback_data":format!("ui:requests:{key}")}),
        ]);
        let mut payload = json!({"chat_id":chat,"text":text,"parse_mode":"HTML","reply_markup":{"inline_keyboard":rows}});
        let method = if let Some(message) = existing {
            payload["message_id"] = json!(message);
            "editMessageText"
        } else {
            "sendMessage"
        };
        let result: Result<Value, _> = self.bot.request(method, Some(payload)).await;
        let message = existing.or_else(|| {
            result
                .ok()
                .and_then(|r| r.pointer("/result/message_id").and_then(Value::as_i64))
        });
        if let Some(message) = message {
            self.screens.insert(
                chat,
                Screen {
                    key,
                    message,
                    agent: None,
                    rendered: text,
                    refresh: false,
                    requests: true,
                    updated: tokio::time::Instant::now(),
                },
            );
        }
    }
    async fn refresh_requests(&mut self) {
        let screens: Vec<_> = self
            .screens
            .iter()
            .filter(|(_, screen)| screen.requests)
            .map(|(chat, screen)| (*chat, screen.message))
            .collect();
        for (chat, message) in screens {
            self.open_requests(chat, Some(message)).await;
        }
    }
    async fn prompt_offer(
        &self,
        chat: i64,
        text: &str,
        buttons: Value,
        message: Option<i64>,
    ) -> Option<i64> {
        let mut body = json!({"chat_id":chat,"text":message_text(text, &self.config.token, 3500),"parse_mode":"HTML","reply_markup":{"inline_keyboard":buttons}});
        let method = if let Some(message) = message {
            body["message_id"] = json!(message);
            "editMessageText"
        } else {
            "sendMessage"
        };
        let result: Result<Value, _> = self.bot.request(method, Some(body)).await;
        message.or_else(|| {
            result
                .ok()
                .and_then(|v| v.pointer("/result/message_id").and_then(Value::as_i64))
        })
    }
    async fn show_full_command(&mut self, chat: i64, command: &str) {
        let clean = redact(command, &self.config.token);
        let escaped = message_text(&clean, &self.config.token, usize::MAX);
        if clean.chars().count() <= 3500 {
            self.queue_html(chat, format!("<pre>{escaped}</pre>"), None);
            return;
        }
        let path =
            std::env::temp_dir().join(format!("agentsflow-command-{}.txt", uuid::Uuid::new_v4()));
        let file = TemporaryCommand(path.clone());
        if std::fs::write(&path, &clean).is_ok() {
            let result: Result<Value, _> = self
                .bot
                .request_with_form_data(
                    "sendDocument",
                    json!({"chat_id":chat}),
                    vec![("document", path)],
                )
                .await;
            if result.is_ok_and(|value| value.get("ok").and_then(Value::as_bool) == Some(true)) {
                return;
            }
        }
        drop(file);
        let mut chunk = String::new();
        for ch in clean.chars() {
            chunk.push(ch);
            if chunk.chars().count() == 500 {
                let text = message_text(&chunk, &self.config.token, 3489);
                self.queue_item(chat, format!("<pre>{text}</pre>"), None, true);
                chunk.clear();
            }
        }
        if !chunk.is_empty() {
            let text = message_text(&chunk, &self.config.token, 3489);
            self.queue_item(chat, format!("<pre>{text}</pre>"), None, true);
        }
    }
    async fn submit_draft(&mut self, chat: i64, stopped: bool, confirmed: bool) {
        if !self.config.prompts {
            let message = self.drafts.remove(&chat).and_then(|draft| draft.message);
            self.draft_feedback(
                chat,
                message,
                tr(
                    self.language(chat),
                    "Отправка заданий из Telegram выключена владельцем",
                ),
            )
            .await;
            return;
        }
        let Some(draft) = self.drafts.get(&chat) else {
            self.queue(chat, tr(self.language(chat), "Задание устарело"), None);
            return;
        };
        if draft.expires <= tokio::time::Instant::now() {
            let message = self.drafts.remove(&chat).and_then(|draft| draft.message);
            self.draft_feedback(
                chat,
                message,
                tr(self.language(chat), "Время ввода истекло"),
            )
            .await;
            return;
        }
        let Some(text) = draft.text.clone() else {
            return;
        };
        let agent = draft.agent.clone();
        let key = draft.key;
        let message = draft.message;
        let Some(actor) = self.agents.get(&agent).cloned() else {
            self.drafts.remove(&chat);
            self.draft_feedback(chat, message, tr(self.language(chat), "Нет такого агента"))
                .await;
            return;
        };
        let bypass = self
            .team
            .get(&agent)
            .is_some_and(|member| member.mode == Some(crate::team::AccessMode::Bypass));
        if bypass && !self.bypass_confirmed.contains(&agent) && !confirmed {
            let message = self.prompt_offer(chat, &i18n::render(self.language(chat), "⚠ У {agent} режим BYPASS: его команды выполняются без запросов и без песочницы. Отправить?", &[("agent", agent.as_str())]), json!([[{"text":tr(self.language(chat), "Да, отправить"),"callback_data":format!("draft:confirm:{key}")},{"text":tr(self.language(chat), "Отмена"),"callback_data":format!("draft:cancel:{key}")} ]]), message).await;
            if let Some(draft) = self.drafts.get_mut(&chat) {
                draft.message = message;
            }
            return;
        }
        if confirmed && bypass {
            self.bypass_confirmed.insert(agent.clone());
        }
        if actor.state().busy && !stopped {
            let message = self.prompt_offer(chat, &i18n::render(self.language(chat), "{agent} сейчас занят.", &[("agent", agent.as_str())]), json!([[{"text":tr(self.language(chat), "⏹ Остановить и отправить"),"callback_data":format!("draft:stop:{key}")},{"text":tr(self.language(chat), "Отмена"),"callback_data":format!("draft:cancel:{key}")} ]]), message).await;
            if let Some(draft) = self.drafts.get_mut(&chat) {
                draft.message = message;
            }
            return;
        }
        if stopped && actor.state().busy {
            if actor.interrupt().await.is_err() {
                self.draft_feedback(
                    chat,
                    message,
                    tr(self.language(chat), "Не удалось остановить агента"),
                )
                .await;
                return;
            }
            let idle = tokio::time::timeout(Duration::from_secs(15), async {
                while actor.state().busy {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await;
            if idle.is_err() {
                self.draft_feedback(
                    chat,
                    message,
                    tr(self.language(chat), "Агент не остановился"),
                )
                .await;
                return;
            }
        }
        match actor.prompt(text).await {
            Ok(()) => {
                self.drafts.remove(&chat);
                if let Some(message) = message {
                    self.edit(vec![(
                        chat,
                        message,
                        i18n::render(
                            self.language(chat),
                            "✔ Передано {agent}",
                            &[("agent", agent.as_str())],
                        ),
                    )])
                    .await;
                    self.screens.remove(&chat);
                } else {
                    self.queue(
                        chat,
                        &i18n::render(
                            self.language(chat),
                            "✔ Передано {agent}",
                            &[("agent", agent.as_str())],
                        ),
                        None,
                    );
                }
            }
            Err(_) => {
                self.draft_feedback(
                    chat,
                    message,
                    tr(self.language(chat), "Не удалось передать задание"),
                )
                .await
            }
        }
    }
    async fn draft_feedback(&mut self, chat: i64, message: Option<i64>, text: &str) {
        if let Some(message) = message {
            self.edit(vec![(chat, message, text.into())]).await;
            self.screens.remove(&chat);
        } else {
            self.queue(chat, text, None);
        }
    }
    async fn consume_update(&mut self, update: &Value) -> std::io::Result<()> {
        let id = update.get("update_id").and_then(Value::as_i64);
        if !id.is_some_and(|id| self.update_ids.ids.contains(&id)) {
            self.retry_update = false;
            self.update_key = id.map(|id| {
                let bot = self.config.token.split(':').next().unwrap_or_default();
                let bot = bot.parse::<u64>().unwrap_or_default();
                format!("tg-{bot}-{id}")
            });
            self.update(update).await;
            self.update_key = None;
            if self.retry_update {
                return Err(std::io::Error::other("задание ещё не принято"));
            }
        }
        if let Some(id) = id {
            self.update_ids.save(id)?;
        }
        Ok(())
    }

    async fn update(&mut self, update: &Value) {
        if let Some(callback) = update.get("callback_query") {
            let id = callback.get("id").and_then(Value::as_str).unwrap_or("");
            let user = callback.pointer("/from/id").and_then(Value::as_i64);
            if !user.is_some_and(|id| self.config.users.contains(&id)) {
                self.rejected += 1;
                return;
            }
            if callback
                .pointer("/message/chat/type")
                .and_then(Value::as_str)
                != Some("private")
                || callback.pointer("/message/chat/id").and_then(Value::as_i64) != user
            {
                self.answer(
                    id,
                    tr(self.language(user.unwrap_or_default()), "нет доступа"),
                )
                .await;
                return;
            }
            let data = callback.get("data").and_then(Value::as_str).unwrap_or("");
            if data.starts_with("draft:") {
                let chat = user.unwrap_or_default();
                let parts: Vec<_> = data.split(':').collect();
                let key = parts.get(2).and_then(|s| s.parse::<u64>().ok());
                if !self
                    .drafts
                    .get(&chat)
                    .is_some_and(|draft| Some(draft.key) == key)
                {
                    self.answer(
                        id,
                        tr(self.language(user.unwrap_or_default()), "Задание устарело"),
                    )
                    .await;
                    return;
                }
                match parts.get(1).copied() {
                    Some("cancel") => {
                        let message = self.drafts.remove(&chat).and_then(|draft| draft.message);
                        if let Some(message) = message {
                            self.open_team(chat, None, Some(message)).await;
                        } else {
                            self.queue(
                                chat,
                                tr(self.language(user.unwrap_or_default()), "Отменено"),
                                None,
                            );
                        }
                    }
                    Some("confirm") => self.submit_draft(chat, false, true).await,
                    Some("stop") => self.submit_draft(chat, true, false).await,
                    _ => {}
                }
                self.answer(id, "").await;
                return;
            }
            if data.starts_with("s:") {
                let chat = user.unwrap_or_default();
                let message = callback
                    .pointer("/message/message_id")
                    .and_then(Value::as_i64);
                self.screens.remove(&chat);
                let flash = self.route(chat, message, data).await;
                self.answer(id, &flash).await;
                if let Some(ticket) = self.pending_switch.take() {
                    let _ = ticket.commit();
                }
                return;
            }
            if data.starts_with("ui:") {
                let chat = user.unwrap_or_default();
                self.drafts.remove(&chat);
                self.inputs.remove(&chat);
                let parts: Vec<_> = data.split(':').collect();
                let key = parts.get(2).and_then(|v| v.parse::<u64>().ok());
                let screen = self.screens.get(&chat);
                if !screen.is_some_and(|s| Some(s.key) == key) {
                    self.answer(
                        id,
                        tr(
                            self.language(user.unwrap_or_default()),
                            "Экран устарел - открыл заново",
                        ),
                    )
                    .await;
                    let message = callback
                        .pointer("/message/message_id")
                        .and_then(Value::as_i64);
                    if let Some(message) = message {
                        self.open_team(chat, None, Some(message)).await;
                    }
                    return;
                }
                let message = screen.map(|s| s.message);
                let active_agent = screen.and_then(|s| s.agent.clone());
                match parts.get(1).copied() {
                    Some("team") => self.open_team(chat, None, message).await,
                    Some("requests") => self.open_requests(chat, message).await,
                    Some("request") => {
                        let request = parts.get(3).and_then(|v| v.parse::<u64>().ok());
                        let card = request.and_then(|request| {
                            self.pending
                                .get(&request)
                                .filter(|pending| {
                                    self.agents.get(&pending.agent).is_some_and(|actor| {
                                        actor.state().pending.contains(&pending.id)
                                    })
                                })
                                .and_then(|pending| {
                                    pending
                                        .texts
                                        .get(&chat)
                                        .cloned()
                                        .map(|text| (request, text))
                                })
                        });
                        if let Some((request, text)) = card {
                            self.queue_html(chat, text, Some(request));
                        } else {
                            self.open_requests(chat, message).await;
                        }
                    }
                    Some("lang") => {
                        match self.toggle_language(chat) {
                            Ok(lang) => {
                                self.set_chat_commands(chat, lang).await;
                                self.queue(chat, tr(lang, "Язык: русский"), None);
                            }
                            Err(_) => self.queue(
                                chat,
                                tr(
                                    self.language(user.unwrap_or_default()),
                                    "Не удалось сохранить язык",
                                ),
                                None,
                            ),
                        }
                        self.open_more(chat, message).await;
                    }
                    Some("mute") => {
                        if !self.muted.remove(&chat) {
                            self.muted.insert(chat);
                        }
                        self.open_more(chat, message).await;
                    }
                    Some("agent") => {
                        let agent = parts
                            .get(3)
                            .and_then(|s| s.parse::<usize>().ok())
                            .and_then(|i| self.team.members.get(i))
                            .map(|m| m.id.clone());
                        self.open_team(chat, agent, message).await;
                    }
                    Some("stop") => {
                        if let Some(actor) = active_agent
                            .as_ref()
                            .and_then(|agent| self.agents.get(agent))
                        {
                            let _ = actor.interrupt().await;
                        }
                        self.open_team(chat, active_agent, message).await;
                    }
                    Some("restart") => {
                        if let Some(actor) = active_agent
                            .as_ref()
                            .and_then(|agent| self.agents.get(agent))
                        {
                            let _ = actor.restart().await;
                        }
                        self.open_team(chat, active_agent, message).await;
                    }
                    Some("write") if self.config.prompts => {
                        if let Some(agent) = active_agent {
                            self.inputs.remove(&chat);
                            self.next_key = self.next_key.wrapping_add(1);
                            let key = self.next_key;
                            self.drafts.insert(
                                chat,
                                Draft {
                                    agent: agent.clone(),
                                    text: None,
                                    expires: tokio::time::Instant::now() + Duration::from_secs(600),
                                    key,
                                    message,
                                },
                            );
                            self.prompt_offer(chat, &i18n::render(self.language(chat), "Что передать {agent}? Следующее сообщение уйдёт ему как задание.", &[("agent", agent.as_str())]), json!([[{"text":tr(self.language(user.unwrap_or_default()), "Отмена"),"callback_data":format!("draft:cancel:{key}")} ]]), message).await;
                            if let Some(screen) = self.screens.get_mut(&chat) {
                                screen.refresh = false;
                            }
                        }
                    }
                    Some("tasks") => {
                        if let (Some(agent), Some(message)) = (active_agent, message) {
                            if let Some(screen) = self.screens.get_mut(&chat) {
                                screen.refresh = false;
                            }
                            let tasks = self
                                .hub
                                .tasks(false)
                                .into_iter()
                                .filter(|task| task.assignee.as_ref() == Some(&agent))
                                .map(|task| {
                                    format!(
                                        "{} · {:?} · {}%",
                                        task.title, task.status, task.progress
                                    )
                                })
                                .collect::<Vec<_>>();
                            let text = if tasks.is_empty() {
                                tr(self.language(user.unwrap_or_default()), "Нет задач").to_owned()
                            } else {
                                tasks.join("\n")
                            };
                            let text = message_text(&text, &self.config.token, 3500);
                            let member_index = self
                                .team
                                .members
                                .iter()
                                .position(|member| member.id == agent)
                                .unwrap_or(0);
                            self.retry_request("editMessageText", json!({"chat_id":chat,"message_id":message,"text":text,"reply_markup":{"inline_keyboard":[[{"text":tr(self.language(user.unwrap_or_default()), "← Назад"),"callback_data":format!("ui:agent:{}:{member_index}", key.unwrap_or_default())}]]}})).await;
                        }
                    }
                    _ => {}
                }
                self.answer(id, "").await;
                return;
            }
            let parsed = data
                .strip_prefix("perm:")
                .and_then(|value| value.split_once(':'))
                .and_then(|(action, key)| key.parse::<u64>().ok().map(|key| (action, key)))
                .or_else(|| {
                    data.get(..1)
                        .zip(data.get(1..).and_then(|s| s.parse::<u64>().ok()))
                });
            let Some((action, key)) = parsed else {
                self.answer(
                    id,
                    tr(self.language(user.unwrap_or_default()), "запрос недоступен"),
                )
                .await;
                return;
            };
            if !matches!(action, "a" | "d" | "c" | "n" | "f") {
                self.answer(
                    id,
                    tr(self.language(user.unwrap_or_default()), "запрос недоступен"),
                )
                .await;
                return;
            }
            let Some(pending) = self.pending.get(&key) else {
                self.answer(
                    id,
                    tr(self.language(user.unwrap_or_default()), "уже решено"),
                )
                .await;
                return;
            };
            if action == "f" {
                let detail = pending.detail.clone();
                self.show_full_command(user.unwrap_or_default(), &detail)
                    .await;
                self.answer(id, "").await;
                return;
            }
            if action == "c" && pending.guarded {
                let chat = user.unwrap_or_default();
                let message = callback
                    .pointer("/message/message_id")
                    .and_then(Value::as_i64)
                    .or_else(|| {
                        pending
                            .messages
                            .get(&chat)
                            .and_then(|messages| messages.last().copied())
                    });
                if let Some(pending) = self.pending.get_mut(&key) {
                    pending.confirming.insert(chat);
                }
                if let Some(message) = message {
                    self.retry_request("editMessageText", json!({"chat_id":chat,"message_id":message,"text":tr(self.language(user.unwrap_or_default()), "Точно разрешить опасную команду?"),"reply_markup":{"inline_keyboard":[[{"text":tr(self.language(user.unwrap_or_default()), "✅ Да, разрешить"),"callback_data":format!("perm:a:{key}")},{"text":tr(self.language(user.unwrap_or_default()), "← Нет"),"callback_data":format!("perm:n:{key}")}]]}})).await;
                }
                self.answer(id, "").await;
                return;
            }
            if action == "n" {
                let chat = user.unwrap_or_default();
                let clicked = callback
                    .pointer("/message/message_id")
                    .and_then(Value::as_i64);
                let data = if let Some(pending) = self.pending.get_mut(&key) {
                    pending.confirming.remove(&chat);
                    clicked
                        .or_else(|| {
                            pending
                                .messages
                                .get(&chat)
                                .and_then(|messages| messages.last().copied())
                        })
                        .map(|message| {
                            (
                                message,
                                pending.texts.get(&chat).cloned().unwrap_or_default(),
                                pending.detail.chars().count() > 600,
                            )
                        })
                } else {
                    None
                };
                if let Some((message, text, long)) = data {
                    let mut rows = vec![vec![
                        json!({"text":tr(self.language(chat), "⛔ Отклонить"),"callback_data":format!("perm:d:{key}")}),
                        json!({"text":tr(self.language(chat), "Разрешить всё равно…"),"callback_data":format!("perm:c:{key}")}),
                    ]];
                    if long {
                        rows.push(vec![json!({"text":tr(self.language(chat), "Показать полностью"),"callback_data":format!("perm:f:{key}")})]);
                    }
                    self.retry_request("editMessageText", json!({"chat_id":chat,"message_id":message,"text":text,"parse_mode":"HTML","reply_markup":{"inline_keyboard":rows}})).await;
                }
                self.answer(
                    id,
                    tr(
                        self.language(user.unwrap_or_default()),
                        "Запрос остаётся открытым",
                    ),
                )
                .await;
                return;
            }
            if action == "a"
                && pending.guarded
                && !pending.confirming.contains(&user.unwrap_or_default())
            {
                self.answer(
                    id,
                    tr(
                        self.language(user.unwrap_or_default()),
                        "Подтвердите опасную команду",
                    ),
                )
                .await;
                return;
            }
            let allow = action == "a";
            let result = match self.agents.get(&pending.agent) {
                Some(actor) => actor.respond(pending.id.clone(), allow).await,
                None => Err(HubError::NotFound),
            };
            if result.is_ok() {
                self.answer(
                    id,
                    if allow {
                        tr(self.language(user.unwrap_or_default()), "разрешено")
                    } else {
                        tr(self.language(user.unwrap_or_default()), "отклонено")
                    },
                )
                .await;
                if let Some(pending) = self.pending.remove(&key) {
                    self.edit(
                        pending
                            .messages
                            .into_iter()
                            .flat_map(|(chat, messages)| {
                                let label = format!(
                                    "{} · {} · {}: {}",
                                    own_decision_for(self.language(chat), allow),
                                    format_time(now_ms(), now_ms()),
                                    pending.agent,
                                    pending.detail.chars().take(100).collect::<String>()
                                );
                                messages
                                    .into_iter()
                                    .map(move |message| (chat, message, label.clone()))
                            })
                            .collect(),
                    )
                    .await;
                }
            } else {
                self.answer(
                    id,
                    tr(self.language(user.unwrap_or_default()), "уже решено"),
                )
                .await;
            }
        } else if let Some(message) = update.get("message") {
            let user = message.pointer("/from/id").and_then(Value::as_i64);
            if !user.is_some_and(|id| self.config.users.contains(&id)) {
                self.rejected += 1;
                return;
            }
            if message.pointer("/chat/type").and_then(Value::as_str) != Some("private")
                || message.pointer("/chat/id").and_then(Value::as_i64) != user
            {
                return;
            }
            let chat = user.unwrap_or_default();
            if self.take_file(chat, message) {
                return;
            }
            let raw = message.get("text").and_then(Value::as_str).unwrap_or("");
            let limited = limit_update_text(raw);
            if limited.len() != raw.len() {
                self.queue(
                    chat,
                    tr(self.language(chat), "Сообщение обрезано до 16 КиБ."),
                    None,
                );
            }
            let raw = limited;
            let is_menu = raw.starts_with('/')
                || matches!(
                    raw,
                    "👥 Команда"
                        | "🔐 Запросы"
                        | "📋 Доска"
                        | "✉ Почта"
                        | "⚙ Ещё"
                        | "👥 Team"
                        | "🔐 Requests"
                        | "📋 Board"
                        | "✉ Mail"
                        | "⚙ More"
                );
            // An answer must not overtake the files sent for it.
            if !is_menu && self.hold_text(chat, raw, true) {
                return;
            }
            if !is_menu && self.inputs.contains_key(&chat) {
                self.process_input(chat, raw).await;
                return;
            }
            if !is_menu && self.drafts.contains_key(&chat) {
                let text = raw.trim();
                if text.is_empty() || text.chars().count() > 8000 {
                    self.queue(
                        chat,
                        tr(
                            self.language(user.unwrap_or_default()),
                            "Введите текст задания длиной до 8000 символов",
                        ),
                        None,
                    );
                    return;
                }
                if let Some(draft) = self.drafts.get_mut(&chat) {
                    draft.text = Some(text.to_owned());
                }
                self.submit_draft(chat, false, false).await;
                return;
            }
            if is_menu {
                self.drafts.remove(&chat);
                self.inputs.remove(&chat);
            }
            if self.handle_command(chat, raw).await {
                return;
            }
            // Text after files is what to do with them.
            if !is_menu && self.hold_text(chat, raw, false) {
                return;
            }
            // Home mode: free text is a message for the orchestrator.
            if !is_menu
                && !raw.trim().is_empty()
                && let Some(runs) = self.control.as_ref().and_then(|c| c.runs.clone())
            {
                let answer = if !self.config.prompts {
                    tr(
                        self.language(user.unwrap_or_default()),
                        "Отправка заданий из Telegram выключена владельцем",
                    )
                    .to_owned()
                } else {
                    match runs.owner_message(raw, Vec::new(), self.update_key.as_deref()) {
                        Ok(()) => tr(
                            self.language(user.unwrap_or_default()),
                            "🧭 Принял, разбираю…",
                        )
                        .to_owned(),
                        Err(error) => {
                            self.retry_update = self.update_key.is_some()
                                && error == crate::orchestrator::inbox_save_error();
                            if self.retry_update {
                                crate::server_diag!("telegram: повторим сохранение задания");
                                return;
                            }
                            i18n::render(
                                self.language(chat),
                                "Не получилось: {error}",
                                &[("error", &error)],
                            )
                        }
                    }
                };
                self.queue(chat, &answer, None);
                return;
            }
            if let Some(args) = raw.strip_prefix("/ask ") {
                if !self.config.prompts {
                    self.queue(
                        chat,
                        tr(
                            self.language(user.unwrap_or_default()),
                            "Отправка заданий из Telegram выключена владельцем",
                        ),
                        None,
                    );
                    return;
                }
                let Some((agent, text)) = args.trim().split_once(char::is_whitespace) else {
                    self.queue(
                        chat,
                        tr(
                            self.language(user.unwrap_or_default()),
                            "Укажите имя агента и текст задания",
                        ),
                        None,
                    );
                    return;
                };
                let text = text.trim();
                if text.is_empty() || text.chars().count() > 8000 {
                    self.queue(
                        chat,
                        tr(
                            self.language(user.unwrap_or_default()),
                            "Введите текст задания длиной до 8000 символов",
                        ),
                        None,
                    );
                    return;
                }
                self.next_key = self.next_key.wrapping_add(1);
                self.drafts.insert(
                    chat,
                    Draft {
                        agent: AgentId::from(agent),
                        text: Some(text.to_owned()),
                        expires: tokio::time::Instant::now() + Duration::from_secs(600),
                        key: self.next_key,
                        message: None,
                    },
                );
                self.submit_draft(chat, false, false).await;
                return;
            }
            if raw == "/lang" {
                match self.toggle_language(chat) {
                    Ok(lang) => {
                        self.set_chat_commands(chat, lang).await;
                        self.queue(chat, tr(lang, "Язык: русский"), None);
                    }
                    Err(_) => self.queue(
                        chat,
                        tr(
                            self.language(user.unwrap_or_default()),
                            "Не удалось сохранить язык",
                        ),
                        None,
                    ),
                }
                return;
            }
            if matches!(raw, "/team" | "/status" | "👥 Команда" | "👥 Team") {
                self.open_team(chat, None, None).await;
                return;
            }
            if matches!(raw, "/more" | "⚙ Ещё" | "⚙ More") {
                self.open_more(chat, None).await;
                return;
            }
            if matches!(raw, "/requests" | "🔐 Запросы" | "🔐 Requests") {
                self.open_requests(chat, None).await;
                return;
            }
            if matches!(raw, "/agent") {
                self.open_team(chat, None, None).await;
                return;
            }
            if let Some(id) = raw.strip_prefix("/agent ") {
                let agent = AgentId::from(id.trim());
                if self.team.get(&agent).is_some() {
                    self.open_team(chat, Some(agent), None).await;
                } else {
                    self.queue(
                        chat,
                        tr(self.language(user.unwrap_or_default()), "Нет такого агента"),
                        None,
                    );
                }
                return;
            }
            let mut words = message
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .split_whitespace();
            let command = match raw {
                "📋 Доска" | "📋 Board" => "/board",
                "✉ Почта" | "✉ Mail" => "/mail",
                "🔐 Запросы" => "/requests",
                "⚙ Ещё" => "/more",
                _ => words.next().unwrap_or("").split('@').next().unwrap_or(""),
            };
            let answer = match command {
                "/start" | "/help" => screens::help_text(self.language(user.unwrap_or_default())),
                "/ask" => tr(
                    self.language(user.unwrap_or_default()),
                    "Укажите агента и задание: /ask <имя> <текст>",
                )
                .to_owned(),
                "/mute" => {
                    self.muted.insert(chat);
                    tr(self.language(user.unwrap_or_default()), "Тишина включена").to_owned()
                }
                "/unmute" => {
                    self.muted.remove(&chat);
                    tr(self.language(user.unwrap_or_default()), "Звук включён").to_owned()
                }
                "/requests" => {
                    if self.pending.is_empty() {
                        tr(
                            self.language(user.unwrap_or_default()),
                            "Ничего не ждёт вашего решения ✔",
                        )
                        .to_owned()
                    } else {
                        let list = self
                            .pending
                            .values()
                            .map(|pending| {
                                format!(
                                    "{}: {}",
                                    pending.agent,
                                    pending.detail.chars().take(120).collect::<String>()
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        i18n::render(
                            self.language(chat),
                            "Ожидают вашего решения (карточки присланы выше):\n{list}",
                            &[("list", &list)],
                        )
                    }
                }
                "/status" => self
                    .team
                    .members
                    .iter()
                    .map(|m| {
                        let state = self
                            .agents
                            .get(&m.id)
                            .map(|a| a.state())
                            .unwrap_or_default();
                        let mode = match m.mode {
                            Some(crate::team::AccessMode::Ask) => "ask",
                            Some(crate::team::AccessMode::Auto) => "auto",
                            Some(crate::team::AccessMode::Smart) => "smart",
                            Some(crate::team::AccessMode::Bypass) => "bypass",
                            None => "ask",
                        };
                        format!(
                            "{} {} {} pending: {}",
                            m.id,
                            mode,
                            if state.busy { "busy" } else { "idle" },
                            if state.pending.is_empty() {
                                "-".into()
                            } else {
                                state.pending.join(", ")
                            }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                "/stop" => match words
                    .next()
                    .and_then(|id| self.agents.get(&AgentId::from(id)))
                {
                    Some(actor) => match actor.interrupt().await {
                        Ok(()) => tr(self.language(user.unwrap_or_default()), "остановлено"),
                        Err(HubError::NotBusy) => {
                            tr(self.language(user.unwrap_or_default()), "не занят")
                        }
                        Err(_) => tr(
                            self.language(user.unwrap_or_default()),
                            "не удалось остановить",
                        ),
                    }
                    .into(),
                    None => tr(self.language(user.unwrap_or_default()), "нет такого агента").into(),
                },
                _ => tr(self.language(user.unwrap_or_default()), "Используйте /help").into(),
            };
            self.queue(chat, &answer, None);
        }
    }
}

/// What the owner is told about: a change of any part of it is news.
fn work_signature(work: &agentsflow_events::WorkInfo) -> String {
    format!(
        "{:?}|{}|{}|{}|{}",
        work.state,
        work.owner_review,
        work.questions.iter().filter(|q| q.answer.is_none()).count(),
        work.proposal.is_some(),
        work.silent_since_ms.is_some()
    )
}

fn retry_after(result: &Result<Value, frankenstein::Error>) -> Option<u64> {
    match result {
        Err(frankenstein::Error::Api(error)) => error
            .parameters
            .as_ref()
            .and_then(|p| p.retry_after)
            .map(u64::from),
        Ok(value) if value.get("ok").and_then(Value::as_bool) == Some(false) => value
            .pointer("/parameters/retry_after")
            .and_then(Value::as_u64),
        _ => None,
    }
}

fn retryable(result: &Result<Value, frankenstein::Error>) -> bool {
    match result {
        Ok(value) => {
            value.get("ok").and_then(Value::as_bool) == Some(false)
                && value
                    .get("error_code")
                    .and_then(Value::as_u64)
                    .is_some_and(|code| code == 429 || code >= 500)
        }
        Err(frankenstein::Error::Api(error)) => error.error_code == 429 || error.error_code >= 500,
        Err(_) => true,
    }
}

type IncomingUpdate = (Value, oneshot::Sender<bool>);

async fn poll(config: Config, tx: mpsc::Sender<IncomingUpdate>, mut stop: watch::Receiver<bool>) {
    let bot = config.bot();
    let mut offset = 0_i64;
    let mut delay = 1_u64;
    let mut connected = false;
    loop {
        let result: Result<Value, _> = tokio::select! {
            biased;
            _ = stop.wait_for(|v| *v) => break,
            result = async {
                if connected { bot.request("getUpdates", Some(json!({"offset":offset,"timeout":30,"allowed_updates":["message","callback_query"]}))).await }
                else { bot.request::<Value, Value>("getMe", None).await }
            } => result,
        };
        if let Ok(value) = &result {
            if value.get("ok").and_then(Value::as_bool) == Some(true) {
                delay = 1;
                if !connected {
                    let username: String = value
                        .pointer("/result/username")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .take(32)
                        .collect();
                    let username = if username.contains(&config.token) {
                        "redacted"
                    } else {
                        username.as_str()
                    };
                    crate::diag::diag(
                        "INFO",
                        &format!(
                            "telegram: connected as @{}, {} user(s)",
                            username,
                            config.users.len()
                        ),
                    );
                    connected = true;
                    let _: Result<Value, _> =
                        bot.request("setMyCommands", Some(bot_commands())).await;
                } else if let Some(updates) = value.get("result").and_then(Value::as_array) {
                    for update in updates {
                        let Some(id) = update.get("update_id").and_then(Value::as_i64) else {
                            continue;
                        };
                        if id < offset {
                            continue;
                        }
                        let (ack, received) = oneshot::channel();
                        if tx.send((update.clone(), ack)).await.is_err() {
                            return;
                        }
                        let accepted = tokio::select! {
                            biased;
                            _ = stop.wait_for(|v| *v) => return,
                            accepted = received => accepted.unwrap_or(false),
                        };
                        if !accepted {
                            tokio::select! {
                                _ = stop.wait_for(|v| *v) => return,
                                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                            }
                            break;
                        }
                        offset = id.saturating_add(1);
                    }
                    if updates.is_empty()
                        || updates.iter().all(|update| {
                            update
                                .get("update_id")
                                .and_then(Value::as_i64)
                                .is_none_or(|id| id < offset)
                        })
                    {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
                continue;
            }
        }
        if config.proxy.is_some() {
            config.log_transport_error(if connected { "polling" } else { "connection" }, &result);
        } else if !connected {
            crate::server_diag!("telegram: connection failed; retrying");
        }
        let wait = retry_after(&result).unwrap_or(delay);
        tokio::select! { biased; _ = stop.wait_for(|v| *v) => break, _ = tokio::time::sleep(Duration::from_secs(wait)) => {} }
        delay = (delay * 2).min(60);
    }
}

/// What the bridge tells the owner from the history it finds when it starts:
/// waiting permission requests, the agents' words, and the gateway's own
/// notices written before it started (which runs a restart cut off).
fn replays_at_start(event: &Event) -> bool {
    match event {
        Event::PermissionRequest { .. }
        | Event::Message {
            role: Role::Assistant,
            delta: false,
            ..
        } => true,
        Event::Mail { from, to, .. } => {
            from.as_str() == crate::runs::NOTICE_FROM && *to == AgentId::orchestrator()
        }
        _ => false,
    }
}

pub async fn run(
    config: Config,
    hub: Hub,
    agents: Agents,
    team: Team,
    control: Option<Control>,
    project_state_dir: std::path::PathBuf,
    mut stop: watch::Receiver<bool>,
) {
    let (history, mut events) = hub.subscribe();
    let mut bridge = Bridge::with_hub(config.clone(), agents, team, hub.clone());
    bridge.control = control;
    let state_dir = bridge
        .control
        .as_ref()
        .and_then(|c| c.runs.as_ref())
        .map(|runs| runs.home().state_dir())
        .unwrap_or(project_state_dir);
    bridge.set_language_file(state_dir.join("telegram-languages.json"));
    let bot = config
        .token
        .split(':')
        .next()
        .and_then(|id| id.parse::<u64>().ok())
        .unwrap_or_default();
    bridge.update_ids =
        SavedIds::open(Some(state_dir.join(format!("telegram-updates-{bot}.json"))));
    bridge.sent_notices =
        SavedIds::open(Some(state_dir.join(format!("telegram-notices-{bot}.json"))));
    if let Some(name) = bridge
        .control
        .as_ref()
        .and_then(|control| control.announce.clone())
    {
        for chat in bridge.config.users.clone() {
            if !bridge.muted.contains(&chat) {
                let text = i18n::render(
                    bridge.language(chat),
                    "📁 Проект: {name}. Команда перезапущена.",
                    &[("name", &name)],
                );
                bridge.queue(chat, &text, None);
            }
        }
    }
    for event in history {
        if replays_at_start(&event.event) {
            bridge.handle_event(event);
        }
    }
    let mut fetched = bridge.fetched_rx.take().expect("taken once");
    let (tx, mut updates) = mpsc::channel(1);
    let polling = tokio::task::spawn_local(poll(config, tx, stop.clone()));
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    let mut stats = tokio::time::interval(Duration::from_secs(60));
    let mut screens = tokio::time::interval(Duration::from_secs(5));
    let mut operation_stop = stop.clone();
    loop {
        tokio::select! {
                   biased;
                   _ = stop.wait_for(|v| *v) => break,
                   event = events.recv() => match event {
                       Ok(event) => { let refresh = matches!(event.event, Event::PermissionRequest { .. } | Event::PermissionResolved { .. } | Event::Done { .. }); let workflow = matches!(event.event, Event::Workflow { .. }); let edits = bridge.handle_event(event); tokio::select! { biased; _ = operation_stop.wait_for(|v| *v) => break, _ = async { bridge.edit(edits).await; if refresh { bridge.refresh_requests().await; }
        if workflow { bridge.refresh_workflow().await; } } => {} } }
                       Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                           let (history, receiver) = hub.subscribe(); events = receiver;
                           for event in &history {
                               if matches!(event.event, Event::PermissionResolved { .. }) {
                                   let edits = bridge.handle_event(event.clone());
                                   tokio::select! { biased; _ = operation_stop.wait_for(|v| *v) => break, _ = bridge.edit(edits) => {} }
                               }
                           }
                           for event in history { if matches!(event.event, Event::PermissionRequest { .. }) { bridge.handle_event(event); } }
                       }
                       Err(_) => break,
                   },
                   Some(file) = fetched.recv() => bridge.fetched(file),
                    Some((update, ack)) = updates.recv() => {
                        let result = tokio::select! {
                            biased;
                            _ = operation_stop.wait_for(|v| *v) => break,
                            result = bridge.consume_update(&update) => result,
                        };
                        if let Err(error) = &result {
                            crate::server_diag!("telegram: не записано подтверждение обновления: {error}");
                        }
                        let _ = ack.send(result.is_ok());
                    },
                   _ = tick.tick() => tokio::select! { biased; _ = operation_stop.wait_for(|v| *v) => break, _ = async { bridge.settle_inbox().await; bridge.flush().await; } => {} },
                   _ = stats.tick() => if bridge.rejected > 0 { crate::server_diag!("telegram: ignored {} unauthorized updates", bridge.rejected); bridge.rejected = 0; },
                   _ = screens.tick() => tokio::select! { biased; _ = operation_stop.wait_for(|v| *v) => break, _ = async { bridge.refresh_screens().await; bridge.refresh_workflow().await; } => {} },
               }
    }
    polling.abort();
    let _ = polling.await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentsflow_adapters::Agent;
    use axum::{
        Json, Router,
        extract::{Path, State},
        routing::post,
    };
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn duplicate_update_does_not_create_another_task_after_restart() {
        let directory =
            std::env::temp_dir().join(format!("agentsflow-updates-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("updates.json");
        let board = directory.join("board.json");
        let config = Config::parse("12:secret".into(), "11", "http://127.0.0.1:1".into()).unwrap();
        let update = json!({"update_id":42,"message":{"from":{"id":11},"chat":{"id":11,"type":"private"},"text":"/task Первая"}});
        {
            let hub = Hub::new();
            hub.set_board_file(&board).unwrap();
            let mut bridge = Bridge::with_hub(
                config.clone(),
                Agents::new(),
                Team::preset("pair").unwrap(),
                hub.clone(),
            );
            bridge.update_ids = SavedIds::open(Some(path.clone()));
            bridge.consume_update(&update).await.unwrap();
            bridge.consume_update(&update).await.unwrap();
            assert_eq!(hub.tasks(false).len(), 1);
        }
        for ack_was_saved in [true, false] {
            let hub = Hub::new();
            hub.set_board_file(&board).unwrap();
            let mut bridge = Bridge::with_hub(
                config.clone(),
                Agents::new(),
                Team::preset("pair").unwrap(),
                hub.clone(),
            );
            if ack_was_saved {
                bridge.update_ids = SavedIds::open(Some(path.clone()));
                assert!(bridge.update_ids.ids.contains(&42));
            }
            bridge.consume_update(&update).await.unwrap();
            assert_eq!(hub.tasks(false).len(), 1);
        }
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn text_limit_does_not_split_utf8() {
        let text = format!("{}я", "x".repeat(UPDATE_TEXT_LIMIT - 1));
        assert_eq!(limit_update_text(&text).len(), UPDATE_TEXT_LIMIT - 1);
    }

    type RequestLog = Arc<Mutex<Vec<(String, Value)>>>;
    type RawRequestLog = Arc<Mutex<Vec<(String, Vec<u8>)>>>;
    type AttemptLog = (Arc<std::sync::atomic::AtomicUsize>, Arc<Mutex<Vec<Value>>>);

    struct FakeAgent {
        request: bool,
        answers: Arc<Mutex<Vec<bool>>>,
    }
    impl Agent for FakeAgent {
        async fn send(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
        async fn next_events(&mut self) -> Result<Vec<Event>> {
            if self.request {
                self.request = false;
                Ok(vec![Event::PermissionRequest {
                    id: "p".into(),
                    tool: "Bash".into(),
                    input: json!({"command":"echo hi"}),
                    guard: None,
                }])
            } else {
                Ok(vec![Event::Done {
                    reason: "success".into(),
                }])
            }
        }
        async fn respond(&mut self, _: &str, allow: bool) -> Result<()> {
            self.answers.lock().unwrap().push(allow);
            Ok(())
        }
        async fn shutdown(self) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn whitelist_and_text() {
        assert_eq!(own_decision(true), "✅ Разрешено вами");
        assert_eq!(own_decision(false), "⛔ Отклонено вами");
        assert_eq!(
            resolution_label(Some(ResolutionOrigin::Response), true, ""),
            "✅ Разрешено на странице"
        );
        assert_eq!(
            resolution_label(Some(ResolutionOrigin::Response), false, ""),
            "⛔ Отклонено на странице"
        );
        assert_eq!(
            resolution_label(Some(ResolutionOrigin::Guard), false, "rm"),
            "🛡 Отклонено guard: rm"
        );
        assert_eq!(
            resolution_label(Some(ResolutionOrigin::Interrupt), false, ""),
            "⏹ Ход остановлен"
        );
        assert_eq!(resolution_label(None, false, ""), "Запрос закрыт");
        assert_eq!(format_time(1_700_000_000_000, 1_700_000_000_000), "22:13");
        assert_eq!(
            format_time(1_700_000_000_000, 1_700_086_400_000),
            "вчера 22:13"
        );
        assert_eq!(format_time(0, 3 * 86_400_000), "01.01 00:00");
        // 19:47 UTC is 00:47 of the next day at +05:00, and that day is today there.
        let evening = 1_793_821_620_000;
        assert_eq!(format_time_at(evening, evening, 0), "19:47");
        assert_eq!(format_time_at(evening, evening, 300), "00:47");
        assert_eq!(
            format_time_at(evening, evening + 6 * 3_600_000, 300),
            "00:47"
        );
        assert_eq!(
            format_time_at(evening - 3_600_000, evening, 300),
            "вчера 23:47"
        );
        assert_eq!(menu_keyboard()["is_persistent"], true);
        assert!(
            bot_commands()["commands"]
                .as_array()
                .unwrap()
                .iter()
                .any(|command| command["command"] == "ask")
        );
        assert!(Config::parse("secret".into(), "", "http://localhost".into()).is_err());
        assert!(Config::parse("".into(), "1", "http://localhost".into()).is_err());
        assert!(Config::parse("secret".into(), "1,invalid", "http://localhost".into()).is_err());
        assert_eq!(
            retry_after(&Ok(
                json!({"ok":false,"error_code":429,"parameters":{"retry_after":120}})
            )),
            Some(120)
        );
        assert_eq!(
            Config::parse("secret".into(), "1, 2,1", "http://localhost".into())
                .unwrap()
                .users,
            [1, 2]
        );
        assert!(!message_text("url?TOKEN=private", "secret", 3500).contains("private"));
        assert_eq!(
            message_text("<a>& secret ?token=abc", "secret", 3500),
            "&lt;a&gt;&amp; [redacted] ?[redacted]"
        );
        assert!(
            message_text(&"<".repeat(5000), "secret", 3500)
                .chars()
                .count()
                <= 3500
        );
    }

    #[tokio::test]
    async fn language_command_survives_restart_per_chat() {
        let path = std::env::temp_dir().join(format!(
            "agentsflow-languages-{}.json",
            uuid::Uuid::new_v4()
        ));
        let config = Config::parse("secret".into(), "11,12", "http://localhost".into()).unwrap();
        let mut first = Bridge::new(config.clone(), Agents::new(), Team::preset("pair").unwrap());
        first.set_language_file(path.clone());
        first.languages.insert(11, Lang::Ru);
        first.languages.insert(12, Lang::Ru);
        first.update(&json!({"message":{"from":{"id":11},"chat":{"id":11,"type":"private"},"text":"/lang"}})).await;
        assert_eq!(first.language(11), Lang::En);
        drop(first);
        let mut restarted = Bridge::new(config, Agents::new(), Team::preset("pair").unwrap());
        restarted.set_language_file(path.clone());
        assert_eq!(restarted.language(11), Lang::En);
        assert_eq!(restarted.language(12), Lang::Ru);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn english_keyboard_and_command_descriptions() {
        let keyboard = menu_keyboard_for(Lang::En).to_string();
        for label in ["Team", "Requests", "Board", "Mail", "More"] {
            assert!(keyboard.contains(label), "{keyboard}");
        }
        let commands = bot_commands_for(Lang::En);
        let board = commands["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["command"] == "board")
            .unwrap();
        assert_eq!(board["description"], "Task board");
        assert_eq!(
            format_time_at_for(Lang::En, 1_700_000_000_000, 1_700_086_400_000, 0),
            "yesterday 22:13"
        );
    }

    #[test]
    fn queues_compact_only_non_permission_notifications() {
        let config = Config::parse("secret".into(), "11", "http://localhost".into()).unwrap();
        let mut bridge = Bridge::new(config, Agents::new(), Team::preset("pair").unwrap());
        for _ in 0..25 {
            bridge.queue(11, "event", None);
        }
        assert_eq!(bridge.queues[&11].len(), 20);
        assert_eq!(bridge.dropped[&11], 5);
        bridge.queue(11, "permission", Some(1));
        assert_eq!(bridge.queues[&11].len(), 20);
        assert_eq!(bridge.dropped[&11], 6);
        assert!(bridge.queues[&11].iter().any(|item| item.key == Some(1)));
        bridge.queue(99, "unauthorized", None);
        assert!(!bridge.queues.contains_key(&99));
    }

    #[test]
    fn mute_suppresses_ordinary_events_but_not_guard() {
        let config = Config::parse("secret".into(), "11", "http://localhost".into()).unwrap();
        let mut bridge = Bridge::new(config, Agents::new(), Team::preset("pair").unwrap());
        bridge.muted.insert(11);
        bridge.broadcast("ordinary", None);
        assert!(!bridge.queues.contains_key(&11));
        let make = |event| Envelope {
            session: "s".into(),
            agent: AgentId::from("claude"),
            seq: 1,
            ts_ms: 1,
            event,
        };
        bridge.handle_event(make(Event::PermissionRequest {
            id: "p".into(),
            tool: "shell".into(),
            input: json!({"command":"rm -rf /"}),
            guard: Some(agentsflow_events::GuardNote {
                rule: "rm-recursive".into(),
                reason: "danger".into(),
            }),
        }));
        bridge.handle_event(make(Event::PermissionResolved {
            id: "p".into(),
            allow: false,
            blocked_by_guard: true,
        }));
        assert!(bridge.queues[&11][0].text.contains("guard"));
        assert!(bridge.queues[&11][0].critical);
    }

    #[tokio::test]
    async fn navigation_requests_and_full_command() {
        use axum::body::Bytes;
        let calls = Arc::new(Mutex::new(Vec::<(String, Vec<u8>)>::new()));
        let app = Router::new()
            .route(
                "/{path}/{method}",
                post(
                    |Path((path, method)): Path<(String, String)>,
                     State(calls): State<RawRequestLog>,
                     body: Bytes| async move {
                        calls
                            .lock()
                            .unwrap()
                            .push((format!("{path}/{method}"), body.to_vec()));
                        Json(json!({"ok":true,"result":{"message_id":42}}))
                    },
                ),
            )
            .with_state(calls.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config = Config::parse("secret".into(), "11", format!("http://{address}")).unwrap();
        let mut bridge = Bridge::new(config, Agents::new(), Team::preset("pair").unwrap());
        let msg = |text| json!({"message":{"from":{"id":11},"chat":{"id":11,"type":"private"},"text":text}});
        let cb = |data: String, user| json!({"callback_query":{"id":"cb","from":{"id":user},"data":data,"message":{"message_id":42,"chat":{"id":11,"type":"private"}}}});
        bridge.update(&msg("/requests")).await;
        assert!(
            String::from_utf8_lossy(&calls.lock().unwrap().last().unwrap().1)
                .contains("Ничего не ждёт")
        );
        bridge.update(&msg("/team")).await;
        let key = bridge.screens[&11].key;
        let before = calls.lock().unwrap().len();
        bridge.update(&cb(format!("ui:agent:{key}:0"), 11)).await;
        assert!(
            calls.lock().unwrap()[before..]
                .iter()
                .any(|(path, _)| path.ends_with("/editMessageText"))
        );
        let key = bridge.screens[&11].key;
        bridge.update(&cb(format!("ui:team:{key}"), 11)).await;
        let before = calls.lock().unwrap().len();
        bridge.update(&cb(format!("ui:agent:{key}:0"), 99)).await;
        assert_eq!(calls.lock().unwrap().len(), before);
        bridge.update(&cb(format!("ui:agent:{key}:0"), 11)).await;
        assert!(
            calls.lock().unwrap()[before..]
                .iter()
                .any(|(path, body)| path.ends_with("/answerCallbackQuery")
                    && String::from_utf8_lossy(body).contains("устарел"))
        );
        let short = format!("{} <end>", "a".repeat(650));
        bridge.show_full_command(11, &short).await;
        assert!(
            bridge.queues[&11]
                .back()
                .unwrap()
                .text
                .contains("&lt;end&gt;</pre>")
        );
        bridge.show_full_command(11, &"x".repeat(4000)).await;
        assert!(calls.lock().unwrap().iter().any(|(path, body)| {
            path == "botsecret/sendDocument"
                && body
                    .windows(4000)
                    .any(|chunk| chunk == "x".repeat(4000).as_bytes())
        }));
        server.abort();
    }

    #[tokio::test]
    async fn requests_busy_prompt_and_interrupt_resolution() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        tokio::task::LocalSet::new().run_until(async {
            let calls = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
            let app = Router::new().route("/{path}/{method}", post(|Path((path, method)): Path<(String,String)>, State(calls): State<RequestLog>, Json(body): Json<Value>| async move {
                calls.lock().unwrap().push((format!("{path}/{method}"), body));
                Json(json!({"ok":true,"result":{"message_id":42}}))
            })).with_state(calls.clone());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let hub = Hub::new();
            let (_, mut rx) = hub.subscribe();
            let interrupts = Arc::new(AtomicUsize::new(0));
            let (actor, task) = crate::hub::spawn(hub.clone(), AgentId::from("claude"), false, {
                let interrupts = interrupts.clone(); move || { let interrupts = interrupts.clone(); async move { Ok(crate::testing::Silent::new(1, true).probes(Arc::default(), interrupts)) } }
            });
            let config = Config::parse("secret".into(), "11", format!("http://{address}")).unwrap();
            let mut bridge = Bridge::with_hub(config, Agents::from([(AgentId::from("claude"), actor.clone())]), Team::preset("pair").unwrap(), hub);
            let msg = |text| json!({"message":{"from":{"id":11},"chat":{"id":11,"type":"private"},"text":text}});
            let cb = |data: String| json!({"callback_query":{"id":"cb","from":{"id":11},"data":data,"message":{"message_id":42,"chat":{"id":11,"type":"private"}}}});
            actor.prompt("first".into()).await.unwrap();
            loop { let e = rx.recv().await.unwrap(); if matches!(e.event, Event::PermissionRequest { .. }) { bridge.handle_event(e); break; } }
            bridge.flush().await;
            bridge.update(&msg("/requests")).await;
            let key = bridge.screens[&11].key;
            assert!(calls.lock().unwrap().iter().any(|(_, value)| value["reply_markup"]["inline_keyboard"].to_string().contains("Показать")));
            bridge.update(&cb(format!("ui:request:{key}:1"))).await;
            bridge.last_sent.clear();
            bridge.flush().await;
            assert_eq!(bridge.pending[&1].messages[&11].len(), 2);
            bridge.update(&msg("/ask claude second")).await;
            let draft = bridge.drafts[&11].key;
            bridge.update(&cb(format!("draft:cancel:{draft}"))).await;
            assert!(actor.state().busy);
            assert_eq!(interrupts.load(Ordering::SeqCst), 0);
            bridge.update(&msg("/ask claude second")).await;
            let draft = bridge.drafts[&11].key;
            bridge.update(&cb(format!("draft:stop:{draft}"))).await;
            assert_eq!(interrupts.load(Ordering::SeqCst), 1);
            let resolved = loop { let e = rx.recv().await.unwrap(); if matches!(e.event, Event::PermissionResolved { .. }) { break e; } };
            let edits = bridge.handle_event(resolved);
            assert_eq!(edits.len(), 2);
            assert!(edits.iter().all(|(_, _, text)| text.contains("Ход остановлен")));
            actor.shutdown().await;
            task.await.unwrap();
            server.abort();
        }).await;
    }

    #[tokio::test]
    async fn dangerous_permission_needs_confirmation() {
        tokio::task::LocalSet::new().run_until(async {
            let app = Router::new().route("/{path}/{method}", post(|| async { Json(json!({"ok":true,"result":{"message_id":42}})) }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let hub = Hub::new();
            let (_, mut rx) = hub.subscribe();
            let answers = Arc::new(Mutex::new(Vec::new()));
            let (actor, task) = crate::hub::spawn(hub.clone(), AgentId::from("claude"), false, {
                let answers = answers.clone(); move || { let answers = answers.clone(); async move { Ok(crate::testing::Silent::new(1, true).probes(answers, Arc::default())) } }
            });
            let config = Config::parse("secret".into(), "11", format!("http://{address}")).unwrap();
            let mut bridge = Bridge::new(config, Agents::from([(AgentId::from("claude"), actor.clone())]), Team::preset("pair").unwrap());
            actor.prompt("work".into()).await.unwrap();
            let mut event = loop { let e = rx.recv().await.unwrap(); if matches!(e.event, Event::PermissionRequest { .. }) { break e; } };
            if let Event::PermissionRequest { guard, input, .. } = &mut event.event { *guard = Some(agentsflow_events::GuardNote { rule: "test".into(), reason: "danger".into() }); *input = json!({"command":"rm -rf /"}); }
            bridge.handle_event(event);
            bridge.flush().await;
            let callback = |data| json!({"callback_query":{"id":"cb","from":{"id":11},"data":data,"message":{"chat":{"id":11,"type":"private"}}}});
            bridge.update(&callback("a1")).await;
            bridge.update(&callback("c1")).await;
            assert!(answers.lock().unwrap().is_empty());
            bridge.update(&callback("a1")).await;
            assert_eq!(*answers.lock().unwrap(), [true]);
            actor.interrupt().await.unwrap();
            actor.shutdown().await;
            task.await.unwrap();
            server.abort();
        }).await;
    }

    #[tokio::test]
    async fn error_card_has_restart() {
        tokio::task::LocalSet::new().run_until(async {
            let app = Router::new().route("/{path}/{method}", post(|| async { Json(json!({"ok":true,"result":{"message_id":42}})) }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let hub = Hub::new();
            let (actor, task) = crate::hub::spawn(hub.clone(), AgentId::from("claude"), false, || async { Err::<FakeAgent, _>(anyhow::anyhow!("failed")) });
            actor.prompt("x".into()).await.unwrap();
            while actor.state().busy { tokio::task::yield_now().await; }
            let config = Config::parse("secret".into(), "11", format!("http://{address}")).unwrap();
            let mut bridge = Bridge::with_hub(config, Agents::from([(AgentId::from("claude"), actor.clone())]), Team::preset("pair").unwrap(), hub);
            let (text, buttons) = bridge.screen_content(Some(&AgentId::from("claude")), 1);
            assert!(text.contains("ошибка: failed"));
            assert!(buttons.to_string().contains("ui:restart:1"));
            bridge.open_team(11, Some(AgentId::from("claude")), None).await;
            let key = bridge.screens[&11].key;
            bridge.update(&json!({"callback_query":{"id":"cb","from":{"id":11},"data":format!("ui:restart:{key}"),"message":{"message_id":42,"chat":{"id":11,"type":"private"}}}})).await;
            assert!(actor.state().last_error.is_none());
            actor.shutdown().await;
            task.await.unwrap();
            server.abort();
        }).await;
    }

    #[tokio::test]
    async fn prompt_requires_bypass_confirmation_and_honors_switch() {
        tokio::task::LocalSet::new().run_until(async {
            let app = Router::new().route("/{path}/{method}", post(|| async { Json(json!({"ok":true,"result":{"message_id":42}})) }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let hub = Hub::new();
            let (actor, task) = crate::hub::spawn(hub.clone(), AgentId::from("claude"), false, || async { Ok(crate::testing::Silent::new(1, false)) });
            let config = Config::parse("secret".into(), "11", format!("http://{address}")).unwrap();
            let mut team = Team::preset("pair").unwrap();
            team.members[0].mode = Some(crate::team::AccessMode::Bypass);
            let mut bridge = Bridge::with_hub(config, Agents::from([(AgentId::from("claude"), actor.clone())]), team, hub);
            let ask = json!({"message":{"from":{"id":11},"chat":{"id":11,"type":"private"},"text":"/ask claude hello"}});
            bridge.config.prompts = false;
            bridge.update(&ask).await;
            assert!(!actor.state().busy);
            bridge.config.prompts = true;
            bridge.update(&ask).await;
            assert!(!actor.state().busy);
            let key = bridge.drafts[&11].key;
            bridge.update(&json!({"callback_query":{"id":"cb","from":{"id":11},"data":format!("draft:confirm:{key}"),"message":{"chat":{"id":11,"type":"private"}}}})).await;
            assert!(actor.state().busy);
            assert!(bridge.bypass_confirmed.contains(&AgentId::from("claude")));
            actor.interrupt().await.unwrap();
            actor.shutdown().await;
            task.await.unwrap();
            server.abort();
        }).await;
    }

    #[tokio::test]
    async fn draft_expires_and_menu_cancels_it() {
        let config = Config::parse("secret".into(), "11", "http://localhost".into()).unwrap();
        let mut bridge = Bridge::new(config, Agents::new(), Team::preset("pair").unwrap());
        bridge.drafts.insert(
            11,
            Draft {
                agent: AgentId::from("claude"),
                text: None,
                expires: tokio::time::Instant::now() - Duration::from_secs(1),
                key: 1,
                message: None,
            },
        );
        bridge.update(&json!({"message":{"from":{"id":11},"chat":{"id":11,"type":"private"},"text":"hello"}})).await;
        assert!(!bridge.drafts.contains_key(&11));
        assert!(bridge.queues[&11].back().unwrap().text.contains("истекло"));
        bridge.drafts.insert(
            11,
            Draft {
                agent: AgentId::from("claude"),
                text: None,
                expires: tokio::time::Instant::now() + Duration::from_secs(60),
                key: 2,
                message: None,
            },
        );
        bridge.update(&json!({"message":{"from":{"id":11},"chat":{"id":11,"type":"private"},"text":"/board"}})).await;
        assert!(!bridge.drafts.contains_key(&11));
    }

    #[tokio::test]
    async fn sends_only_to_requested_user_on_fake_api() {
        let received = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let app = Router::new().route("/{path}/{method}", post(|Path((path, method)): Path<(String, String)>, State(received): State<RequestLog>, Json(body): Json<Value>| async move {
            received.lock().unwrap().push((format!("{path}/{method}"), body));
            Json(json!({"ok":true,"result":{"message_id":1,"date":1,"chat":{"id":1,"type":"private"}}}))
        })).with_state(received.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config =
            Config::parse("test-secret".into(), "1,2", format!("http://{address}")).unwrap();
        let text = message_text("hello <world>", &config.token, 3500);
        send(&config.bot(), config.users[0], &text).await.unwrap();
        let requests = received.lock().unwrap();
        assert_eq!(requests[0].0, "bottest-secret/sendMessage");
        assert_eq!(requests[0].1["chat_id"], 1);
        assert_eq!(requests[0].1["text"], "hello &lt;world&gt;");
        assert!(!requests[0].1.to_string().contains("test-secret"));
        drop(requests);
        server.abort();
    }

    /// A Bot-API-shaped request: through a proxy it reaches the proxy and
    /// not the API address; with a dead proxy it fails and still does not go
    /// to the API address directly.
    #[tokio::test]
    async fn bot_requests_use_the_proxy_and_never_fall_back_to_direct() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let api = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api_address = api.local_addr().unwrap();
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_address = proxy.local_addr().unwrap();
        let seen = tokio::spawn(async move {
            let (mut socket, _) = proxy.accept().await.unwrap();
            let mut bytes = [0; 4096];
            let len = socket.read(&mut bytes).await.unwrap();
            let body = r#"{"ok":true,"result":{"username":"proxied_bot"}}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&bytes[..len]).into_owned()
        });
        let mut config =
            Config::parse("secret".into(), "11", format!("http://{api_address}")).unwrap();
        config
            .set_proxy(Some(&format!("http://u:hunter2@{proxy_address}")))
            .unwrap();
        let answer: Value = config
            .bot()
            .request::<Value, Value>("getMe", None)
            .await
            .unwrap();
        assert_eq!(answer["result"]["username"], "proxied_bot");
        let request = seen.await.unwrap();
        assert!(
            request.starts_with(&format!("POST http://{api_address}/botsecret/getMe ")),
            "{request}"
        );
        // The proxy login travels to the proxy, not to the API.
        assert!(
            request
                .to_ascii_lowercase()
                .contains("proxy-authorization: basic ")
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(100), api.accept())
                .await
                .is_err()
        );
        // Now the proxy is gone.
        let gone = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gone_address = gone.local_addr().unwrap();
        drop(gone);
        config
            .set_proxy(Some(&format!("http://u:hunter2@{gone_address}")))
            .unwrap();
        let failed: Result<Value, _> = config.bot().request::<Value, Value>("getMe", None).await;
        let error = failed.unwrap_err();
        assert!(!matches!(error, frankenstein::Error::Api(_)), "{error}");
        assert!(
            tokio::time::timeout(Duration::from_millis(200), api.accept())
                .await
                .is_err(),
            "the request must not go to the API directly"
        );
        // And the message for the log names the proxy without its password.
        let note =
            crate::proxy::describe_error(&error, &format!("http://u:hunter2@{gone_address}"));
        assert!(!note.contains("hunter2"), "{note}");
    }

    #[test]
    fn status_screen_names_the_proxy_without_its_password() {
        let none = crate::proxy::Settings::default();
        assert_eq!(proxy_line(Lang::Ru, &none, "t"), None);
        let on =
            crate::proxy::Settings::with_url(Some("socks5h://u:hunter2@127.0.0.1:9050")).unwrap();
        let ru = proxy_line(Lang::Ru, &on, "t").unwrap();
        let en = proxy_line(Lang::En, &on, "t").unwrap();
        assert!(
            ru.starts_with("🌐 Прокси: socks5h://***:***@127.0.0.1:9050"),
            "{ru}"
        );
        assert!(
            en.starts_with("🌐 Proxy: socks5h://***:***@127.0.0.1:9050"),
            "{en}"
        );
        assert!(!ru.contains("hunter2") && !en.contains("hunter2"));
    }
    #[tokio::test]
    async fn permission_callbacks_and_unauthorized_updates() {
        tokio::task::LocalSet::new().run_until(async {
            let received = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
            let app = Router::new().route("/{path}/{method}", post(|Path((path, method)): Path<(String,String)>, State(received): State<RequestLog>, Json(body): Json<Value>| async move {
                received.lock().unwrap().push((format!("{path}/{method}"), body));
                Json(json!({"ok":true,"result":{"message_id":42}}))
            })).with_state(received.clone());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let hub = Hub::new();
            let (_, mut rx) = hub.subscribe();
            let answers = Arc::new(Mutex::new(Vec::new()));
            let (actor, task) = crate::hub::spawn(hub.clone(), AgentId::from("claude"), false, {
                let answers = answers.clone(); move || { let answers = answers.clone(); async move { Ok(FakeAgent { request: true, answers }) } }
            });
            let config = Config::parse("test-secret".into(), "11,22", format!("http://{address}")).unwrap();
            let agents = Agents::from([(AgentId::from("claude"), actor.clone())]);
            let mut bridge = Bridge::with_hub(config, agents, Team::preset("pair").unwrap(), hub.clone());
            actor.prompt("task".into()).await.unwrap();
            loop { let event = rx.recv().await.unwrap(); if matches!(event.event, Event::PermissionRequest { .. }) { bridge.handle_event(event); break; } }
            bridge.flush().await;
            {
                let requests = received.lock().unwrap();
                let sent: Vec<_> = requests.iter().filter(|(path, _)| path.ends_with("/sendMessage")).collect();
                assert_eq!(sent.len(), 2);
                assert!(sent.iter().all(|(path, body)| path.starts_with("bottest-secret/") && body["reply_markup"]["inline_keyboard"][0][0]["callback_data"] == "perm:a:1" && !body.to_string().contains("test-secret")));
            }
            bridge.update(&json!({"message":{"from":{"id":99},"chat":{"id":99,"type":"private"},"text":"/status"}})).await;
            bridge.update(&json!({"callback_query":{"id":"bad","from":{"id":99},"data":"a1","message":{"chat":{"id":99,"type":"private"}}}})).await;
            assert!(answers.lock().unwrap().is_empty());
            bridge.update(&json!({"callback_query":{"id":"ok","from":{"id":11},"data":"a1","message":{"chat":{"id":11,"type":"private"}}}})).await;
            assert_eq!(*answers.lock().unwrap(), [true]);
            assert_eq!(received.lock().unwrap().iter().filter(|(path, _)| path.ends_with("/editMessageText")).count(), 2);
            assert_eq!(received.lock().unwrap().iter().filter(|(path, _)| path.ends_with("/sendMessage")).count(), 2);
            bridge.update(&json!({"message":{"from":{"id":11},"chat":{"id":11,"type":"private"},"text":"/status"}})).await;
            assert!(received.lock().unwrap().iter().any(|(_, body)| body["text"].as_str().is_some_and(|text| text.contains("claude"))));
            bridge.update(&json!({"message":{"from":{"id":11},"chat":{"id":11,"type":"private"},"text":"/stop unknown"}})).await;
            assert_eq!(bridge.queues[&11].back().unwrap().text, "нет такого агента");
            bridge.queues.clear();
            bridge.last_sent.clear();
            let (other, other_task) = crate::hub::spawn(hub.clone(), AgentId::from("codex"), false, || async { Ok(FakeAgent { request: true, answers: Arc::default() }) });
            bridge.agents.insert(AgentId::from("codex"), other.clone());
            other.prompt("task".into()).await.unwrap();
            loop { let event = rx.recv().await.unwrap(); if event.agent == AgentId::from("codex") && matches!(event.event, Event::PermissionRequest { .. }) { bridge.handle_event(event); break; } }
            bridge.flush().await;
            other.respond("p".into(), false).await.unwrap();
            let edits = loop { let event = rx.recv().await.unwrap(); if event.agent == AgentId::from("codex") && matches!(event.event, Event::PermissionResolved { .. }) { break bridge.handle_event(event); } };
            assert!(!bridge.pending.contains_key(&2));
            assert!(edits[0].2.contains("Отклонено на странице"));
            bridge.edit(edits).await;
            other.shutdown().await;
            other_task.await.unwrap();
            actor.shutdown().await;
            task.await.unwrap();
            server.abort();
        }).await;
    }

    #[tokio::test]
    async fn retries_messages_and_formats_guard_mail_and_commands() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let attempts = Arc::new(AtomicUsize::new(0));
        let captured = Arc::new(Mutex::new(Vec::<Value>::new()));
        let app = Router::new()
            .route(
                "/{path}/{method}",
                post(
                    |Path((path, _method)): Path<(String, String)>,
                     State((attempts, captured)): State<AttemptLog>,
                     Json(body): Json<Value>| async move {
                        assert_eq!(path, "bottest-secret");
                        captured.lock().unwrap().push(body);
                        if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                            (
                                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                                Json(json!({"ok":false,"error_code":500,"description":"failed"})),
                            )
                        } else {
                            (
                                axum::http::StatusCode::OK,
                                Json(json!({"ok":true,"result":{"message_id":42}})),
                            )
                        }
                    },
                ),
            )
            .with_state((attempts.clone(), captured.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config =
            Config::parse("test-secret".into(), "11", format!("http://{address}")).unwrap();
        let mut bridge = Bridge::new(config, Agents::new(), Team::preset("pair").unwrap());
        let make = |event| Envelope {
            session: "s".into(),
            agent: AgentId::from("claude"),
            seq: 1,
            ts_ms: 1,
            event,
        };
        bridge.handle_event(make(Event::PermissionRequest {
            id: "p".into(),
            tool: "shell".into(),
            input: json!({"command":"rm -rf /"}),
            guard: Some(agentsflow_events::GuardNote {
                rule: "rm-recursive".into(),
                reason: "bad".into(),
            }),
        }));
        bridge.handle_event(make(Event::PermissionResolved {
            id: "p".into(),
            allow: false,
            blocked_by_guard: true,
        }));
        bridge.flush().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert_eq!(bridge.queues[&11].len(), 1);
        bridge.retry_at.clear();
        bridge.flush().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert!(
            captured.lock().unwrap()[1]["text"]
                .as_str()
                .unwrap()
                .contains("guard")
        );
        bridge.handle_event(make(Event::Mail {
            id: "i".into(),
            thread: "t".into(),
            from: AgentId::from("claude"),
            to: AgentId::orchestrator(),
            subject: "hello".into(),
            body: "secret test-secret".into(),
        }));
        bridge.last_sent.clear();
        bridge.flush().await;
        assert!(
            captured.lock().unwrap()[2]["text"]
                .as_str()
                .unwrap()
                .contains("[redacted]")
        );
        bridge.update(&json!({"message":{"from":{"id":11},"chat":{"id":11,"type":"private"},"text":"/status"}})).await;
        assert!(captured.lock().unwrap().iter().any(|body| {
            body["text"]
                .as_str()
                .is_some_and(|text| text.contains("claude"))
        }));
        bridge.update(&json!({"message":{"from":{"id":11},"chat":{"id":11,"type":"private"},"text":"/stop missing"}})).await;
        assert!(
            bridge.queues[&11]
                .back()
                .unwrap()
                .text
                .contains("нет такого агента")
        );
        assert!(
            captured
                .lock()
                .unwrap()
                .iter()
                .all(|body| !body.to_string().contains("test-secret"))
        );
        server.abort();
    }

    #[tokio::test]
    async fn stop_command_interrupts_fake_actor() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        tokio::task::LocalSet::new().run_until(async {
            let hub = Hub::new();
            let count = Arc::new(AtomicUsize::new(0));
            let (actor, task) = crate::hub::spawn(hub, AgentId::from("claude"), false, {
                let count = count.clone();
                move || { let count = count.clone(); async move { Ok(crate::testing::Silent::new(1, false).probes(Arc::default(), count)) } }
            });
            let config = Config::parse("test-secret".into(), "11", "http://127.0.0.1:1".into()).unwrap();
            let mut bridge = Bridge::new(config, Agents::from([(AgentId::from("claude"), actor.clone())]), Team::preset("pair").unwrap());
            actor.prompt("start".into()).await.unwrap();
            bridge.update(&json!({"message":{"from":{"id":11},"chat":{"id":11,"type":"private"},"text":"/stop claude"}})).await;
            assert_eq!(bridge.queues[&11].back().unwrap().text, "остановлено");
            assert_eq!(count.load(Ordering::SeqCst), 1);
            tokio::time::timeout(Duration::from_secs(2), async { while actor.state().busy { tokio::task::yield_now().await; } }).await.unwrap();
            bridge.update(&json!({"message":{"from":{"id":11},"chat":{"id":11,"type":"private"},"text":"/stop claude"}})).await;
            assert_eq!(bridge.queues[&11].back().unwrap().text, "не занят");
            actor.shutdown().await;
            task.await.unwrap();
        }).await;
    }

    type PollLog = (Arc<std::sync::atomic::AtomicUsize>, Arc<Mutex<Vec<i64>>>);

    #[tokio::test]
    async fn poll_retries_get_me_and_receives_updates() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let attempts = Arc::new(AtomicUsize::new(0));
        let offsets = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new().route("/{path}/{method}", post(|Path((path, method)): Path<(String, String)>, State((attempts, offsets)): State<PollLog>, body: axum::body::Bytes| async move {
            assert_eq!(path, "bottest-secret");
            if method == "getMe" && attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                (axum::http::StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"ok":false,"error_code":500,"description":"failed"})))
            } else if method == "getMe" {
                (axum::http::StatusCode::OK, Json(json!({"ok":true,"result":{"username":"test_bot"}})))
            } else {
                if method == "getUpdates" {
                    let body: Value = serde_json::from_slice(&body).unwrap();
                    offsets.lock().unwrap().push(body["offset"].as_i64().unwrap());
                }
                (axum::http::StatusCode::OK, Json(json!({"ok":true,"result":[{"update_id":1,"message":{"from":{"id":11},"chat":{"id":11,"type":"private"},"text":"/help"}}]})))
            }
        })).with_state((attempts.clone(), offsets.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config =
            Config::parse("test-secret".into(), "11", format!("http://{address}")).unwrap();
        let (tx, mut rx) = mpsc::channel(1);
        let (stop, shutdown) = watch::channel(false);
        let task = tokio::spawn(poll(config, tx, shutdown));
        let (update, ack) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(update["message"]["from"]["id"], 11);
        ack.send(false).unwrap();
        let (repeated, ack) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(repeated["update_id"], update["update_id"]);
        assert_eq!(*offsets.lock().unwrap(), vec![0, 0]);
        ack.send(true).unwrap();
        assert!(attempts.load(Ordering::SeqCst) >= 2);
        stop.send(true).unwrap();
        task.await.unwrap();
        server.abort();
    }

    #[test]
    fn department_tasks_notify_questions_proposals_and_owner_reviews() {
        use agentsflow_events::{Question, Risk, TaskSnapshot, WorkInfo, WorkState};
        let config =
            Config::parse("test-secret".into(), "11", "http://127.0.0.1:1".into()).unwrap();
        let mut bridge = Bridge::new(config, Agents::new(), Team::preset("pair").unwrap());
        let task = |state: WorkState, work: WorkInfo| TaskSnapshot {
            id: "t1".into(),
            title: "Отчёт".into(),
            description: String::new(),
            status: state.status(),
            assignee: None,
            progress: 0,
            labels: Vec::new(),
            note: String::new(),
            thread: None,
            created_ms: 1,
            updated_ms: 1,
            work: Some(WorkInfo { state, ..work }),
        };
        let send = |bridge: &mut Bridge, snapshot: TaskSnapshot| {
            bridge.handle_event(Envelope {
                session: "s".into(),
                agent: AgentId::orchestrator(),
                seq: 1,
                ts_ms: 1,
                event: Event::Task {
                    task: Box::new(snapshot),
                },
            });
            bridge
                .queues
                .get_mut(&11)
                .and_then(VecDeque::pop_back)
                .map(|item| (item.text, item.buttons.unwrap_or_default().to_string()))
        };
        let asking = WorkInfo {
            department: "general".into(),
            risk: Risk::Internal,
            questions: vec![Question {
                text: "За какой месяц?".into(),
                answer: None,
                from: "оркестратор".into(),
            }],
            ..Default::default()
        };
        let (text, buttons) = send(&mut bridge, task(WorkState::Waiting, asking.clone())).unwrap();
        assert!(text.contains("За какой месяц?"));
        assert!(buttons.contains("s:ta:t1:ans"));
        // Same state again: nothing new.
        assert!(send(&mut bridge, task(WorkState::Waiting, asking.clone())).is_none());
        // Internal result: the orchestrator accepts it, the owner is not bothered.
        assert!(send(&mut bridge, task(WorkState::Review, asking.clone())).is_none());
        let escalated = WorkInfo {
            owner_review: true,
            ..asking.clone()
        };
        let (text, buttons) = send(&mut bridge, task(WorkState::Review, escalated)).unwrap();
        assert!(text.contains("готово"));
        assert!(buttons.contains("s:ta:t1:acc"));
        let proposing = WorkInfo {
            questions: Vec::new(),
            proposal: Some(agentsflow_events::DepartmentProposal {
                id: "hr".into(),
                title: "Кадры".into(),
                description: "Найм".into(),
                rules: String::new(),
                default_risk: Risk::Internal,
            }),
            ..asking
        };
        let (text, buttons) = send(&mut bridge, task(WorkState::Waiting, proposing)).unwrap();
        assert!(text.contains("Кадры"));
        assert!(buttons.contains("s:ta:t1:pc") && buttons.contains("s:ta:t1:pg"));
    }

    #[test]
    fn silent_runs_and_comment_drafts_get_cards_with_buttons() {
        use agentsflow_events::{EventRef, Risk, TaskSnapshot, WorkInfo, WorkState};
        let config =
            Config::parse("test-secret".into(), "11", "http://127.0.0.1:1".into()).unwrap();
        let mut bridge = Bridge::new(config, Agents::new(), Team::preset("pair").unwrap());
        let task = |work: WorkInfo| TaskSnapshot {
            id: "t1".into(),
            title: "Починить сборку".into(),
            description: String::new(),
            status: work.state.status(),
            assignee: None,
            progress: 0,
            labels: Vec::new(),
            note: String::new(),
            thread: None,
            created_ms: 1,
            updated_ms: 1,
            work: Some(work),
        };
        let send = |bridge: &mut Bridge, snapshot: TaskSnapshot| {
            bridge.handle_event(Envelope {
                session: "s".into(),
                agent: AgentId::orchestrator(),
                seq: 1,
                ts_ms: 1,
                event: Event::Task {
                    task: Box::new(snapshot),
                },
            });
            bridge
                .queues
                .get_mut(&11)
                .and_then(VecDeque::pop_back)
                .map(|item| (item.text, item.buttons.unwrap_or_default().to_string()))
        };
        let running = WorkInfo {
            department: "dev".into(),
            risk: Risk::Internal,
            state: WorkState::Running,
            ..Default::default()
        };
        assert!(
            send(&mut bridge, task(running.clone())).is_none(),
            "a working run is quiet"
        );
        let silent = WorkInfo {
            silent_since_ms: Some(5),
            ..running.clone()
        };
        let (text, buttons) = send(&mut bridge, task(silent.clone())).unwrap();
        assert!(text.contains("молчит"), "{text}");
        for action in ["sw", "sr", "ss"] {
            assert!(buttons.contains(&format!("s:ta:t1:{action}")), "{buttons}");
        }
        assert!(send(&mut bridge, task(silent)).is_none(), "asked once");
        assert!(
            send(&mut bridge, task(running.clone())).is_none(),
            "it spoke again: nothing to say"
        );
        // A run a restart of the server cut off waits with the same choices.
        let held = WorkInfo {
            silent_since_ms: Some(6),
            interrupted_step: Some("review".into()),
            ..running.clone()
        };
        let (text, buttons) = send(&mut bridge, task(held)).unwrap();
        assert!(
            text.contains("прерван перезапуском сервера на шаге review"),
            "{text}"
        );
        assert!(buttons.contains("s:ta:t1:sr"), "{buttons}");
        assert!(send(&mut bridge, task(running.clone())).is_none());
        let drafted = WorkInfo {
            state: WorkState::Review,
            comment_draft: Some("Итог: готово".into()),
            event: Some(EventRef {
                kind: "issue".into(),
                repo: "o/r".into(),
                key: "k".into(),
                number: Some(7),
                is_pr: false,
                url: "https://github.com/o/r/issues/7".into(),
            }),
            ..running
        };
        let (text, buttons) = send(&mut bridge, task(drafted.clone())).unwrap();
        assert!(text.contains("опубликовать комментарий"), "{text}");
        assert!(text.contains("Итог: готово") && text.contains("issues/7"));
        assert!(buttons.contains("s:ta:t1:cp") && buttons.contains("s:ta:t1:cd"));
        assert!(
            send(&mut bridge, task(drafted.clone())).is_none(),
            "asked once"
        );
        // Answered, then a new draft would be asked about again.
        send(
            &mut bridge,
            task(WorkInfo {
                comment_draft: None,
                ..drafted.clone()
            }),
        );
        assert!(send(&mut bridge, task(drafted)).is_some());
    }

    #[tokio::test]
    async fn a_delivered_notice_is_not_repeated_after_a_restart() {
        let app = axum::Router::new()
            .fallback(|| async { axum::Json(json!({"ok":true,"result":{"message_id":1}})) });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config = Config::parse("secret".into(), "11", format!("http://{address}")).unwrap();
        let dir = std::env::temp_dir().join(format!("notices-{}", uuid::Uuid::new_v4().simple()));
        let hub = Hub::new();
        hub.send_mail(
            AgentId::from(crate::runs::NOTICE_FROM),
            AgentId::orchestrator(),
            "Ждут вас".into(),
            "b".into(),
            None,
        )
        .unwrap();
        // One start of the bridge: what it queues from the history it finds.
        let start = || {
            let mut bridge = Bridge::with_hub(
                config.clone(),
                Agents::new(),
                Team::preset("pair").unwrap(),
                hub.clone(),
            );
            bridge.sent_notices = SavedIds::open(Some(dir.join("notices.json")));
            for event in hub.subscribe().0 {
                if replays_at_start(&event.event) {
                    bridge.handle_event(event);
                }
            }
            bridge
        };
        let queued = |bridge: &Bridge| bridge.queues.get(&11).map_or(0, VecDeque::len);
        assert_eq!(queued(&start()), 1);
        let mut bridge = start();
        assert_eq!(queued(&bridge), 1, "never delivered, so still owed");
        bridge.flush().await;
        assert_eq!(queued(&start()), 0);
        server.abort();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn notices_written_before_the_bridge_started_are_replayed() {
        let mail = |from: &str, to: AgentId| Event::Mail {
            id: "1".into(),
            thread: "t".into(),
            from: AgentId::from(from),
            to,
            subject: "Перезапуск оборвал запуск".into(),
            body: "b".into(),
        };
        assert!(replays_at_start(&mail(
            crate::runs::NOTICE_FROM,
            AgentId::orchestrator()
        )));
        // An agent's letter or a letter to someone else is not replayed.
        assert!(!replays_at_start(&mail("claude", AgentId::orchestrator())));
        assert!(!replays_at_start(&mail(
            crate::runs::NOTICE_FROM,
            AgentId::from("claude")
        )));
        assert!(!replays_at_start(&Event::Done {
            reason: "end_turn".into()
        }));
    }
}
