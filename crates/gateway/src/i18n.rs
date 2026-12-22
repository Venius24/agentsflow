use std::sync::atomic::{AtomicU8, Ordering};

mod files_en;
mod screens_en;
pub(crate) mod templates_en;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Lang {
    Ru,
    En,
}

// Zero means no override; the environment remains the process default.
static OVERRIDE: AtomicU8 = AtomicU8::new(0);

pub(crate) fn default_lang() -> Lang {
    match OVERRIDE.load(Ordering::Relaxed) {
        1 => Lang::Ru,
        2 => Lang::En,
        _ => match std::env::var("AGENTSFLOW_LANG").as_deref() {
            Ok("en") => Lang::En,
            Ok("ru") => Lang::Ru,
            _ => system_lang(),
        },
    }
}

/// Russian when the system lists Russian among its languages, else English.
/// The page does the same with the browser's language.
#[cfg(not(test))]
fn system_lang() -> Lang {
    static SYSTEM: std::sync::OnceLock<Lang> = std::sync::OnceLock::new();
    *SYSTEM.get_or_init(|| from_locales(sys_locale::get_locales()))
}

/// The unit tests check the Russian texts on any machine.
#[cfg(test)]
fn system_lang() -> Lang {
    Lang::Ru
}

fn from_locales(locales: impl Iterator<Item = String>) -> Lang {
    let russian = |locale: String| {
        let locale = locale.to_ascii_lowercase();
        locale == "ru" || locale.starts_with("ru-") || locale.starts_with("ru_")
    };
    if locales.into_iter().any(russian) {
        Lang::Ru
    } else {
        Lang::En
    }
}

/// One text in the process language: the console, the log, errors of the API,
/// notices to the owner and the prompts the gateway writes for the agents.
pub(crate) fn say(ru: &'static str, en: &'static str) -> &'static str {
    match default_lang() {
        Lang::Ru => ru,
        Lang::En => en,
    }
}

/// `format!` with a Russian and an English template over the same values.
macro_rules! sayf {
    ($ru:literal, $en:literal $(,)?) => {
        match $crate::i18n::default_lang() {
            $crate::i18n::Lang::Ru => format!($ru),
            $crate::i18n::Lang::En => format!($en),
        }
    };
    ($ru:literal, $en:literal, $($arg:tt)+) => {
        match $crate::i18n::default_lang() {
            $crate::i18n::Lang::Ru => format!($ru, $($arg)+),
            $crate::i18n::Lang::En => format!($en, $($arg)+),
        }
    };
}
pub(crate) use sayf;

#[allow(dead_code)]
pub(crate) fn set_default(lang: Lang) {
    OVERRIDE.store(
        match lang {
            Lang::Ru => 1,
            Lang::En => 2,
        },
        Ordering::Relaxed,
    );
}

