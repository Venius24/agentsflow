//! Экраны Telegram-пульта: доска, почта, workflow, статистика, история, экспорт.
//! Кнопки здесь без состояния: все данные в `callback_data` вида `s:<экран>:<аргументы>`.

use super::*;
use crate::hub::{MailError, MailMsg, TaskError, TaskPatch};
use agentsflow_events::{TaskSnapshot, TaskStatus};

pub(super) fn help_text(lang: Lang) -> String {
    i18n::render(
        lang,
        "Здесь можно следить за командой и управлять ею, как на странице.\n👥 Команда /team - агенты, /agent <имя> - один агент, /ask <имя> <текст> - задание, /stop <имя>.\n🔐 Запросы /requests - решения о разрешениях и опасных командах.\n📋 Доска /board, /task <название> | <описание> - задачи.\n✉ Почта /mail, /mail <агент> <тема> | <текст>.\n⚙ Запуск workflow /run, 📊 /stats, 📜 /log <имя> [n], ⬇ /export md|jsonl.\n🏢 Режим отделов: пишите задачи обычным текстом, их разберёт оркестратор. Файлы присылайте с подписью или следующим сообщением, до 20 МБ. 📂 /files — результаты и файлы задач. /rules — правила отделов, /spend — расходы, /mentor — наставник (сильная модель ведёт и проверяет задачи), /schedules — расписания.\n/mute и /unmute - тишина, /more - все действия.\nЗапросы на разрешение придут сюда сами. Время в сообщениях: UTC.\nВерсия: {version}",
        &[("version", env!("CARGO_PKG_VERSION"))],
    )
}

const STATUSES: [TaskStatus; 6] = [
    TaskStatus::Backlog,
    TaskStatus::Todo,
    TaskStatus::InProgress,
    TaskStatus::Review,
    TaskStatus::Done,
    TaskStatus::Blocked,
];
const PAGE: usize = 8;
const MAIL_PAGE: usize = 6;

pub(super) fn status_label(status: &TaskStatus, lang: Lang) -> &'static str {
    match status {
        TaskStatus::Backlog => tr(lang, "Очередь"),
        TaskStatus::Todo => tr(lang, "К выполнению"),
        TaskStatus::InProgress => tr(lang, "В работе"),
        TaskStatus::Review => tr(lang, "На проверке"),
        TaskStatus::Done => tr(lang, "Готово"),
        TaskStatus::Blocked => tr(lang, "Застряла"),
        TaskStatus::Archived => tr(lang, "Архив"),
    }
}
pub(super) fn work_state_label(state: agentsflow_events::WorkState, lang: Lang) -> &'static str {
    use agentsflow_events::WorkState;
    match state {
        WorkState::Queued => tr(lang, "в очереди"),
        WorkState::Waiting => tr(lang, "ждёт вашего ответа"),
        WorkState::Running => tr(lang, "работает"),
        WorkState::Stuck => tr(lang, "застряла"),
        WorkState::Review => tr(lang, "ждёт приёмки"),
        WorkState::Done => tr(lang, "готово"),
        WorkState::Cancelled => tr(lang, "закрыта"),
    }
}
fn short_label(status: &TaskStatus, lang: Lang) -> &'static str {
    match status {
        TaskStatus::Review => tr(lang, "Проверка"),
        other => status_label(other, lang),
    }
}
pub(super) fn status_icon(status: &TaskStatus) -> &'static str {
    match status {
        TaskStatus::Backlog => "📥",
        TaskStatus::Todo => "📌",
        TaskStatus::InProgress => "⚙",
        TaskStatus::Review => "👀",
        TaskStatus::Done => "✅",
        TaskStatus::Blocked => "🧱",
        TaskStatus::Archived => "🗄",
    }
}
fn bar(progress: u8) -> String {
    let filled = usize::from(progress.min(100)) * 5 / 100;
    format!(
        "{}{} {}%",
        "▓".repeat(filled),
        "░".repeat(5 - filled),
        progress
    )
}
fn task_error_text(error: &TaskError, lang: Lang) -> String {
    match error {
        TaskError::NotFound => tr(lang, "Задача не найдена").into(),
        TaskError::Limit => tr(lang, "Слишком много задач на доске").into(),
        TaskError::Forbidden => tr(lang, "Эту задачу нельзя менять").into(),
        TaskError::MailDisabled => tr(lang, "Почта выключена").into(),
        TaskError::NoAssignee => tr(lang, "Нужен исполнитель").into(),
        TaskError::Mail(error) => mail_error_text(error, lang).into(),
        TaskError::Invalid(text) => match *text {
            "title must contain 1 to 200 characters" => {
                tr(lang, "Название: от 1 до 200 символов").into()
            }
            "description exceeds 8000 characters" => {
                tr(lang, "Описание длиннее 8000 символов").into()
            }
            _ => i18n::render(lang, "Не принято: {text}", &[("text", text)]),
        },
    }
}
fn mail_error_text(error: &MailError, lang: Lang) -> &'static str {
    match error {
        MailError::SameAgent => tr(lang, "Отправитель и получатель совпадают"),
        MailError::Subject => tr(lang, "Тема: от 1 до 200 символов"),
        MailError::Body => tr(lang, "Текст письма: от 1 символа, не более 64 КБ"),
        MailError::UnknownThread => tr(lang, "Такой переписки нет"),
        MailError::ThreadLimit => tr(lang, "В этой переписке исчерпан лимит писем"),
    }
}
fn button(text: &str, data: impl Into<String>) -> Value {
    json!({"text":text,"callback_data":data.into()})
}
fn event_line(event: &Event, lang: Lang) -> Option<String> {
    let clip = |text: &str, n: usize| text.chars().take(n).collect::<String>();
    Some(match event {
        Event::Message {
            role: Role::User,
            text,
            delta: false,
        } => i18n::render(lang, "💬 вы: {text}", &[("text", &clip(text, 140))]),
        Event::Message {
            role: Role::Assistant,
            text,
            delta: false,
        } => format!("🤖 {}", clip(text, 140)),
        Event::ToolCall { name, input, .. } => {
            let what = ["command", "file_path", "path", "pattern"]
                .iter()
                .find_map(|key| input.get(*key).and_then(Value::as_str))
                .unwrap_or("");
            format!("▶ {name}: {}", clip(what, 100))
        }
        Event::ToolResult {
            is_error: true,
            output,
            ..
        } => i18n::render(
            lang,
            "⚠ ошибка команды: {output}",
            &[("output", &clip(output, 100))],
        ),
        Event::Diff { path, .. } => i18n::render(
            lang,
            "✏ правка файла: {path}",
            &[("path", &clip(path, 100))],
        ),
        Event::PermissionRequest { tool, .. } => {
            i18n::render(lang, "🔐 запрос разрешения: {tool}", &[("tool", tool)])
        }
        Event::PermissionResolved { allow: true, .. } => tr(lang, "✅ разрешено").into(),
        Event::PermissionResolved { allow: false, .. } => tr(lang, "⛔ отклонено").into(),
        Event::Done { reason } if reason.starts_with("interrupted") => {
            tr(lang, "⏹ ход остановлен").into()
        }
        Event::Done { reason } if reason == "error" => tr(lang, "❌ ход закончился ошибкой").into(),
        Event::Done { .. } => tr(lang, "✔ ход закончен").into(),
        Event::Error { message } => format!("❌ {}", clip(message, 140)),
        _ => return None,
    })
}

pub(super) enum InputKind {
    NewTask,
    EditTitle(String),
    EditDescription(String),
    MailReply(String),
    MailNew(AgentId),
    WorkflowTask(usize),
    WorkflowConfirm(usize, String),
    Answer(String),
    ReturnNote(String),
}
pub(super) struct Input {
    pub kind: InputKind,
    pub expires: tokio::time::Instant,
    pub message: Option<i64>,
}

#[derive(Default)]
pub(super) struct WorkflowView {
    pub name: String,
    pub steps_started: usize,
    pub step: Option<String>,
    result: Option<WorkflowResult>,
}

enum WorkflowResult {
    Finished(String),
    Stopped(String),
    Failed(String, String),
}

struct Thread {
    id: String,
    subject: String,
    messages: Vec<MailMsg>,
}
impl Thread {
    fn last_seq(&self) -> u64 {
        self.messages.last().map_or(0, |m| m.seq)
    }
    fn participants(&self) -> Vec<AgentId> {
        let mut result: Vec<AgentId> = Vec::new();
        for message in &self.messages {
            for id in [&message.from, &message.to] {
                if !result.contains(id) {
                    result.push(id.clone());
                }
            }
        }
        result
    }
}