const ENGLISH: &[(&str, &str)] = &[
    ("вчера {time}", "yesterday {time}"),
    ("Язык", "Language"),
    ("Язык: русский", "Language: English"),
    ("👥 Команда", "👥 Team"),
    ("🔐 Запросы", "🔐 Requests"),
    ("📋 Доска", "📋 Board"),
    ("✉ Почта", "✉ Mail"),
    ("⚙ Ещё", "⚙ More"),
    ("⛔ Отклонить", "⛔ Deny"),
    ("Разрешить всё равно…", "Allow anyway…"),
    ("✅ Разрешить", "✅ Allow"),
    ("Показать полностью", "Show in full"),
    ("<b>⚙ Ещё</b>", "<b>⚙ More</b>"),
    ("🔔 Звук", "🔔 Unmute"),
    ("🔕 Тишина", "🔕 Mute"),
    ("📊 Статистика", "📊 Statistics"),
    ("⚙ Запуск workflow", "⚙ Run workflow"),
    ("📜 Что делал агент", "📜 Agent activity"),
    ("⬇ Экспорт", "⬇ Export"),
    ("ℹ Помощь", "ℹ Help"),
    ("← Назад", "← Back"),
    ("Команда", "Team"),
    ("Запросы на разрешение", "Permission requests"),
    ("Доска задач", "Task board"),
    ("Новая задача", "New task"),
    ("Результаты и файлы задач", "Task results and files"),
    (
        "Наставник: сильная модель ведёт задачи",
        "Mentor: a strong model leads tasks",
    ),
    ("Почта", "Mail"),
    ("Написать агенту", "Message an agent"),
    ("Карточка агента", "Agent card"),
    ("Остановить агента", "Stop an agent"),
    ("Запустить workflow", "Run workflow"),
    ("Статистика", "Statistics"),
    ("Что делал агент", "Agent activity"),
    ("Экспорт переписки", "Export conversation"),
    ("Тишина", "Mute"),
    ("Включить звук", "Unmute"),
    ("Состояние команды", "Team status"),
    ("Другие действия", "More actions"),
    ("Помощь", "Help"),
    (
        "Отправка заданий из Telegram выключена владельцем",
        "The owner disabled tasks from Telegram",
    ),
    ("Задание устарело", "Task request expired"),
    ("Время ввода истекло", "Input timed out"),
    ("Нет такого агента", "Agent not found"),
    ("Не удалось остановить агента", "Could not stop agent"),
    ("Агент не остановился", "Agent did not stop"),
    ("Не удалось передать задание", "Could not send task"),
    ("Да, отправить", "Yes, send"),
    ("Отмена", "Cancel"),
    ("⏹ Остановить и отправить", "⏹ Stop and send"),
    ("нет доступа", "Access denied"),
    ("Отменено", "Cancelled"),
    (
        "Экран устарел - открыл заново",
        "Screen expired; opened again",
    ),
    ("Не удалось сохранить язык", "Could not save language"),
    ("Нет задач", "No tasks"),
    ("запрос недоступен", "Request unavailable"),
    ("уже решено", "Already resolved"),
    (
        "Точно разрешить опасную команду?",
        "Allow the dangerous command?",
    ),
    ("✅ Да, разрешить", "✅ Yes, allow"),
    ("← Нет", "← No"),
    ("Запрос остаётся открытым", "Request remains open"),
    (
        "Подтвердите опасную команду",
        "Confirm the dangerous command",
    ),
    ("разрешено", "allowed"),
    ("отклонено", "denied"),
    (
        "Введите текст задания длиной до 8000 символов",
        "Enter a task of up to 8000 characters",
    ),
    (
        "Сообщение длиннее 8000 символов",
        "Message exceeds 8000 characters",
    ),
    (
        "Сообщение обрезано до 16 КиБ.",
        "Message truncated to 16 KiB.",
    ),
    (
        "Очередь команд заполнена. Повторите позже.",
        "The command queue is full. Try again later.",
    ),
    ("🧭 Принял, разбираю…", "🧭 Got it, working on it…"),
    (
        "Укажите имя агента и текст задания",
        "Enter the agent name and task",
    ),
    (
        "Укажите агента и задание: /ask <имя> <текст>",
        "Enter an agent and task: /ask <name> <text>",
    ),
    ("Тишина включена", "Muted"),
    ("Звук включён", "Unmuted"),
    (
        "Ничего не ждёт вашего решения ✔",
        "Nothing needs your decision ✔",
    ),
    ("остановлено", "stopped"),
    ("не занят", "not busy"),
    ("не удалось остановить", "could not stop"),
    ("нет такого агента", "agent not found"),
    ("Используйте /help", "Use /help"),
    (
        "⚠ У {agent} режим BYPASS: его команды выполняются без запросов и без песочницы. Отправить?",
        "⚠ {agent} uses BYPASS: commands run without permission requests or a sandbox. Send?",
    ),
    ("{agent} сейчас занят.", "{agent} is busy."),
    ("✔ Передано {agent}", "✔ Sent to {agent}"),
    (
        "Что передать {agent}? Следующее сообщение уйдёт ему как задание.",
        "What should {agent} do? Your next message will be sent as a task.",
    ),
    ("Не получилось: {error}", "Could not complete: {error}"),
    (
        "Ожидают вашего решения (карточки присланы выше):\n{list}",
        "Awaiting your decision (cards are above):\n{list}",
    ),
    ("🔴 ошибка", "🔴 error"),
    ("🟡 ждёт вас", "🟡 needs you"),
    ("🟢 работает", "🟢 working"),
    ("⚪ свободен", "⚪ idle"),
    ("⚡ авто", "⚡ auto"),
    ("🧠 умный", "🧠 smart"),
    (
        "<b>⚠ BYPASS</b> (без запросов и песочницы)",
        "<b>⚠ BYPASS</b> (no requests or sandbox)",
    ),
    ("✋ спрашивает", "✋ asks"),
    ("по умолчанию", "default"),
    ("включена", "on"),
    ("выключена", "off"),
    ("\n\nПоследнее:", "\n\nRecent:"),
    ("💬 Написать", "💬 Message"),
    ("📋 Его задачи", "📋 Agent tasks"),
    ("⏹ Стоп", "⏹ Stop"),
    ("🔄 Перезапустить", "🔄 Restart"),
    ("<b>👥 Команда</b>", "<b>👥 Team</b>"),
    ("▸ работает над запросом", "▸ working on a request"),
    ("🔄 Обновить", "🔄 Refresh"),
    ("<b>🔐 Запросы</b>", "<b>🔐 Requests</b>"),
    (
        "Ничего не ждёт вашего решения ✔",
        "Nothing needs your decision ✔",
    ),
    ("\n🔴 ошибка: {error}", "\n🔴 error: {error}"),
    (
        "\n🟡 ждёт вас: {count} запросов",
        "\n🟡 needs you: {count} requests",
    ),
    ("Показать: {agent}", "Show: {agent}"),
    (
        "⚠️ <b>Опасная команда</b> · {safe_agent}\nПравило: <code>{rule}</code> - {reason}\n<pre>{short}</pre>",
        "⚠️ <b>Dangerous command</b> · {safe_agent}\nRule: <code>{rule}</code> - {reason}\n<pre>{short}</pre>",
    ),
    (
        "🔐 <b>{safe_agent}</b> просит разрешение\nКоманда в терминале:\n<pre>{short}</pre>",
        "🔐 <b>{safe_agent}</b> requests permission\nTerminal command:\n<pre>{short}</pre>",
    ),
    (
        "🔐 <b>{safe_agent}</b> просит разрешение\n{tool}: <code>{short}</code>",
        "🔐 <b>{safe_agent}</b> requests permission\n{tool}: <code>{short}</code>",
    ),
    ("⏹ Ход остановлен", "⏹ Turn stopped"),
    ("🛡 Отклонено guard: {rule}", "🛡 Denied by guard: {rule}"),
    ("✅ Разрешено на странице", "✅ Allowed on the page"),
    ("⛔ Отклонено на странице", "⛔ Denied on the page"),
    ("Запрос закрыт", "Request closed"),
    ("✅ Разрешено вами", "✅ Allowed by you"),
    ("⛔ Отклонено вами", "⛔ Denied by you"),
    (
        "⚠️ guard остановил <b>{agent}</b>: <code>{command}</code> ({reason})",
        "⚠️ guard stopped <b>{agent}</b>: <code>{command}</code> ({reason})",
    ),
    ("Открыть письмо", "Open mail"),
    ("💰 Расходы", "💰 Spend"),
    (
        "предлагает факт в вашу память проекта",
        "proposes a fact for your project memory",
    ),
    ("✅ В память", "✅ Save to memory"),
    ("предлагает правило", "proposes a rule"),
    ("✅ Добавить", "✅ Add"),
    ("✖ Отклонить", "✖ Deny"),
    ("✅ Опубликовать", "✅ Publish"),
    ("✖ Не нужно", "✖ No need"),
    ("Открыть", "Open"),
    ("🔁 Ещё круг", "🔁 Another round"),
    ("🗄 Закрыть", "🗄 Close"),
    ("✍ С замечанием", "✍ Return with note"),
    ("✅ Создать отдел", "✅ Create department"),
    ("В общий отдел", "Use general department"),
    ("✍ Ответить", "✍ Reply"),
    (
        "уйдёт наружу, нужна ваша приёмка",
        "external result, your acceptance is required",
    ),
    ("на приёмке", "awaiting acceptance"),
    ("✅ Принять", "✅ Accept"),
    ("⏳ Подождать ещё", "⏳ Wait longer"),
    ("🔁 Перезапустить шаг", "🔁 Restart step"),
    ("🛑 Остановить", "🛑 Stop"),
    ("без причины", "no reason given"),
    ("исполнитель", "agent"),
    (
        "✉ <b>{from}</b> → вам: <i>{subject}</i>\n{text}",
        "✉ <b>{from}</b> → you: <i>{subject}</i>\n{text}",
    ),
    (
        "💬 «{title}»: опубликовать комментарий?\n{target}\n\n{draft}",
        "💬 “{title}”: publish comment?\n{target}\n\n{draft}",
    ),
    (
        "🏢 Оркестратор предлагает отдел <b>{name}</b> (<code>{pid}</code>): {about}\n\nДля задачи «{title}».",
        "🏢 Orchestrator proposes department <b>{name}</b> (<code>{pid}</code>): {about}\n\nFor task “{title}”.",
    ),
    (
        "🔇 <b>{dept}</b>: «{title}» молчит. Что делать с запуском?",
        "🔇 <b>{dept}</b>: “{title}” is silent. What should happen to the run?",
    ),
    (
        "⏸ <b>{dept}</b>: «{title}» прерван перезапуском сервера на шаге {step}. Что делать с запуском?",
        "⏸ <b>{dept}</b>: “{title}” was cut off by a server restart at step {step}. What should happen to the run?",
    ),
    (
        "🧱 <b>{dept}</b>: «{title}» застряла: {reason}\n\n{summary}",
        "🧱 <b>{dept}</b>: “{title}” is stuck: {reason}\n\n{summary}",
    ),
    (
        "👀 <b>{who}</b> сдал задачу «{title}» на проверку",
        "👀 <b>{who}</b> submitted task “{title}” for review",
    ),
    (
        "🧱 <b>{who}</b>: задача «{title}» застряла",
        "🧱 <b>{who}</b>: task “{title}” is stuck",
    ),
    (
        "🔁 Workflow «{name}»: завершён",
        "🔁 Workflow “{name}”: finished",
    ),
    (
        "⏹ Workflow «{name}»: остановлен",
        "⏹ Workflow “{name}”: stopped",
    ),
    (
        "❌ Workflow «{name}»: с ошибкой: {detail}",
        "❌ Workflow “{name}”: failed: {detail}",
    ),
    (
        "❓ <b>{dept}</b>: «{title}» ждёт ответа\n\n{questions}",
        "❓ <b>{dept}</b>: “{title}” is waiting for an answer\n\n{questions}",
    ),
    (
        "👀 <b>{dept}</b>: «{title}» готово, {who} · {spent}\n\n{summary}",
        "👀 <b>{dept}</b>: “{title}” is ready, {who} · {spent}\n\n{summary}",
    ),
    (
        "✅ <b>{dept}</b>: «{title}» готово · {spent}\n\n{summary}",
        "✅ <b>{dept}</b>: “{title}” is ready · {spent}\n\n{summary}",
    ),
    (
        "❌ <b>{agent}</b>: ход завершился ошибкой",
        "❌ <b>{agent}</b>: turn failed",
    ),
    (
        "✔ <b>{agent}</b> закончил за {minutes} мин {seconds} с",
        "✔ <b>{agent}</b> finished in {minutes} min {seconds} sec",
    ),
    ("… ещё {count} событий", "… {count} more events"),
    ("📁 Проект: {name}", "📁 Project: {name}"),
    (
        "📁 Проект: {name}. Команда перезапущена.",
        "📁 Project: {name}. Team restarted.",
    ),
    ("(пусто)", "(empty)"),
    ("🌐 Прокси: {url}", "🌐 Proxy: {url}"),
    (
        "{cost} · {input} → {output} токенов",
        "{cost} · {input} → {output} tokens",
    ),
];

pub(crate) fn tr(lang: Lang, ru: &'static str) -> &'static str {
    if lang == Lang::En {
        ENGLISH
            .iter()
            .chain(screens_en::TABLE)
            .chain(files_en::TABLE)
            .find(|(key, _)| *key == ru)
            .map_or(ru, |(_, value)| *value)
    } else {
        ru
    }
}

/// Insert named values without interpreting placeholders in the supplied data.
pub(crate) fn render(lang: Lang, ru: &'static str, values: &[(&str, &str)]) -> String {
    let template = tr(lang, ru);
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start + 1..].find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let end = start + 1 + end;
        let name = &rest[start + 1..end];
        if let Some((_, value)) = values.iter().find(|(key, _)| *key == name) {
            out.push_str(value);
        } else {
            out.push_str(&rest[start..=end]);
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

#[allow(dead_code)]
pub(crate) fn plural<'a>(lang: Lang, n: u64, ru: [&'a str; 3], en: [&'a str; 2]) -> &'a str {
    match lang {
        Lang::En => en[usize::from(n != 1)],
        Lang::Ru if n % 10 == 1 && n % 100 != 11 => ru[0],
        Lang::Ru if (2..=4).contains(&(n % 10)) && !(12..=14).contains(&(n % 100)) => ru[1],
        Lang::Ru => ru[2],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_literal_translation_key_has_an_english_entry() {
        let files = [
            ("telegram.rs", include_str!("telegram.rs")),
            ("screens.rs", include_str!("telegram/screens.rs")),
            ("files.rs", include_str!("telegram/files.rs")),
            ("reader.rs", include_str!("telegram/reader.rs")),
        ];
        for (name, source) in files {
            let source = source
                .split("#[cfg(test)]\nmod tests")
                .next()
                .unwrap_or(source);
            for (offset, _) in source
                .match_indices("tr(")
                .chain(source.match_indices("render("))
            {
                let before = source[..offset].chars().next_back();
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                    continue;
                }
                let rest = &source[offset..];
                let mut chars = rest.char_indices().peekable();
                let mut depth = 0_i32;
                'scan: while let Some((start, c)) = chars.next() {
                    match c {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        '"' => {
                            let mut escaped = false;
                            for (end, ch) in chars.by_ref() {
                                if ch == '"' && !escaped {
                                    let literal = &rest[start..=end];
                                    if depth == 1
                                        && let Ok(key) = serde_json::from_str::<String>(literal)
                                    {
                                        if key.chars().any(|ch| {
                                            ('А'..='я').contains(&ch) || ch == 'ё' || ch == 'Ё'
                                        }) {
                                            assert!(
                                                ENGLISH
                                                    .iter()
                                                    .chain(screens_en::TABLE)
                                                    .chain(files_en::TABLE)
                                                    .any(|(ru, _)| *ru == key),
                                                "missing English key in {name}: {key:?}; call: {}",
                                                rest.chars()
                                                    .take(140)
                                                    .collect::<String>()
                                                    .escape_debug()
                                            );
                                        }
                                        break 'scan;
                                    }
                                    break;
                                }
                                escaped = ch == '\\' && !escaped;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    #[test]
    fn translations_and_fallback() {
        assert_eq!(tr(Lang::Ru, "Язык"), "Язык");
        assert_eq!(tr(Lang::En, "Язык"), "Language");
        assert_eq!(tr(Lang::En, "unknown"), "unknown");
    }
    #[test]
    fn system_languages_choose_the_language() {
        let lang = |list: &[&str]| from_locales(list.iter().map(|l| (*l).to_owned()));
        assert_eq!(lang(&["ru-RU"]), Lang::Ru);
        assert_eq!(lang(&["en-US", "ru_RU.UTF-8"]), Lang::Ru);
        assert_eq!(lang(&["en-GB", "de-DE"]), Lang::En);
        assert_eq!(lang(&["run", "C"]), Lang::En);
        assert_eq!(lang(&[]), Lang::En);
    }
    #[test]
    fn plurals() {
        let ru = ["one-ru", "few-ru", "many-ru"];
        let en = ["one", "many"];
        for (n, expected) in [
            (1, "one-ru"),
            (2, "few-ru"),
            (5, "many-ru"),
            (11, "many-ru"),
            (21, "one-ru"),
            (112, "many-ru"),
        ] {
            assert_eq!(plural(Lang::Ru, n, ru, en), expected);
        }
        assert_eq!(plural(Lang::En, 1, ru, en), "one");
        assert_eq!(plural(Lang::En, 0, ru, en), "many");
        assert_eq!(plural(Lang::En, 2, ru, en), "many");
    }
}