impl Bridge {
    fn safe(&self, text: &str, limit: usize) -> String {
        message_text(text, &self.config.token, limit)
    }
    pub(super) async fn show(
        &self,
        chat: i64,
        existing: Option<i64>,
        text: String,
        rows: Vec<Vec<Value>>,
    ) -> Option<i64> {
        let mut body = json!({"chat_id":chat,"text":text,"parse_mode":"HTML","reply_markup":{"inline_keyboard":rows}});
        let method = if let Some(message) = existing {
            body["message_id"] = json!(message);
            "editMessageText"
        } else {
            "sendMessage"
        };
        let result: Result<Value, _> = self.bot.request(method, Some(body)).await;
        existing.or_else(|| {
            result
                .ok()
                .and_then(|v| v.pointer("/result/message_id").and_then(Value::as_i64))
        })
    }
    fn agent_status(&self, id: &AgentId) -> &'static str {
        let state = self.agents.get(id).map(|a| a.state()).unwrap_or_default();
        if state.last_error.is_some() {
            "🔴"
        } else if !state.pending.is_empty() {
            "🟡"
        } else if state.busy {
            "🟢"
        } else {
            "⚪"
        }
    }

    // ---------- доска ----------
    fn board_counts(&self) -> [usize; 6] {
        let mut counts = [0; 6];
        for task in self.hub.tasks(false) {
            if let Some(index) = STATUSES.iter().position(|s| *s == task.status) {
                counts[index] += 1;
            }
        }
        counts
    }
    pub(super) async fn open_board(
        &mut self,
        chat: i64,
        existing: Option<i64>,
        column: usize,
        page: usize,
    ) {
        let counts = self.board_counts();
        let column = if column < 6 {
            column
        } else if counts[2] > 0 {
            2
        } else if counts[3] > 0 {
            3
        } else if counts[1] > 0 {
            1
        } else {
            counts.iter().position(|n| *n > 0).unwrap_or(2)
        };
        let mut items: Vec<TaskSnapshot> = self
            .hub
            .tasks(false)
            .into_iter()
            .filter(|t| t.status == STATUSES[column])
            .collect();
        items.sort_by_key(|t| std::cmp::Reverse(t.updated_ms));
        let pages = items.len().div_ceil(PAGE).max(1);
        let page = page.min(pages - 1);
        let summary = STATUSES
            .iter()
            .zip(counts)
            .map(|(s, n)| format!("{} {n}", short_label(s, self.language(chat))))
            .collect::<Vec<_>>()
            .join(" · ");
        let mut text = i18n::render(
            self.language(chat),
            "<b>📋 Доска</b>\n{summary}\n\n<b>{icon} {status}</b> ({count})",
            &[
                ("icon", status_icon(&STATUSES[column])),
                (
                    "status",
                    status_label(&STATUSES[column], self.language(chat)),
                ),
                ("count", &(items.len()).to_string()),
                ("summary", &summary),
            ],
        );
        let mut numbers = Vec::new();
        for (offset, task) in items.iter().skip(page * PAGE).take(PAGE).enumerate() {
            let number = page * PAGE + offset + 1;
            text.push_str(&format!(
                "\n{number}. {} <b>{}</b> · {} · {}",
                status_icon(&task.status),
                self.safe(&task.title, 80),
                self.safe(
                    task.assignee
                        .as_ref()
                        .map_or(tr(self.language(chat), "не назначена"), AgentId::as_str),
                    40
                ),
                bar(task.progress)
            ));
            numbers.push(button(&number.to_string(), format!("s:t:{}", task.id)));
        }
        if items.is_empty() {
            text.push_str(tr(self.language(chat), "\nПусто"));
        }
        let mut rows: Vec<Vec<Value>> = STATUSES
            .iter()
            .zip(counts)
            .enumerate()
            .map(|(index, (status, count))| {
                button(
                    &format!(
                        "{}{} {count}",
                        if index == column { "• " } else { "" },
                        short_label(status, self.language(chat))
                    ),
                    format!("s:b:{index}:0"),
                )
            })
            .collect::<Vec<_>>()
            .chunks(3)
            .map(<[Value]>::to_vec)
            .collect();
        rows.extend(numbers.chunks(4).map(<[Value]>::to_vec));
        let mut nav = Vec::new();
        if page > 0 {
            nav.push(button(
                tr(self.language(chat), "◂ Раньше"),
                format!("s:b:{column}:{}", page - 1),
            ));
        }
        if page + 1 < pages {
            nav.push(button(
                tr(self.language(chat), "Дальше ▸"),
                format!("s:b:{column}:{}", page + 1),
            ));
        }
        if !nav.is_empty() {
            rows.push(nav);
        }
        rows.push(vec![
            button(tr(self.language(chat), "＋ Новая задача"), "s:nt"),
            button(
                tr(self.language(chat), "🔄 Обновить"),
                format!("s:b:{column}:{page}"),
            ),
        ]);
        self.show(chat, existing, text, rows).await;
    }
    /// Card of a department task (`serve --home`): the run manager owns the
    /// status, the owner accepts, requeues, stops or cancels.
    fn work_card(
        &self,
        task: &TaskSnapshot,
        work: &agentsflow_events::WorkInfo,
        flash: &str,
        lang: Lang,
    ) -> (String, Vec<Vec<Value>>) {
        use agentsflow_events::{Risk, WorkState};
        let mut text = String::new();
        if !flash.is_empty() {
            text.push_str(&format!("{}\n\n", self.safe(flash, 200)));
        }
        text.push_str(&i18n::render(
            lang,
            "{icon} <b>{title}</b>\nОтдел: {department} · {state} · {risk}\nПотрачено: {spent}",
            &[
                ("icon", status_icon(&task.status)),
                ("title", &(self.safe(&task.title, 200)).to_string()),
                ("department", &(self.safe(&work.department, 40)).to_string()),
                ("state", work_state_label(work.state, lang)),
                (
                    "risk",
                    if work.risk == Risk::External {
                        tr(lang, "наружу, принимаете вы")
                    } else {
                        tr(lang, "внутреннее")
                    },
                ),
                (
                    "spent",
                    &(crate::ledger::spent(work.cost_usd, work.input_tokens, work.output_tokens))
                        .to_string(),
                ),
            ],
        ));
        if let Some(reason) = work
            .stuck_reason
            .as_ref()
            .filter(|_| work.state == WorkState::Stuck)
        {
            text.push_str(&i18n::render(
                lang,
                "\nПричина: {reason}",
                &[("reason", &(self.safe(reason, 300)).to_string())],
            ));
        }
        if let Some(proposal) = &work.proposal {
            text.push_str(&i18n::render(
                lang,
                "\nЖдёт нового отдела <b>{title}</b> (<code>{id}</code>): {description}",
                &[
                    ("title", &(self.safe(&proposal.title, 80)).to_string()),
                    ("id", &(self.safe(&proposal.id, 40)).to_string()),
                    (
                        "description",
                        &(self.safe(&proposal.description, 300)).to_string(),
                    ),
                ],
            ));
        }
        for question in &work.questions {
            match &question.answer {
                Some(answer) => text.push_str(&format!(
                    "\n❓ {}\n↳ {}",
                    self.safe(&question.text, 200),
                    self.safe(answer, 200)
                )),
                None => text.push_str(&format!("\n❓ {}", self.safe(&question.text, 300))),
            }
        }
        for note in &work.review_notes {
            text.push_str(&i18n::render(
                lang,
                "\nЗамечание: {note}",
                &[("note", &(self.safe(note, 300)).to_string())],
            ));
        }
        if let Some(parent) = work.parent.as_ref().and_then(|id| self.hub.task(id)) {
            text.push_str(&i18n::render(
                lang,
                "\nЗаказ для «{title}»",
                &[("title", &(self.safe(&parent.title, 120)).to_string())],
            ));
        }
        for child in self.hub.tasks(true).into_iter().filter(|t| {
            t.work
                .as_ref()
                .is_some_and(|w| w.parent.as_deref() == Some(task.id.as_str()))
        }) {
            let state = child
                .work
                .as_ref()
                .map_or("", |w| work_state_label(w.state, lang));
            text.push_str(&i18n::render(
                lang,
                "\nЗаказ: «{title}» · {state}",
                &[
                    ("title", &(self.safe(&child.title, 120)).to_string()),
                    ("state", state),
                ],
            ));
        }
        if !task.description.is_empty() {
            text.push_str(&format!("\n\n{}", self.safe(&task.description, 500)));
        }
        if !work.attachments.is_empty() {
            let names: Vec<&str> = work
                .attachments
                .iter()
                .map(|file| file.rsplit('/').next().unwrap_or(file))
                .collect();
            text.push_str(&i18n::render(
                lang,
                "\n📎 От вас: {files}",
                &[("files", &(self.safe(&names.join(", "), 300)).to_string())],
            ));
        }
        if !work.result_summary.is_empty() {
            text.push_str(&i18n::render(
                lang,
                "\n\n<b>Итог</b>\n{result}",
                &[(
                    "result",
                    &(self.safe(&work.result_summary, 900)).to_string(),
                )],
            ));
        }
        if let Some(path) = &work.result_path {
            text.push_str(&i18n::render(
                lang,
                "\nФайл: <code>{path}</code>",
                &[("path", &(self.safe(path, 200)).to_string())],
            ));
        }
        text.push_str(&i18n::render(
            lang,
            "\nОбновлено {time}",
            &[(
                "time",
                &(format_time_for(lang, task.updated_ms, now_ms())).to_string(),
            )],
        ));
        let id = &task.id;
        let mut rows = Vec::new();
        rows.extend(self.file_row(id, lang));
        rows.extend(self.diff_row(id, lang));
        match work.state {
            WorkState::Running => {
                rows.push(vec![button(tr(lang, "⏹ Стоп"), format!("s:ta:{id}:stop"))])
            }
            WorkState::Review => {
                rows.push(vec![
                    button(tr(lang, "✅ Принять"), format!("s:ta:{id}:acc")),
                    button(tr(lang, "🔁 Ещё круг"), format!("s:ta:{id}:rq")),
                ]);
                rows.push(vec![button(
                    tr(lang, "✍ Вернуть с замечанием"),
                    format!("s:ta:{id}:rn"),
                )]);
            }
            WorkState::Stuck => {
                rows.push(vec![
                    button(tr(lang, "🔁 Ещё круг"), format!("s:ta:{id}:rq")),
                    button(tr(lang, "✅ Принять как есть"), format!("s:ta:{id}:acc")),
                ]);
                rows.push(vec![button(
                    tr(lang, "✍ Ещё круг с замечанием"),
                    format!("s:ta:{id}:rn"),
                )]);
            }
            WorkState::Done | WorkState::Cancelled => rows.push(vec![button(
                tr(lang, "🔁 Запустить снова"),
                format!("s:ta:{id}:rq"),
            )]),
            WorkState::Waiting if work.proposal.is_some() => rows.push(vec![
                button(tr(lang, "✅ Создать отдел"), format!("s:ta:{id}:pc")),
                button(tr(lang, "В общий отдел"), format!("s:ta:{id}:pg")),
            ]),
            WorkState::Waiting if work.questions.iter().any(|q| q.answer.is_none()) => rows.push(
                vec![button(tr(lang, "✍ Ответить"), format!("s:ta:{id}:ans"))],
            ),
            WorkState::Queued | WorkState::Waiting => {}
        }
        if work.state != WorkState::Running && work.state != WorkState::Cancelled {
            rows.push(vec![button(tr(lang, "🗄 Закрыть"), format!("s:ta:{id}:ar"))]);
        }
        let column = STATUSES.iter().position(|s| *s == task.status).unwrap_or(9);
        rows.push(vec![button(
            tr(lang, "← К доске"),
            format!("s:b:{column}:0"),
        )]);
        (text, rows)
    }
    fn task_card(&self, task: &TaskSnapshot, flash: &str, lang: Lang) -> (String, Vec<Vec<Value>>) {
        if let Some(work) = &task.work {
            return self.work_card(task, work, flash, lang);
        }
        let mut text = String::new();
        if !flash.is_empty() {
            text.push_str(&format!("{}\n\n", self.safe(flash, 200)));
        }
        text.push_str(&i18n::render(
            lang,
            "{icon} <b>{title}</b>\n{status}\nИсполнитель: {assignee}\n{progress}",
            &[
                ("icon", status_icon(&task.status)),
                ("title", &(self.safe(&task.title, 200)).to_string()),
                ("status", status_label(&task.status, lang)),
                (
                    "assignee",
                    &(self.safe(
                        task.assignee
                            .as_ref()
                            .map_or(tr(lang, "не назначена"), AgentId::as_str),
                        40,
                    ))
                    .to_string(),
                ),
                ("progress", &(bar(task.progress)).to_string()),
            ],
        ));
        if !task.description.is_empty() {
            text.push_str(&format!("\n\n{}", self.safe(&task.description, 600)));
        }
        if !task.note.is_empty() {
            text.push_str(&i18n::render(
                lang,
                "\nПримечание: {note}",
                &[("note", &(self.safe(&task.note, 300)).to_string())],
            ));
        }
        text.push_str(&i18n::render(
            lang,
            "\nОбновлено {time}",
            &[(
                "time",
                &(format_time_for(lang, task.updated_ms, now_ms())).to_string(),
            )],
        ));
        if task.thread.is_some() {
            text.push_str(tr(lang, "\nСвязана с перепиской"));
        }
        let id = &task.id;
        let mut rows = Vec::new();
        if task.assignee.is_some()
            && matches!(
                task.status,
                TaskStatus::Backlog | TaskStatus::Todo | TaskStatus::Blocked
            )
        {
            rows.push(vec![button(
                tr(lang, "▶ Запустить"),
                format!("s:ta:{id}:run"),
            )]);
        }
        if task.status == TaskStatus::Review {
            rows.push(vec![
                button(tr(lang, "✅ Принять"), format!("s:ta:{id}:acc")),
                button(tr(lang, "↩ Вернуть в работу"), format!("s:ta:{id}:ret")),
            ]);
        }
        rows.push(vec![
            button(tr(lang, "Статус ▸"), format!("s:ta:{id}:sm")),
            button(tr(lang, "👤 Исполнитель ▸"), format!("s:ta:{id}:am")),
        ]);
        rows.push(vec![
            button(tr(lang, "✏ Название"), format!("s:ta:{id}:et")),
            button(tr(lang, "✏ Описание"), format!("s:ta:{id}:ed")),
        ]);
        rows.push(vec![button(tr(lang, "🗄 В архив"), format!("s:ta:{id}:ar"))]);
        let column = STATUSES.iter().position(|s| *s == task.status).unwrap_or(9);
        rows.push(vec![button(
            tr(lang, "← К доске"),
            format!("s:b:{column}:0"),
        )]);
        (text, rows)
    }
    pub(super) async fn open_task(
        &mut self,
        chat: i64,
        existing: Option<i64>,
        id: &str,
        flash: &str,
    ) {
        match self.hub.task(id) {
            Some(task) => {
                let (text, rows) = self.task_card(&task, flash, self.language(chat));
                self.show(chat, existing, text, rows).await;
            }
            None => {
                self.open_board(chat, existing, 9, 0).await;
            }
        }
    }
    async fn task_action(
        &mut self,
        chat: i64,
        message: Option<i64>,
        id: &str,
        action: &str,
    ) -> String {
        let patch = |status| TaskPatch {
            status: Some(status),
            ..TaskPatch::default()
        };
        let result = match action {
            "stop" => {
                let stopped = self
                    .control
                    .as_ref()
                    .and_then(|control| control.runs.as_ref())
                    .is_some_and(|runs| runs.stop(id));
                Ok(if stopped {
                    tr(self.language(chat), "Останавливаю")
                } else if self
                    .control
                    .as_ref()
                    .and_then(|c| c.runs.as_ref())
                    .is_some_and(|runs| runs.command_queue_full())
                {
                    tr(
                        self.language(chat),
                        "Очередь команд заполнена. Повторите позже.",
                    )
                } else {
                    tr(self.language(chat), "Задача уже не выполняется")
                })
            }
            "sw" | "sr" | "ss" | "cp" | "cd" => {
                let runs = self
                    .control
                    .as_ref()
                    .and_then(|control| control.runs.as_ref());
                let done = runs.is_some_and(|runs| match action {
                    "sw" => runs.wait_more(id),
                    "sr" => runs.restart_step(id),
                    "ss" => runs.stop_silent(id),
                    "cp" => runs.publish_comment(id),
                    _ => runs.drop_comment(id),
                });
                Ok(match (action, done) {
                    ("sw", true) => tr(self.language(chat), "Подожду ещё"),
                    ("sr", true) => tr(self.language(chat), "Перезапускаю шаг"),
                    ("ss", true) => tr(self.language(chat), "Останавливаю"),
                    ("cp", true) => tr(self.language(chat), "Публикую комментарий"),
                    ("cd", true) => tr(self.language(chat), "Комментарий не нужен"),
                    (_, false) if runs.is_some_and(|runs| runs.command_queue_full()) => tr(
                        self.language(chat),
                        "Очередь команд заполнена. Повторите позже.",
                    ),
                    _ => tr(self.language(chat), "Запуск уже не идёт"),
                })
            }
            "rq" => self
                .hub
                .update_task(AgentId::orchestrator(), id, patch(TaskStatus::Todo))
                .map(|_| tr(self.language(chat), "Поставлено в очередь")),
            "pc" | "pg" => {
                let Some(runs) = self.control.as_ref().and_then(|c| c.runs.clone()) else {
                    return String::new();
                };
                let flash = match runs.resolve_proposal(id, action == "pc") {
                    Ok(department) if action == "pc" => i18n::render(
                        self.language(chat),
                        "✔ Отдел {department} создан",
                        &[("department", &department)],
                    ),
                    Ok(_) => tr(self.language(chat), "✔ Задачи переданы в общий отдел").to_owned(),
                    Err(error) => error,
                };
                self.open_task(chat, message, id, &flash).await;
                return flash;
            }
            "rn" => {
                self.prompt_input(
                    chat,
                    message,
                    InputKind::ReturnNote(id.into()),
                    tr(self.language(chat), "Что исправить? Следующее сообщение уйдёт отделу замечанием, задача пойдёт на новый круг."),
                    &format!("s:t:{id}"),
                )
                .await;
                return String::new();
            }
            "ans" => {
                let questions = self
                    .hub
                    .task(id)
                    .and_then(|t| t.work)
                    .map(|w| {
                        w.questions
                            .iter()
                            .filter(|q| q.answer.is_none())
                            .map(|q| format!("• {}", q.text))
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                self.prompt_input(
                    chat,
                    message,
                    InputKind::Answer(id.into()),
                    &i18n::render(
                        self.language(chat),
                        "{questions}\n\nОтветьте одним сообщением на все вопросы.",
                        &[("questions", &questions)],
                    ),
                    &format!("s:t:{id}"),
                )
                .await;
                return String::new();
            }
            "run" => self
                .hub
                .dispatch_task(id)
                .map(|_| tr(self.language(chat), "Запущено")),
            "accy" => self
                .hub
                .update_task(AgentId::orchestrator(), id, patch(TaskStatus::Done))
                .map(|_| tr(self.language(chat), "Принято")),
            "ret" => self
                .hub
                .update_task(AgentId::orchestrator(), id, patch(TaskStatus::InProgress))
                .map(|_| tr(self.language(chat), "Возвращено в работу")),
            "ary" => self
                .hub
                .update_task(AgentId::orchestrator(), id, patch(TaskStatus::Archived))
                .map(|_| tr(self.language(chat), "Перенесено в архив")),
            "acc" | "ar" => {
                let (question, yes) = if action == "acc" {
                    (
                        tr(self.language(chat), "Принять задачу как выполненную?"),
                        "accy",
                    )
                } else {
                    (tr(self.language(chat), "Перенести задачу в архив?"), "ary")
                };
                let title = self.hub.task(id).map(|t| t.title).unwrap_or_default();
                self.show(
                    chat,
                    message,
                    format!("{question}\n<b>{}</b>", self.safe(&title, 200)),
                    vec![vec![
                        button(tr(self.language(chat), "Да"), format!("s:ta:{id}:{yes}")),
                        button(tr(self.language(chat), "Нет"), format!("s:t:{id}")),
                    ]],
                )
                .await;
                return String::new();
            }
            "sm" => {
                let mut rows: Vec<Vec<Value>> = STATUSES
                    .iter()
                    .enumerate()
                    .map(|(index, status)| {
                        button(
                            &format!(
                                "{} {}",
                                status_icon(status),
                                status_label(status, self.language(chat))
                            ),
                            format!("s:ts:{id}:{index}"),
                        )
                    })
                    .collect::<Vec<_>>()
                    .chunks(2)
                    .map(<[Value]>::to_vec)
                    .collect();
                rows.push(vec![button(
                    tr(self.language(chat), "← Назад"),
                    format!("s:t:{id}"),
                )]);
                self.show(
                    chat,
                    message,
                    tr(self.language(chat), "Какой статус поставить?").into(),
                    rows,
                )
                .await;
                return String::new();
            }
            "am" => {
                let mut buttons: Vec<Value> = self
                    .team
                    .members
                    .iter()
                    .enumerate()
                    .map(|(index, member)| button(member.id.as_str(), format!("s:tu:{id}:{index}")))
                    .collect();
                buttons.push(button(
                    tr(self.language(chat), "не назначена"),
                    format!("s:tu:{id}:-"),
                ));
                let mut rows: Vec<Vec<Value>> = buttons.chunks(2).map(<[Value]>::to_vec).collect();
                rows.push(vec![button(
                    tr(self.language(chat), "← Назад"),
                    format!("s:t:{id}"),
                )]);
                self.show(
                    chat,
                    message,
                    tr(self.language(chat), "Кому поручить задачу?").into(),
                    rows,
                )
                .await;
                return String::new();
            }
            "et" => {
                self.prompt_input(
                    chat,
                    message,
                    InputKind::EditTitle(id.into()),
                    tr(
                        self.language(chat),
                        "Новое название задачи? Следующее сообщение заменит его.",
                    ),
                    &format!("s:t:{id}"),
                )
                .await;
                return String::new();
            }
            "ed" => {
                self.prompt_input(
                    chat,
                    message,
                    InputKind::EditDescription(id.into()),
                    tr(
                        self.language(chat),
                        "Новое описание задачи? Следующее сообщение заменит его.",
                    ),
                    &format!("s:t:{id}"),
                )
                .await;
                return String::new();
            }
            _ => return String::new(),
        };
        let flash = match result {
            Ok(text) => text.to_owned(),
            Err(error) => task_error_text(&error, self.language(chat)),
        };
        self.open_task(chat, message, id, &flash).await;
        flash
    }
    async fn prompt_input(
        &mut self,
        chat: i64,
        message: Option<i64>,
        kind: InputKind,
        text: &str,
        back: &str,
    ) {
        let message = self
            .show(
                chat,
                message,
                text.to_owned(),
                vec![vec![button(tr(self.language(chat), "Отмена"), back)]],
            )
            .await;
        self.inputs.insert(
            chat,
            Input {
                kind,
                expires: tokio::time::Instant::now() + Duration::from_secs(600),
                message,
            },
        );
    }
    async fn create_task_from(&mut self, chat: i64, existing: Option<i64>, text: &str) {
        let (title, description) = text
            .split_once('|')
            .map_or((text, ""), |(a, b)| (a.trim(), b.trim()));
        match self.hub.create_task_named(
            AgentId::orchestrator(),
            NewTask {
                title: title.to_owned(),
                description: description.to_owned(),
                assignee: None,
                status: None,
                labels: Vec::new(),
            },
            self.update_key.as_deref(),
        ) {
            Ok(task) => {
                let (text, rows) = self.task_card(
                    &task,
                    tr(
                        self.language(chat),
                        "✔ Задача создана. Назначьте исполнителя и запустите.",
                    ),
                    self.language(chat),
                );
                self.show(chat, existing, text, rows).await;
            }
            Err(error) => {
                if error == TaskError::Invalid(crate::hub::task_save_error())
                    && self.update_key.is_some()
                {
                    self.retry_update = true;
                } else {
                    self.queue(chat, &task_error_text(&error, self.language(chat)), None);
                }
            }
        }
    }

    // ---------- почта ----------
    fn threads(&self) -> Vec<Thread> {
        let mut result: Vec<Thread> = Vec::new();
        for message in self.hub.mail_all() {
            if let Some(thread) = result.iter_mut().find(|t| t.id == message.thread) {
                thread.messages.push(message);
            } else {
                result.push(Thread {
                    id: message.thread.clone(),
                    subject: message.subject.clone(),
                    messages: vec![message],
                });
            }
        }
        result
    }
    fn unseen(&self, thread: &Thread) -> bool {
        thread
            .messages
            .iter()
            .any(|m| m.to == AgentId::orchestrator() && !self.mail_seen.contains(&m.id))
    }
    fn mail_times(&self) -> HashMap<String, u64> {
        let (history, _) = self.hub.subscribe();
        history
            .into_iter()
            .filter_map(|e| match e.event {
                Event::Mail { id, .. } => Some((id, e.ts_ms)),
                _ => None,
            })
            .collect()
    }
    fn route_names(&self, participants: &[AgentId], lang: Lang) -> String {
        participants
            .iter()
            .map(|id| {
                if *id == AgentId::orchestrator() {
                    tr(lang, "вы").to_owned()
                } else {
                    self.safe(id.as_str(), 40)
                }
            })
            .collect::<Vec<_>>()
            .join(" ⇄ ")
    }
    pub(super) async fn open_mail(&mut self, chat: i64, existing: Option<i64>, page: usize) {
        if !self.hub.mail_enabled() {
            self.show(
                chat,
                existing,
                tr(self.language(chat), "<b>✉ Почта</b>\nПочта выключена").into(),
                Vec::new(),
            )
            .await;
            return;
        }
        let times = self.mail_times();
        let mut threads = self.threads();
        threads.sort_by_key(|t| {
            (
                std::cmp::Reverse(self.unseen(t)),
                std::cmp::Reverse(t.last_seq()),
            )
        });
        let pages = threads.len().div_ceil(MAIL_PAGE).max(1);
        let page = page.min(pages - 1);
        let mut text = tr(self.language(chat), "<b>✉ Почта</b>").to_owned();
        let mut buttons = Vec::new();
        for (offset, thread) in threads
            .iter()
            .skip(page * MAIL_PAGE)
            .take(MAIL_PAGE)
            .enumerate()
        {
            let when = thread
                .messages
                .last()
                .and_then(|m| times.get(&m.id))
                .map_or(String::new(), |ts| {
                    format!(" · {}", format_time_for(self.language(chat), *ts, now_ms()))
                });
            text.push_str(&i18n::render(
                self.language(chat),
                "\n{number}. ✉ <b>{participants}</b> · {subject} · {count} {unit}{when}{unseen}",
                &[
                    ("number", &(page * MAIL_PAGE + offset + 1).to_string()),
                    (
                        "participants",
                        &self.route_names(&thread.participants(), self.language(chat)),
                    ),
                    ("subject", &self.safe(&thread.subject, 60)),
                    ("count", &thread.messages.len().to_string()),
                    (
                        "unit",
                        i18n::plural(
                            self.language(chat),
                            thread.messages.len() as u64,
                            ["п.", "п.", "п."],
                            ["message", "messages"],
                        ),
                    ),
                    ("when", &when),
                    ("unseen", if self.unseen(thread) { " ●" } else { "" }),
                ],
            ));
            buttons.push(button(
                &(page * MAIL_PAGE + offset + 1).to_string(),
                format!("s:mt:{}:0", thread.id),
            ));
        }
        if threads.is_empty() {
            text.push_str(tr(self.language(chat), "\nПисем пока нет"));
        }
        let mut rows: Vec<Vec<Value>> = buttons.chunks(6).map(<[Value]>::to_vec).collect();
        let mut nav = Vec::new();
        if page > 0 {
            nav.push(button(
                tr(self.language(chat), "◂ Раньше"),
                format!("s:m:{}", page - 1),
            ));
        }
        if page + 1 < pages {
            nav.push(button(
                tr(self.language(chat), "Дальше ▸"),
                format!("s:m:{}", page + 1),
            ));
        }
        if !nav.is_empty() {
            rows.push(nav);
        }
        rows.push(vec![
            button(tr(self.language(chat), "✉ Новое письмо"), "s:mn"),
            button(
                tr(self.language(chat), "🔄 Обновить"),
                format!("s:m:{page}"),
            ),
        ]);
        self.show(chat, existing, text, rows).await;
    }
    async fn open_thread(&mut self, chat: i64, existing: Option<i64>, id: &str, older: usize) {
        let Some(thread) = self.threads().into_iter().find(|t| t.id == id) else {
            self.open_mail(chat, existing, 0).await;
            return;
        };
        for message in &thread.messages {
            if message.to == AgentId::orchestrator() {
                self.mail_seen.insert(message.id.clone());
            }
        }
        let times = self.mail_times();
        let total = thread.messages.len();
        let end = total.saturating_sub(older * 3);
        let start = end.saturating_sub(3);
        let mut text = format!(
            "<b>✉ {}</b>\n{}",
            self.safe(&thread.subject, 120),
            self.route_names(&thread.participants(), self.language(chat))
        );
        for message in &thread.messages[start..end] {
            let when = times.get(&message.id).map_or(String::new(), |ts| {
                format!(" · {}", format_time_for(self.language(chat), *ts, now_ms()))
            });
            text.push_str(&format!(
                "\n\n<b>{} → {}</b>{when}\n{}",
                self.route_names(std::slice::from_ref(&message.from), self.language(chat)),
                self.route_names(std::slice::from_ref(&message.to), self.language(chat)),
                self.safe(&message.body, 500)
            ));
        }
        let mut rows = Vec::new();
        if start > 0 {
            rows.push(vec![button(
                tr(self.language(chat), "◂ Показать раньше"),
                format!("s:mt:{id}:{}", older + 1),
            )]);
        }
        rows.push(vec![
            button(tr(self.language(chat), "↩ Ответить"), format!("s:mr:{id}")),
            button(tr(self.language(chat), "✉ Новое письмо"), "s:mn"),
        ]);
        rows.push(vec![button(tr(self.language(chat), "← Назад"), "s:m:0")]);
        self.show(chat, existing, text, rows).await;
    }
    /// A reply to a letter of the orchestrator: an answer to the one question
    /// the letter is about, or else a message for the orchestrator.
    async fn reply_to_orchestrator(&mut self, chat: i64, subject: &str, letter: &str, text: &str) {
        let Some(runs) = self.control.as_ref().and_then(|c| c.runs.clone()) else {
            self.queue(
                chat,
                tr(
                    self.language(chat),
                    "Оркестратор работает только в режиме serve --home",
                ),
                None,
            );
            return;
        };
        if let Some(id) = asked_in(letter, &self.hub.tasks(false)) {
            let flash = match runs.answer(&id, text) {
                Ok(_) => tr(self.language(chat), "✔ Ответ записан").to_owned(),
                Err(error) => error,
            };
            self.open_task(chat, None, &id, &flash).await;
            return;
        }
        let quoted: String = letter.chars().take(1000).collect();
        let message =
            format!("Ответ на твоё письмо «{subject}»:\n{quoted}\n\nХозяин отвечает: {text}");
        let answer = if !self.config.prompts {
            tr(
                self.language(chat),
                "Отправка заданий из Telegram выключена владельцем",
            )
            .to_owned()
        } else {
            match runs.message(&message) {
                Ok(()) => tr(self.language(chat), "🧭 Принял, разбираю…").to_owned(),
                Err(error) => i18n::render(
                    self.language(chat),
                    "Не получилось: {error}",
                    &[("error", &error.to_string())],
                ),
            }
        };
        self.queue(chat, &answer, None);
    }

    async fn send_mail_text(
        &mut self,
        chat: i64,
        to: AgentId,
        subject: &str,
        body: &str,
        thread: Option<String>,
    ) {
        if !self.hub.mail_enabled() {
            self.queue(chat, tr(self.language(chat), "Почта выключена"), None);
            return;
        }
        match self.hub.send_mail(
            AgentId::orchestrator(),
            to.clone(),
            subject.trim().to_owned(),
            body.trim().to_owned(),
            thread,
        ) {
            Ok(mail) => {
                let text = i18n::render(
                    self.language(chat),
                    "✔ Письмо отправлено: <b>{agent}</b>",
                    &[("agent", &self.safe(to.as_str(), 40))],
                );
                self.show(
                    chat,
                    None,
                    text,
                    vec![vec![button(
                        tr(self.language(chat), "Открыть переписку"),
                        format!("s:mt:{}:0", mail.thread),
                    )]],
                )
                .await;
            }
            Err(error) => self.queue(chat, mail_error_text(&error, self.language(chat)), None),
        }
    }

    // ---------- workflow ----------
    #[cfg(test)]
    fn workflow_text(&self) -> Option<(String, Vec<Vec<Value>>)> {
        self.workflow_text_for(Lang::Ru)
    }
    fn workflow_text_for(&self, lang: Lang) -> Option<(String, Vec<Vec<Value>>)> {
        let view = self.wf.as_ref()?;
        if let Some(result) = &view.result {
            let text = match result {
                WorkflowResult::Finished(name) => {
                    i18n::render(lang, "🔁 Workflow «{name}»: завершён", &[("name", name)])
                }
                WorkflowResult::Stopped(name) => {
                    i18n::render(lang, "⏹ Workflow «{name}»: остановлен", &[("name", name)])
                }
                WorkflowResult::Failed(name, detail) => i18n::render(
                    lang,
                    "❌ Workflow «{name}»: с ошибкой: {detail}",
                    &[("name", name), ("detail", detail)],
                ),
            };
            return Some((self.safe(&text, 400), Vec::new()));
        }
        let agent = self.control.as_ref().and_then(|control| {
            let spec = control.specs.iter().find(|s| s.name == view.name)?;
            let id = view.step.as_deref()?;
            spec.step
                .iter()
                .find(|s| s.id == id)
                .map(|s| s.agent.clone())
        });
        let total = self
            .control
            .as_ref()
            .and_then(|c| c.specs.iter().find(|s| s.name == view.name))
            .map_or(0, |s| s.step.len());
        let step = view
            .step
            .as_deref()
            .map_or(tr(lang, "запуск").to_owned(), |s| {
                i18n::render(
                    lang,
                    "шаг {step} из {total}: {name}",
                    &[
                        ("step", &view.steps_started.to_string()),
                        ("total", &total.to_string()),
                        ("name", &self.safe(s, 60)),
                    ],
                )
            });
        Some((
            format!(
                "⚙ <b>{}</b>: {step}{}",
                self.safe(&view.name, 80),
                agent.map_or(String::new(), |a| format!(" · {}", self.safe(&a, 40)))
            ),
            vec![vec![button(tr(lang, "⏹ Остановить"), "s:wx")]],
        ))
    }
    pub(super) fn track_workflow(&mut self, event: &Event) {
        let Event::Workflow {
            name,
            step,
            status,
            detail,
        } = event
        else {
            return;
        };
        match status {
            WorkflowStatus::Started => {
                self.wf = Some(WorkflowView {
                    name: name.clone(),
                    ..WorkflowView::default()
                })
            }
            WorkflowStatus::StepStarted => {
                if let Some(view) = self.wf.as_mut() {
                    view.steps_started += 1;
                    view.step = step.clone();
                }
            }
            WorkflowStatus::Finished => {
                if let Some(view) = self.wf.as_mut() {
                    view.result = Some(WorkflowResult::Finished(name.clone()));
                }
            }
            WorkflowStatus::Failed => {
                if let Some(view) = self.wf.as_mut() {
                    view.result = Some(if detail == "stopped" {
                        WorkflowResult::Stopped(name.clone())
                    } else {
                        WorkflowResult::Failed(name.clone(), detail.clone())
                    });
                }
            }
            _ => {}
        }
    }
    pub(super) async fn refresh_workflow(&mut self) {
        let finished = self.wf.as_ref().is_some_and(|v| v.result.is_some());
        let live: Vec<_> = self
            .wf_live
            .iter()
            .map(|(chat, (message, old))| (*chat, *message, old.clone()))
            .collect();
        for (chat, message, old) in live {
            let Some((text, rows)) = self.workflow_text_for(self.language(chat)) else {
                return;
            };
            if old != text {
                self.show(chat, Some(message), text.clone(), rows).await;
                if let Some(entry) = self.wf_live.get_mut(&chat) {
                    entry.1 = text;
                }
            }
        }
        if finished {
            self.wf_live.clear();
        }
    }
    async fn open_workflows(&mut self, chat: i64, existing: Option<i64>) {
        let Some(control) = self.control.clone() else {
            self.show(
                chat,
                existing,
                tr(self.language(chat), "<b>⚙ Workflow</b>\nЗапуск недоступен").into(),
                Vec::new(),
            )
            .await;
            return;
        };
        if control.manager.state().running {
            if let Some((text, rows)) = self
                .workflow_text_for(self.language(chat))
                .filter(|_| self.wf.as_ref().is_some_and(|v| v.result.is_none()))
            {
                let message = self.show(chat, existing, text.clone(), rows).await;
                if let Some(message) = message {
                    self.wf_live.insert(chat, (message, text));
                }
                return;
            }
        }
        let mut text = tr(
            self.language(chat),
            "<b>⚙ Запуск workflow</b>\nВыберите сценарий:",
        )
        .to_owned();
        let mut buttons = Vec::new();
        for (index, spec) in control.specs.iter().enumerate() {
            text.push_str(&format!(
                "\n• <b>{}</b>{}",
                self.safe(&spec.name, 60),
                spec.description
                    .as_deref()
                    .map_or(String::new(), |d| format!(" - {}", self.safe(d, 160)))
            ));
            buttons.push(button(&spec.name, format!("s:ws:{index}")));
        }
        let mut rows: Vec<Vec<Value>> = buttons.chunks(2).map(<[Value]>::to_vec).collect();
        rows.push(vec![button(tr(self.language(chat), "← Назад"), "s:more")]);
        self.show(chat, existing, text, rows).await;
    }
    async fn confirm_workflow(
        &mut self,
        chat: i64,
        existing: Option<i64>,
        index: usize,
        task: String,
    ) {
        let Some(spec) = self
            .control
            .as_ref()
            .and_then(|c| c.specs.get(index))
            .cloned()
        else {
            return;
        };
        let agents = serde_json::to_value(spec.summary())
            .ok()
            .and_then(|v| v.get("agents").cloned())
            .and_then(|v| v.as_array().cloned())
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(|a| self.safe(a, 40))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        let preview: String = task.chars().take(300).collect();
        let text = i18n::render(
            self.language(chat),
            "Запустить «{name}» с задачей:\n<pre>{task}</pre>\nУчаствуют: {agents}",
            &[
                ("name", &self.safe(&spec.name, 60)),
                ("task", &self.safe(&preview, 400)),
                ("agents", &agents),
            ],
        );
        self.show(
            chat,
            existing,
            text,
            vec![vec![
                button(tr(self.language(chat), "▶ Запустить"), "s:wy"),
                button(tr(self.language(chat), "Отмена"), "s:w"),
            ]],
        )
        .await;
        self.inputs.insert(
            chat,
            Input {
                kind: InputKind::WorkflowConfirm(index, task),
                expires: tokio::time::Instant::now() + Duration::from_secs(600),
                message: existing,
            },
        );
    }
    async fn run_workflow(
        &mut self,
        chat: i64,
        message: Option<i64>,
        index: usize,
        task: String,
    ) -> String {
        let Some(control) = self.control.clone() else {
            return tr(self.language(chat), "Запуск недоступен").into();
        };
        let Some(spec) = control.specs.get(index).cloned() else {
            return tr(self.language(chat), "Такого workflow нет").into();
        };
        match control.manager.start(spec.clone(), task) {
            Ok(_) => {
                self.wf = Some(WorkflowView {
                    name: spec.name.clone(),
                    ..WorkflowView::default()
                });
                if let Some((text, rows)) = self.workflow_text_for(self.language(chat)) {
                    if let Some(message) = self.show(chat, message, text.clone(), rows).await {
                        self.wf_live.insert(chat, (message, text));
                    }
                }
                tr(self.language(chat), "Запущено").into()
            }
            Err(crate::workflow::StartError::Busy) => {
                tr(self.language(chat), "Workflow уже идёт").into()
            }
            Err(crate::workflow::StartError::InvalidTeam(error)) => i18n::render(
                self.language(chat),
                "Не подходит этой команде: {error}",
                &[("error", &error.to_string())],
            ),
            Err(crate::workflow::StartError::Closed) => {
                tr(self.language(chat), "Сервис останавливается").into()
            }
        }
    }

    // ---------- расходы ----------
    pub(super) async fn open_spend(&mut self, chat: i64, existing: Option<i64>, flash: &str) {
        let Some(runs) = self.control.as_ref().and_then(|c| c.runs.clone()) else {
            self.queue(
                chat,
                tr(
                    self.language(chat),
                    "Расходы есть только в режиме serve --home",
                ),
                None,
            );
            return;
        };
        let home = runs.home();
        let spend = runs.month_spend();
        let tokens = runs.month_tokens();
        let tokens_of = |id: &str| {
            tokens.get(id).map_or(String::new(), |t| {
                i18n::render(
                    self.language(chat),
                    " · {input} → {output} токенов",
                    &[
                        ("input", &(crate::ledger::tokens_short(t.input)).to_string()),
                        (
                            "output",
                            &(crate::ledger::tokens_short(t.output)).to_string(),
                        ),
                    ],
                )
            })
        };
        let mut text = String::new();
        if !flash.is_empty() {
            text.push_str(&format!("{}\n\n", self.safe(flash, 300)));
        }
        text.push_str(&i18n::render(
            self.language(chat),
            "<b>Расходы за {month}</b> (UTC)\n",
            &[("month", &(crate::ledger::month_of(now_ms())).to_string())],
        ));
        let mut rows = Vec::new();
        let mut total = 0.0;
        for dept in home.departments.values() {
            let spent = spend.get(&dept.id).copied().unwrap_or(0.0);
            total += spent;
            let title = self.safe(&dept.title, 60);
            match dept.limits.month_usd {
                Some(limit) => {
                    let mark = if spent >= limit {
                        "🛑"
                    } else if spent >= limit * dept.limits.warn_ratio {
                        "⚠"
                    } else {
                        "•"
                    };
                    text.push_str(&i18n::render(
                        self.language(chat),
                        "{mark} {title}: ${spent} из ${limit}{tokens}\n",
                        &[
                            ("tokens", &(tokens_of(&dept.id)).to_string()),
                            ("mark", mark),
                            ("title", &title.to_string()),
                            ("spent", &format!("{spent:.2}")),
                            ("limit", &format!("{limit:.2}")),
                        ],
                    ));
                    rows.push(vec![button(
                        &i18n::render(
                            self.language(chat),
                            "➕ Лимит {department} до ${limit}",
                            &[
                                ("department", &(dept.id).to_string()),
                                ("limit", &format!("{:.0}", (limit * 1.5).ceil())),
                            ],
                        ),
                        format!("s:spr:{}", dept.id),
                    )]);
                }
                None => text.push_str(&i18n::render(
                    self.language(chat),
                    "• {title}: ${spent}, без лимита{tokens}\n",
                    &[
                        ("tokens", &(tokens_of(&dept.id)).to_string()),
                        ("title", &title.to_string()),
                        ("spent", &format!("{spent:.2}")),
                    ],
                )),
            }
        }
        let orchestrator = spend.get("orchestrator").copied().unwrap_or(0.0);
        total += orchestrator;
        let unpriced = tokens.values().fold((0, 0), |(i, o), t| {
            (i + t.unpriced_input, o + t.unpriced_output)
        });
        text.push_str(&i18n::render(
            self.language(chat),
            "• оркестратор: ${orchestrator}{tokens}\n\nВсего: ${total}",
            &[
                ("tokens", &(tokens_of("orchestrator")).to_string()),
                ("orchestrator", &format!("{orchestrator:.2}")),
                ("total", &format!("{total:.2}")),
            ],
        ));
        if unpriced != (0, 0) {
            text.push_str(&i18n::render(self.language(chat), "\nБез цены (Codex, нет [prices.codex]): {input} → {output} токенов, в долларах не учтены.", &[("input", &(crate::ledger::tokens_short(unpriced.0)).to_string()), ("output", &(crate::ledger::tokens_short(unpriced.1)).to_string())]));
        }
        rows.push(vec![button(tr(self.language(chat), "🔄 Обновить"), "s:sp")]);
        self.show(chat, existing, text, rows).await;
    }

    // ---------- наставник ----------

    pub(super) async fn open_mentor(&mut self, chat: i64, existing: Option<i64>, flash: &str) {
        let Some(runs) = self.control.as_ref().and_then(|c| c.runs.clone()) else {
            self.queue(
                chat,
                tr(
                    self.language(chat),
                    "Наставник есть только в режиме serve --home",
                ),
                None,
            );
            return;
        };
        let current = crate::mentor::load(&runs.home().root);
        let mut text = String::new();
        if !flash.is_empty() {
            text.push_str(&format!(
                "{}

",
                self.safe(flash, 300)
            ));
        }
        text.push_str(&i18n::render(self.language(chat), "<b>🧭 Наставник: {mentor}</b>\n\nСильная модель держит замысел задачи: пишет постановку              исполнителю и сама проверяет результат. Исполнители остаются прежними. Мелкие              задачи идут без наставника. Выбор действует на задачи, запущенные после него.", &[("mentor", current.map_or(tr(self.language(chat), "выключен"), |preset| preset.title))]));
        let mark = |on: bool, title: &str| {
            if on {
                format!("✅ {title}")
            } else {
                title.to_owned()
            }
        };
        let mut rows: Vec<_> = crate::mentor::PRESETS
            .iter()
            .map(|preset| {
                vec![button(
                    &mark(current.map(|c| c.id) == Some(preset.id), preset.title),
                    format!("s:mtr:{}", preset.id),
                )]
            })
            .collect();
        rows.push(vec![button(
            &mark(current.is_none(), tr(self.language(chat), "Выключить")),
            format!("s:mtr:{}", crate::mentor::OFF),
        )]);
        self.show(chat, existing, text, rows).await;
    }

    // ---------- расписания ----------
    pub(super) async fn open_schedules(&mut self, chat: i64, existing: Option<i64>, flash: &str) {
        let Some(runs) = self.control.as_ref().and_then(|c| c.runs.clone()) else {
            self.queue(
                chat,
                tr(
                    self.language(chat),
                    "Расписания есть только в режиме serve --home",
                ),
                None,
            );
            return;
        };
        let home = runs.home();
        let offset = i64::from(home.config.offset_minutes()) * 60_000;
        let local = |ms: u64| {
            format_time_for(
                self.language(chat),
                (ms as i64 + offset).max(0) as u64,
                (now_ms() as i64 + offset).max(0) as u64,
            )
        };
        let mut text = String::new();
        if !flash.is_empty() {
            text.push_str(&format!("{}\n\n", self.safe(flash, 300)));
        }
        text.push_str(&i18n::render(
            self.language(chat),
            "<b>Расписания</b> (время {offset})\n",
            &[(
                "offset",
                &(self.safe(&home.config.utc_offset, 10)).to_string(),
            )],
        ));
        let list = runs.schedules();
        if list.is_empty() {
            text.push_str(tr(
                self.language(chat),
                "нет. Добавьте [[schedule]] в department.toml отдела.\n",
            ));
        }
        let mut rows = Vec::new();
        for item in list.iter().take(10) {
            let state = if item.paused {
                tr(self.language(chat), "⏸ пауза").to_owned()
            } else {
                item.next_ms.map_or("—".to_owned(), |ms| {
                    i18n::render(
                        self.language(chat),
                        "следующая {time}",
                        &[("time", &(local(ms)).to_string())],
                    )
                })
            };
            text.push_str(&format!(
                "\n<b>{}</b> · {} · <code>{}</code>\n{state}\n",
                self.safe(&item.title, 80),
                self.safe(&item.department, 24),
                self.safe(&item.cron, 40)
            ));
            let toggle = if item.paused {
                button(
                    tr(self.language(chat), "▶ Возобновить"),
                    format!("s:sc:{}:r", item.key),
                )
            } else {
                button(
                    tr(self.language(chat), "⏸ Пауза"),
                    format!("s:sc:{}:p", item.key),
                )
            };
            rows.push(vec![
                toggle,
                button(
                    tr(self.language(chat), "⚡ Сейчас"),
                    format!("s:sc:{}:n", item.key),
                ),
            ]);
        }
        rows.push(vec![button(
            tr(self.language(chat), "🔄 Обновить"),
            "s:sch",
        )]);
        self.show(chat, existing, text, rows).await;
    }

    // ---------- правила отделов ----------
    pub(super) async fn open_rules(&mut self, chat: i64, existing: Option<i64>, flash: &str) {
        let Some(runs) = self.control.as_ref().and_then(|c| c.runs.clone()) else {
            self.queue(
                chat,
                tr(
                    self.language(chat),
                    "Правила есть только в режиме serve --home",
                ),
                None,
            );
            return;
        };
        let mut text = String::new();
        if !flash.is_empty() {
            text.push_str(&format!(
                "{}

",
                self.safe(flash, 300)
            ));
        }
        let mut rows = Vec::new();
        text.push_str(tr(self.language(chat), "<b>Предложения правил</b>\n"));
        let proposals = runs.rule_proposals();
        if proposals.is_empty() {
            text.push_str(tr(self.language(chat), "нет\n"));
        }
        for proposal in proposals.iter().take(6) {
            text.push_str(&format!(
                "
📜 <b>{}</b>: {}
",
                self.safe(&proposal.target, 24),
                self.safe(&proposal.text, 400)
            ));
            rows.push(vec![
                button(
                    &i18n::render(
                        self.language(chat),
                        "✅ Добавить в {department}",
                        &[("department", &(proposal.target).to_string())],
                    ),
                    format!("s:rl:{}:{}:a", proposal.target, proposal.id),
                ),
                button(
                    tr(self.language(chat), "✖ Отклонить"),
                    format!("s:rl:{}:{}:r", proposal.target, proposal.id),
                ),
            ]);
        }
        let recent = runs.recent_rules(6);
        if !recent.is_empty() {
            text.push_str(tr(self.language(chat), "\n<b>Последние правила</b>\n"));
        }
        for rule in &recent {
            text.push_str(&format!(
                "• {} {}
",
                rule.date,
                self.safe(&rule.subject, 150)
            ));
            rows.push(vec![button(
                &i18n::render(
                    self.language(chat),
                    "↩ Отменить {rule}",
                    &[("rule", &(rule.commit).to_string())],
                ),
                format!("s:rv:{}", rule.commit),
            )]);
        }
        self.show(chat, existing, text, rows).await;
    }

    // ---------- статистика, история, экспорт ----------
    pub(super) async fn open_stats(&mut self, chat: i64, existing: Option<i64>) {
        let stats = serde_json::to_value(self.hub.stats()).unwrap_or_default();
        let number = |path: &str| stats.pointer(path).and_then(Value::as_u64).unwrap_or(0);
        let tasks = STATUSES
            .iter()
            .map(|s| {
                let code = serde_json::to_value(s)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default();
                format!(
                    "{} {}",
                    short_label(s, self.language(chat)),
                    number(&format!("/tasks/{code}"))
                )
            })
            .collect::<Vec<_>>()
            .join(" · ");
        let mut text = i18n::render(
            self.language(chat),
            "<b>📊 Статистика</b>\nЗадачи: {tasks}\nWorkflow: {workflows} ({finished} успешно, {failed} с ошибкой, {stopped} остановлено)\nПисем: {mail}",
            &[
                (
                    "workflows",
                    &(number("/totals/workflows_total")).to_string(),
                ),
                (
                    "finished",
                    &(number("/totals/workflows_finished")).to_string(),
                ),
                ("failed", &(number("/totals/workflows_failed")).to_string()),
                (
                    "stopped",
                    &(number("/totals/workflows_stopped")).to_string(),
                ),
                ("mail", &(number("/totals/mails_total")).to_string()),
                ("tasks", &tasks.to_string()),
            ],
        );
        let mut total_input = 0u64;
        let mut total_output = 0u64;
        let mut total_cost = 0.0;
        let now = now_ms();
        for member in &self.team.members {
            let base = format!("/agents/{}", member.id);
            let input = number(&format!("{base}/input_tokens"));
            let output = number(&format!("{base}/output_tokens"));
            let cost = stats
                .pointer(&format!("{base}/cost_usd"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            total_input = total_input.saturating_add(input);
            total_output = total_output.saturating_add(output);
            total_cost += cost;
            let last = number(&format!("{base}/last_activity_ms"));
            let activity = if last == 0 {
                tr(self.language(chat), "нет").to_owned()
            } else {
                let minutes = now.saturating_sub(last) / 60_000;
                if minutes < 1 {
                    tr(self.language(chat), "только что").to_owned()
                } else {
                    i18n::render(
                        self.language(chat),
                        "{minutes} мин назад",
                        &[("minutes", &minutes.to_string())],
                    )
                }
            };
            text.push_str(&i18n::render(self.language(chat), "\n{icon} <b>{agent}</b> · ходов {turns} · команд {commands} · запросов {requests} · отказов guard {denied} · работал {minutes} мин · активность {activity}", &[("icon", self.agent_status(&member.id)), ("agent", &(self.safe(member.id.as_str(), 40)).to_string()), ("turns", &(number(&format!("{base}/turns"))).to_string()), ("commands", &(number(&format!("{base}/tool_calls"))).to_string()), ("requests", &(number(&format!("{base}/permission_requests"))).to_string()), ("denied", &(number(&format!("{base}/guard_denied"))).to_string()), ("minutes", &(number(&format!("{base}/busy_ms")) / 60_000).to_string()), ("activity", &activity.to_string())]));
            text.push_str(&i18n::render(
                self.language(chat),
                " · токенов {input}/{output}",
                &[
                    ("input", &input.to_string()),
                    ("output", &output.to_string()),
                ],
            ));
            if cost > 0.0 {
                text.push_str(&format!(" · ${cost:.2}"));
            }
        }
        text.push_str(&i18n::render(
            self.language(chat),
            "\nВсего токенов: {total_input}/{total_output}",
            &[
                ("total_input", &total_input.to_string()),
                ("total_output", &total_output.to_string()),
            ],
        ));
        if total_cost > 0.0 {
            text.push_str(&i18n::render(
                self.language(chat),
                " · стоимость (только Claude) ${total_cost}",
                &[("total_cost", &format!("{total_cost:.2}"))],
            ));
        }
        self.show(
            chat,
            existing,
            text,
            vec![vec![
                button(tr(self.language(chat), "← Назад"), "s:more"),
                button(tr(self.language(chat), "🔄 Обновить"), "s:st"),
            ]],
        )
        .await;
    }
    async fn open_log_picker(&mut self, chat: i64, existing: Option<i64>) {
        let buttons: Vec<Value> = self
            .team
            .members
            .iter()
            .enumerate()
            .map(|(index, member)| button(member.id.as_str(), format!("s:l:{index}:0:10")))
            .collect();
        let mut rows: Vec<Vec<Value>> = buttons.chunks(2).map(<[Value]>::to_vec).collect();
        rows.push(vec![button(tr(self.language(chat), "← Назад"), "s:more")]);
        self.show(
            chat,
            existing,
            tr(
                self.language(chat),
                "<b>📜 Что делал агент</b>\nВыберите агента:",
            )
            .into(),
            rows,
        )
        .await;
    }
    pub(super) async fn open_log(
        &mut self,
        chat: i64,
        existing: Option<i64>,
        agent: &AgentId,
        page: usize,
        size: usize,
    ) {
        let size = size.clamp(1, 30);
        let (history, _) = self.hub.subscribe();
        let lines: Vec<String> = history
            .iter()
            .filter(|e| e.agent == *agent)
            .filter_map(|e| event_line(&e.event, self.language(chat)).map(|l| (e.ts_ms, l)))
            .map(|(ts, line)| {
                format!(
                    "{} {}",
                    format_time_for(self.language(chat), ts, now_ms()),
                    line
                )
            })
            .collect();
        let end = lines.len().saturating_sub(page * size);
        let start = end.saturating_sub(size);
        let mut text = format!("<b>📜 {}</b>", self.safe(agent.as_str(), 40));
        if end == 0 {
            text.push_str(tr(self.language(chat), "\nПока нет событий"));
        }
        for line in lines[start..end].iter().rev() {
            text.push_str(&format!("\n{}", self.safe(line, 200)));
        }
        let index = self
            .team
            .members
            .iter()
            .position(|m| m.id == *agent)
            .unwrap_or(0);
        let mut rows = Vec::new();
        if start > 0 {
            rows.push(vec![button(
                tr(self.language(chat), "Дальше ▸"),
                format!("s:l:{index}:{}:{size}", page + 1),
            )]);
        }
        rows.push(vec![
            button(tr(self.language(chat), "← Назад"), "s:lg"),
            button(
                tr(self.language(chat), "🔄 Обновить"),
                format!("s:l:{index}:{page}:{size}"),
            ),
        ]);
        self.show(chat, existing, text, rows).await;
    }
    async fn open_export(&mut self, chat: i64, existing: Option<i64>) {
        self.show(
            chat,
            existing,
            tr(
                self.language(chat),
                "<b>⬇ Экспорт</b>\nВ каком виде прислать переписку и историю?",
            )
            .into(),
            vec![
                vec![button("Markdown", "s:ex:md"), button("JSONL", "s:ex:jsonl")],
                vec![button(tr(self.language(chat), "← Назад"), "s:more")],
            ],
        )
        .await;
    }
    async fn export(
        &mut self,
        chat: i64,
        existing: Option<i64>,
        format: &str,
        confirmed: bool,
    ) -> String {
        if !matches!(format, "md" | "jsonl") {
            return tr(self.language(chat), "Формат: md или jsonl").into();
        }
        if !self.exported && !confirmed {
            self.show(
                chat,
                existing,
                tr(self.language(chat), "Файл содержит всю переписку и команды и пройдёт через серверы Telegram. Отправить?").into(),
                vec![vec![
                    button(tr(self.language(chat), "Да"), format!("s:exy:{format}")),
                    button(tr(self.language(chat), "Отмена"), "s:more"),
                ]],
            )
            .await;
            return String::new();
        }
        self.exported = true;
        let (snapshot, _) = self.hub.subscribe();
        let content = if format == "jsonl" {
            crate::export::render_jsonl(&snapshot)
        } else {
            let tasks = self.hub.tasks(true);
            if tasks.is_empty() {
                crate::export::render_markdown(&snapshot)
            } else {
                crate::export::render_markdown_with_tasks(&snapshot, &tasks)
            }
        }
        .replace(&self.config.token, "[redacted]");
        if content.len() > 45 * 1024 * 1024 {
            return tr(
                self.language(chat),
                "Файл больше 45 МБ - Telegram его не примет",
            )
            .into();
        }
        let path = std::env::temp_dir().join(format!("agentsflow-{}.{format}", now_ms()));
        let file = TemporaryCommand(path.clone());
        if std::fs::write(&path, content).is_err() {
            return tr(self.language(chat), "Не удалось подготовить файл").into();
        }
        let result: Result<Value, _> = self
            .bot
            .request_with_form_data(
                "sendDocument",
                json!({"chat_id":chat,"caption":tr(self.language(chat), "Экспорт сессии")}),
                vec![("document", path)],
            )
            .await;
        drop(file);
        if result.is_ok_and(|v| v.get("ok").and_then(Value::as_bool) == Some(true)) {
            tr(self.language(chat), "Файл отправлен").into()
        } else {
            tr(self.language(chat), "Не удалось отправить файл").into()
        }
    }

    // ---------- ввод текста ----------
    pub(super) async fn process_input(&mut self, chat: i64, text: &str) {
        let Some(input) = self.inputs.remove(&chat) else {
            return;
        };
        if input.expires <= tokio::time::Instant::now() {
            self.queue(chat, tr(self.language(chat), "Время ввода истекло"), None);
            return;
        }
        let text = text.trim();
        if text.is_empty() || text.chars().count() > 8000 {
            self.inputs.insert(chat, input);
            self.queue(
                chat,
                tr(self.language(chat), "Введите текст длиной до 8000 символов"),
                None,
            );
            return;
        }
        let message = input.message;
        match input.kind {
            InputKind::NewTask => {
                self.create_task_from(chat, None, text).await;
                if self.retry_update {
                    self.inputs.insert(chat, input);
                }
            }
            InputKind::ReturnNote(id) => {
                let returned = self
                    .control
                    .as_ref()
                    .and_then(|c| c.runs.clone())
                    .map(|runs| runs.owner_return(&id, text));
                let flash = match returned {
                    Some(Ok(_)) => tr(
                        self.language(chat),
                        "✔ Вернул с замечанием, задача в очереди",
                    )
                    .to_owned(),
                    Some(Err(error)) => error,
                    None => {
                        tr(self.language(chat), "Доступно только в режиме serve --home").to_owned()
                    }
                };
                self.open_task(chat, None, &id, &flash).await;
            }
            InputKind::Answer(id) => {
                let answered = self
                    .control
                    .as_ref()
                    .and_then(|c| c.runs.clone())
                    .map(|runs| runs.answer(&id, text));
                let flash = match answered {
                    Some(Ok(task)) => match task.work.map(|w| w.state) {
                        Some(agentsflow_events::WorkState::Queued) => {
                            tr(self.language(chat), "✔ Ответ записан, задача в очереди").to_owned()
                        }
                        _ => tr(self.language(chat), "✔ Ответ записан").to_owned(),
                    },
                    Some(Err(error)) => error,
                    None => tr(
                        self.language(chat),
                        "Ответы доступны только в режиме serve --home",
                    )
                    .to_owned(),
                };
                self.open_task(chat, None, &id, &flash).await;
            }
            InputKind::EditTitle(id) => {
                let patch = TaskPatch {
                    title: Some(text.to_owned()),
                    ..TaskPatch::default()
                };
                let flash = match self.hub.update_task(AgentId::orchestrator(), &id, patch) {
                    Ok(_) => tr(self.language(chat), "✔ Название изменено").to_owned(),
                    Err(error) => task_error_text(&error, self.language(chat)),
                };
                self.open_task(chat, None, &id, &flash).await;
            }
            InputKind::EditDescription(id) => {
                let patch = TaskPatch {
                    description: Some(text.to_owned()),
                    ..TaskPatch::default()
                };
                let flash = match self.hub.update_task(AgentId::orchestrator(), &id, patch) {
                    Ok(_) => tr(self.language(chat), "✔ Описание изменено").to_owned(),
                    Err(error) => task_error_text(&error, self.language(chat)),
                };
                self.open_task(chat, None, &id, &flash).await;
            }
            InputKind::MailReply(thread) => {
                let Some(found) = self.threads().into_iter().find(|t| t.id == thread) else {
                    self.queue(chat, tr(self.language(chat), "Такой переписки нет"), None);
                    return;
                };
                let last = found.messages.last().expect("thread has mail");
                // The orchestrator's letters come from a name nobody reads mail
                // under: the reply must reach the task or the orchestrator itself.
                let letter = found
                    .messages
                    .iter()
                    .rev()
                    .find(|mail| mail.from.as_str() == crate::orchestrator::FROM)
                    .map(|mail| mail.body.clone());
                if let Some(letter) = letter {
                    self.reply_to_orchestrator(chat, &found.subject, &letter, text)
                        .await;
                    return;
                }
                let to = if last.from == AgentId::orchestrator() {
                    last.to.clone()
                } else {
                    last.from.clone()
                };
                let subject = if found.subject.starts_with("Re: ") {
                    found.subject.clone()
                } else {
                    format!("Re: {}", found.subject)
                };
                self.send_mail_text(chat, to, &subject, text, Some(thread))
                    .await;
            }
            InputKind::MailNew(to) => {
                let Some((subject, body)) = text.split_once('|') else {
                    self.inputs.insert(
                        chat,
                        Input {
                            kind: InputKind::MailNew(to),
                            expires: input.expires,
                            message,
                        },
                    );
                    self.queue(
                        chat,
                        tr(self.language(chat), "Формат: тема | текст письма"),
                        None,
                    );
                    return;
                };
                self.send_mail_text(chat, to, subject, body, None).await;
            }
            InputKind::WorkflowTask(index) => {
                self.confirm_workflow(chat, message, index, text.to_owned())
                    .await
            }
            InputKind::WorkflowConfirm(..) => {
                self.inputs.insert(chat, input);
            }
        }
    }

    // ---------- команды и кнопки ----------
    pub(super) async fn handle_command(&mut self, chat: i64, raw: &str) -> bool {
        let (command, rest) = match raw {
            "📋 Доска" | "📋 Board" => ("/board", ""),
            "✉ Почта" | "✉ Mail" => ("/mail", ""),
            _ => raw
                .split_once(char::is_whitespace)
                .map_or((raw, ""), |(c, r)| (c, r.trim())),
        };
        let command = command.split('@').next().unwrap_or("");
        match command {
            "/board" => self.open_board(chat, None, 9, 0).await,
            "/files" => self.open_results(chat, None, 0).await,
            "/task" => {
                if rest.is_empty() {
                    self.prompt_input(
                        chat,
                        None,
                        InputKind::NewTask,
                        tr(self.language(chat), "Как назвать задачу? Следующее сообщение станет названием. Можно: название | описание"),
                        "s:b:9:0",
                    )
                    .await;
                } else {
                    self.create_task_from(chat, None, rest).await;
                }
            }
            "/mail" => {
                if rest.is_empty() {
                    self.open_mail(chat, None, 0).await;
                } else {
                    let (agent, tail) = rest
                        .split_once(char::is_whitespace)
                        .map_or((rest, ""), |(a, t)| (a, t.trim()));
                    let to = AgentId::from(agent);
                    match tail.split_once('|') {
                        Some((subject, body)) if self.team.get(&to).is_some() => {
                            self.send_mail_text(chat, to, subject, body, None).await
                        }
                        _ => self.queue(
                            chat,
                            tr(
                                self.language(chat),
                                "Формат: /mail <агент> <тема> | <текст>",
                            ),
                            None,
                        ),
                    }
                }
            }
            "/rules" => self.open_rules(chat, None, "").await,
            "/spend" => self.open_spend(chat, None, "").await,
            "/mentor" => self.open_mentor(chat, None, "").await,
            "/schedules" => self.open_schedules(chat, None, "").await,
            "/run" => self.open_workflows(chat, None).await,
            "/stats" => self.open_stats(chat, None).await,
            "/log" => {
                let mut words = rest.split_whitespace();
                let agent = words.next().map(AgentId::from);
                let size = words.next().and_then(|n| n.parse().ok()).unwrap_or(10);
                match agent.filter(|a| self.team.get(a).is_some()) {
                    Some(agent) => self.open_log(chat, None, &agent, 0, size).await,
                    None if rest.is_empty() => self.open_log_picker(chat, None).await,
                    None => self.queue(chat, tr(self.language(chat), "Нет такого агента"), None),
                }
            }
            "/export" => {
                if rest.is_empty() {
                    self.open_export(chat, None).await;
                } else {
                    let flash = self.export(chat, None, rest, false).await;
                    if !flash.is_empty() {
                        self.queue(chat, &flash, None);
                    }
                }
            }
            _ => return false,
        }
        true
    }
    pub(super) async fn route(&mut self, chat: i64, message: Option<i64>, data: &str) -> String {
        self.drafts.remove(&chat);
        let pending_confirm = match self.inputs.remove(&chat) {
            Some(Input {
                kind: InputKind::WorkflowConfirm(index, task),
                ..
            }) => Some((index, task)),
            _ => None,
        };
        let parts: Vec<&str> = data.split(':').collect();
        let arg = |i: usize| parts.get(i).copied().unwrap_or("");
        let number = |i: usize| arg(i).parse::<usize>().ok();
        let mut flash = String::new();
        match arg(1) {
            "proj" => {
                let control = self.control.as_ref().and_then(|c| c.projects.clone());
                if let Some(control) = control.filter(|c| c.enabled()) {
                    match control.list() {
                        Ok(list) => {
                            if let Some(index) = number(2) {
                                let old = self.project_lists.get(&chat).and_then(|paths| paths.get(index));
                                if let Some(project) = list.get(index).filter(|p| Some(&p.path) == old) {
                                    let text = i18n::render(self.language(chat), "Перезапустить команду в проекте {project}? Незавершённая работа должна быть остановлена.", &[("project", &self.safe(&project.name, 200))]);
                                    self.show(chat, message, text, vec![vec![button(tr(self.language(chat), "Да, сменить"), format!("s:projgo:{index}")), button(tr(self.language(chat), "Отмена"), "s:proj")]]).await;
                                } else { flash = tr(self.language(chat), "Список изменился, откройте его заново").into(); }
                            } else {
                                self.project_lists.insert(chat, list.iter().map(|p| p.path.clone()).collect());
                                let mut rows: Vec<_> = list.iter().enumerate().map(|(i, p)| vec![button(&format!("{}{}", if p.current { "● " } else { "" }, p.name), format!("s:proj:{i}"))]).collect();
                                rows.push(vec![button(tr(self.language(chat), "← Назад"), "s:more")]);
                                self.show(chat, message, tr(self.language(chat), "<b>📁 Проекты</b>").into(), rows).await;
                            }
                        }
                        Err(_) => flash = tr(self.language(chat), "Не удалось прочитать проекты").into(),
                    }
                }
            }
            "projgo" => {
                if let Some(control) = self.control.as_ref().and_then(|c| c.projects.clone()) {
                    let index = number(2).unwrap_or(usize::MAX);
                    let list = control.list().unwrap_or_default();
                    let old = self.project_lists.get(&chat).and_then(|paths| paths.get(index));
                    if let Some(project) = list.get(index).filter(|p| Some(&p.path) == old) {
                        flash = match control.prepare(&project.path) {
                            Ok(Some(ticket)) => { self.pending_switch = Some(ticket); tr(self.language(chat), "Команда перезапускается").into() },
                            Ok(None) => tr(self.language(chat), "Проект уже выбран").into(),
                            Err(crate::projects::SwitchError::Busy) => tr(self.language(chat), "Сначала остановите работу агентов").into(),
                            Err(crate::projects::SwitchError::Unknown) => tr(self.language(chat), "Список изменился, откройте его заново").into(),
                            Err(crate::projects::SwitchError::Unavailable) => tr(self.language(chat), "Не удалось сменить проект").into(),
                        };
                    } else { flash = tr(self.language(chat), "Список изменился, откройте его заново").into(); }
                }
            }
            "more" => self.open_more(chat, message).await,
            "team" => self.open_team(chat, None, message).await,
            "help" => self.queue(chat, &help_text(self.language(chat)), None),
            "b" => {
                self.open_board(chat, message, number(2).unwrap_or(9), number(3).unwrap_or(0))
                    .await
            }
            "t" => self.open_task(chat, message, arg(2), "").await,
            "nt" => {
                self.prompt_input(
                    chat,
                    message,
                    InputKind::NewTask,
                    tr(self.language(chat), "Как назвать задачу? Следующее сообщение станет названием. Можно: название | описание"),
                    "s:b:9:0",
                )
                .await
            }
            "ta" => flash = self.task_action(chat, message, arg(2), arg(3)).await,
            "fo" => {
                flash = self
                    .open_reader(
                        chat,
                        message,
                        arg(2),
                        number(3).unwrap_or(0),
                        number(4).unwrap_or(0),
                    )
                    .await
            }
            "fl" => {
                flash = self
                    .open_files(chat, message, arg(2), number(3).unwrap_or(0))
                    .await
            }
            "fd" => flash = self.send_file(chat, arg(2), number(3).unwrap_or(0)),
            "dv" => flash = self.send_diff(chat, arg(2)).await,
            "fr" => self.open_results(chat, message, number(2).unwrap_or(0)).await,
            "fx" => {
                flash = self.cancel_files(chat);
                if let Some(message) = message {
                    self.show(chat, Some(message), tr(self.language(chat), "📎 Файлы убраны").into(), Vec::new())
                        .await;
                }
            }
            "rules" => self.open_rules(chat, message, "").await,
            "sp" => self.open_spend(chat, message, "").await,
            "mtr" => {
                if let Some(runs) = self.control.as_ref().and_then(|c| c.runs.clone()) {
                    flash = match crate::mentor::save(&runs.home().root, arg(2)) {
                        Ok(()) => match crate::mentor::preset(arg(2)) {
                            Some(preset) => i18n::render(self.language(chat), "✔ Наставник: {title}", &[("title", preset.title)]),
                            None => tr(self.language(chat), "✔ Наставник выключен").to_owned(),
                        },
                        Err(error) => format!("{error:#}"),
                    };
                    self.open_mentor(chat, message, &flash).await;
                }
            }
            "sch" => self.open_schedules(chat, message, "").await,
            "sc" => {
                if let Some(runs) = self.control.as_ref().and_then(|c| c.runs.clone()) {
                    flash = match arg(3) {
                        "p" => runs.pause_schedule(arg(2), true).map(|()| tr(self.language(chat), "⏸ На паузе").to_owned()),
                        "r" => runs.pause_schedule(arg(2), false).map(|()| tr(self.language(chat), "▶ Снова по расписанию").to_owned()),
                        _ => runs
                            .run_schedule(arg(2))
                            .map(|task| i18n::render(self.language(chat), "⚡ Задача «{title}» в очереди", &[("title", &task.title)])),
                    }
                    .unwrap_or_else(|error| error);
                    self.open_schedules(chat, message, &flash).await;
                }
            }
            "spr" => {
                if let Some(runs) = self.control.as_ref().and_then(|c| c.runs.clone()) {
                    flash = match runs.raise_month_limit(arg(2)) {
                        Ok((old, new)) => i18n::render(self.language(chat), "✔ Лимит {department}: ${old} → ${new}", &[("department", arg(2)), ("old", &format!("{old:.2}")), ("new", &format!("{new:.2}"))]),
                        Err(error) => error,
                    };
                    self.open_spend(chat, message, &flash).await;
                }
            }
            "rl" | "rv" => {
                if let Some(runs) = self.control.as_ref().and_then(|c| c.runs.clone()) {
                    flash = match (parts[1], arg(4)) {
                        ("rv", _) => runs
                            .revert_rule(arg(2))
                            .map(|rule| i18n::render(self.language(chat), "↩ Правило отменено: {subject}", &[("subject", &rule.subject)])),
                        (_, "a") => runs
                            .approve_rule(arg(2), arg(3))
                            .map(|rule| i18n::render(self.language(chat), "✔ Добавлено: {subject}", &[("subject", &rule.subject)])),
                        _ => runs
                            .reject_rule(arg(2), arg(3))
                            .map(|()| tr(self.language(chat), "✖ Отклонено, больше не предложат").to_owned()),
                    }
                    .unwrap_or_else(|error| error);
                    self.open_rules(chat, message, &flash).await;
                }
            }
            "ts" => {
                let status = number(3).and_then(|i| STATUSES.get(i)).cloned();
                if let Some(status) = status {
                    let patch = TaskPatch {
                        status: Some(status),
                        ..TaskPatch::default()
                    };
                    flash = match self.hub.update_task(AgentId::orchestrator(), arg(2), patch) {
                        Ok(_) => tr(self.language(chat), "Статус изменён").into(),
                        Err(error) => task_error_text(&error, self.language(chat)),
                    };
                }
                self.open_task(chat, message, arg(2), &flash).await;
            }
            "tu" => {
                let assignee = if arg(3) == "-" {
                    Some(None)
                } else {
                    number(3)
                        .and_then(|i| self.team.members.get(i))
                        .map(|m| Some(m.id.clone()))
                };
                if let Some(assignee) = assignee {
                    let patch = TaskPatch {
                        assignee: Some(assignee),
                        ..TaskPatch::default()
                    };
                    flash = match self.hub.update_task(AgentId::orchestrator(), arg(2), patch) {
                        Ok(_) => tr(self.language(chat), "Исполнитель изменён").into(),
                        Err(error) => task_error_text(&error, self.language(chat)),
                    };
                }
                self.open_task(chat, message, arg(2), &flash).await;
            }
            "m" => self.open_mail(chat, message, number(2).unwrap_or(0)).await,
            "mt" => {
                self.open_thread(chat, message, arg(2), number(3).unwrap_or(0))
                    .await
            }
            "mr" => {
                self.prompt_input(
                    chat,
                    message,
                    InputKind::MailReply(arg(2).to_owned()),
                    tr(self.language(chat), "Что ответить? Следующее сообщение уйдёт в эту переписку."),
                    &format!("s:mt:{}:0", arg(2)),
                )
                .await
            }
            "mn" => match number(2).and_then(|i| self.team.members.get(i)) {
                Some(member) => {
                    let id = member.id.clone();
                    self.prompt_input(
                        chat,
                        message,
                        InputKind::MailNew(id.clone()),
                        &i18n::render(self.language(chat), "Письмо для {agent}. Напишите одним сообщением: тема | текст", &[("agent", &self.safe(id.as_str(), 40))]),
                        "s:m:0",
                    )
                    .await
                }
                None => {
                    let buttons: Vec<Value> = self
                        .team
                        .members
                        .iter()
                        .enumerate()
                        .map(|(i, m)| button(m.id.as_str(), format!("s:mn:{i}")))
                        .collect();
                    let mut rows: Vec<Vec<Value>> =
                        buttons.chunks(2).map(<[Value]>::to_vec).collect();
                    rows.push(vec![button(tr(self.language(chat), "← Назад"), "s:m:0")]);
                    self.show(chat, message, tr(self.language(chat), "Кому написать?").into(), rows).await;
                }
            },
            "w" => self.open_workflows(chat, message).await,
            "ws" => {
                if let Some(index) = number(2).filter(|i| {
                    self.control.as_ref().is_some_and(|c| *i < c.specs.len())
                }) {
                    self.prompt_input(
                        chat,
                        message,
                        InputKind::WorkflowTask(index),
                        tr(self.language(chat), "Что поручить команде? Следующее сообщение станет задачей для workflow."),
                        "s:w",
                    )
                    .await;
                }
            }
            "wy" => match pending_confirm {
                Some((index, task)) => flash = self.run_workflow(chat, message, index, task).await,
                None => flash = tr(self.language(chat), "Запрос устарел").into(),
            },
            "wx" => {
                flash = match self.control.as_ref().map(|c| c.manager.stop()) {
                    Some(true) => tr(self.language(chat), "Останавливаю").into(),
                    _ => tr(self.language(chat), "Сейчас ничего не запущено").into(),
                }
            }
            "st" => self.open_stats(chat, message).await,
            "lg" => self.open_log_picker(chat, message).await,
            "l" => {
                if let Some(agent) = number(2)
                    .and_then(|i| self.team.members.get(i))
                    .map(|m| m.id.clone())
                {
                    self.open_log(
                        chat,
                        message,
                        &agent,
                        number(3).unwrap_or(0),
                        number(4).unwrap_or(10),
                    )
                    .await;
                }
            }
            "ex" if arg(2).is_empty() => self.open_export(chat, message).await,
            "ex" => flash = self.export(chat, message, arg(2), false).await,
            "exy" => flash = self.export(chat, message, arg(2), true).await,
            _ => {}
        }
        flash
    }
}

/// The only task with an open question that a letter names, by id or title.
fn asked_in(letter: &str, tasks: &[TaskSnapshot]) -> Option<String> {
    let mut named = tasks.iter().filter(|task| {
        let open = task
            .work
            .as_ref()
            .is_some_and(|work| work.questions.iter().any(|q| q.answer.is_none()));
        open && (letter.contains(&task.id) || letter.contains(&task.title))
    });
    let first = named.next()?;
    named.next().is_none().then(|| first.id.clone())
}

#[cfg(test)]
mod tests;
