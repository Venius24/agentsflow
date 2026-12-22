use super::*;
use crate::home::NotifyConfig;
use agentsflow_events::{
    DepartmentProposal, GuardNote, Question, Risk, RunRef, TaskSnapshot, TaskStatus, WorkInfo,
};
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use std::time::Instant;

const EN: Lang = Lang::En;
/// Appears in agent output in the tests below; must never be in a payload.
const LEAK: &str = "TOP-SECRET-AGENT-OUTPUT";

fn hex_of(bytes: &[u8]) -> String {
    hex(bytes)
}

// ------------------------------------------------------------ SHA-256, HMAC

#[test]
fn sha256_matches_fips_180_4() {
    assert_eq!(
        hex_of(&sha256(b"")),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        hex_of(&sha256(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    // Two blocks: the 448-bit message of FIPS 180-4.
    assert_eq!(
        hex_of(&sha256(
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        )),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    // The padding edge: 55, 56 and 64 bytes.
    for (len, expected) in [
        (
            55,
            "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318",
        ),
        (
            56,
            "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a",
        ),
        (
            64,
            "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb",
        ),
    ] {
        assert_eq!(hex_of(&sha256(&vec![b'a'; len])), expected, "{len} bytes");
    }
    assert_eq!(
        hex_of(&sha256(&vec![b'a'; 1_000_000])),
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );
}

#[test]
fn hmac_sha256_matches_rfc_4231() {
    let case = |key: &[u8], data: &[u8]| hex_of(&hmac_sha256(key, data));
    // Case 1.
    assert_eq!(
        case(&[0x0b; 20], b"Hi There"),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    // Case 2.
    assert_eq!(
        case(b"Jefe", b"what do ya want for nothing?"),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    // Case 3.
    assert_eq!(
        case(&[0xaa; 20], &[0xdd; 50]),
        "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
    );
    // Case 4.
    let key: Vec<u8> = (1..=25).collect();
    assert_eq!(
        case(&key, &[0xcd; 50]),
        "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b"
    );
    // Case 5: the first 128 bits.
    assert_eq!(
        &case(&[0x0c; 20], b"Test With Truncation")[..32],
        "a3b6167473100ee06e0c796c2955552b"
    );
    // Cases 6 and 7: a key longer than the block is hashed first.
    assert_eq!(
        case(
            &[0xaa; 131],
            b"Test Using Larger Than Block-Size Key - Hash Key First"
        ),
        "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
    );
    assert_eq!(
        case(
            &[0xaa; 131],
            b"This is a test using a larger than block-size key and a larger than block-size data. The key needs to be hashed before being used by the HMAC algorithm."
        ),
        "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2"
    );
}

// ------------------------------------------------------------------ payloads

const KINDS: [Kind; 7] = [
    Kind::NeedsOwner,
    Kind::Result,
    Kind::Stuck,
    Kind::Error,
    Kind::TaskCreated,
    Kind::SpendWarning,
    Kind::Test,
];

fn nasty(kind: Kind) -> Notification {
    Notification::new(
        EN,
        kind,
        "Alert @here <!channel> <@U123>",
        "@everyone <!everyone> <@123> *bold* `code`\nsecond line @channel\nthird line is cut",
        1_700_000_000_000,
    )
    .department("dev @here")
    .task(
        "t1",
        "Fix *login* <!here> [x](http://evil.test) @everyone\nnext\u{7}line",
    )
    .spend(0.5)
}

#[test]
fn every_format_of_every_kind_is_valid_escaped_and_mention_proof() {
    for kind in KINDS {
        let n = nasty(kind);
        for format in ["json", "slack", "discord", "ntfy"] {
            let payload = n.payload(format);
            let body = String::from_utf8(payload.body.clone()).unwrap();
            for ping in [
                "@here",
                "@channel",
                "@everyone",
                "<@123>",
                "<@U123>",
                "<!here>",
                "<!channel>",
                "<!everyone>",
            ] {
                assert!(!body.contains(ping), "{kind:?} {format}: {ping} in {body}");
            }
            for header in &payload.headers {
                assert!(header.1.is_ascii(), "{kind:?} {format}: {header:?}");
                for ping in ["@here", "@channel", "@everyone"] {
                    assert!(!header.1.contains(ping));
                }
            }
            assert!(
                !body.contains("third line"),
                "{kind:?} {format}: two lines only"
            );
            assert!(!body.contains('\u{7}'));
            if format != "ntfy" {
                let value: serde_json::Value = serde_json::from_str(&body).unwrap();
                assert!(value.is_object());
            }
        }
    }
}

#[test]
fn json_format_is_stable() {
    let n = nasty(Kind::NeedsOwner);
    let payload = n.payload("json");
    assert_eq!(payload.content_type, "application/json");
    let value: serde_json::Value = serde_json::from_slice(&payload.body).unwrap();
    let mut keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "department",
            "event",
            "gateway_version",
            "schema",
            "spend_usd",
            "task_id",
            "task_title",
            "text",
            "timestamp",
            "timestamp_ms",
            "title"
        ]
    );
    assert_eq!(value["schema"], 1);
    assert_eq!(value["event"], "needs_owner");
    assert_eq!(value["task_id"], "t1");
    assert_eq!(value["spend_usd"], 0.5);
    assert_eq!(value["timestamp"], "2023-11-14T22:13:20Z");
    assert_eq!(value["timestamp_ms"], 1_700_000_000_000u64);
    assert_eq!(value["gateway_version"], env!("CARGO_PKG_VERSION"));
    // Unknown fields are null, never absent.
    let bare = Notification::new(EN, Kind::Result, "Done", "ok", 5).payload("json");
    let value: serde_json::Value = serde_json::from_slice(&bare.body).unwrap();
    assert!(value["department"].is_null() && value["task_id"].is_null());
    assert!(value["spend_usd"].is_null() && value["task_title"].is_null());
    for kind in KINDS {
        let value: serde_json::Value = serde_json::from_slice(
            &Notification::new(EN, kind, "t", "x", 1)
                .payload("json")
                .body,
        )
        .unwrap();
        assert_eq!(value["event"], kind.name());
    }
}

#[test]
fn slack_discord_and_ntfy_bodies() {
    let n = Notification::new(EN, Kind::Result, "Task done", "The result is saved.", 1)
        .department("dev")
        .task("t1", "Fix *login* <!here> & co")
        .spend(0.5);
    let slack: serde_json::Value = serde_json::from_slice(&n.payload("slack").body).unwrap();
    assert_eq!(
        slack["text"],
        "*Task done*\nThe result is saved.\n_Task: Fix ∗login∗ &lt;\u{200b}!here&gt; &amp; co · Department: dev · Spent: $0.50_"
    );
    let discord = n.payload("discord");
    let discord: serde_json::Value = serde_json::from_slice(&discord.body).unwrap();
    assert_eq!(
        discord["content"],
        "**Task done**\nThe result is saved.\n*Task: Fix \\*login\\* \\<\u{200b}!here\\> & co · Department: dev · Spent: $0.50*"
    );
    assert_eq!(discord["allowed_mentions"]["parse"], serde_json::json!([]));
    let ntfy = n.payload("ntfy");
    assert_eq!(ntfy.content_type, "text/plain; charset=utf-8");
    assert_eq!(
        String::from_utf8(ntfy.body).unwrap(),
        "The result is saved.\nTask: Fix *login* <\u{200b}!here> & co · Department: dev · Spent: $0.50"
    );
    assert!(ntfy.headers.contains(&("Title", "Task done".to_owned())));
    assert!(ntfy.headers.contains(&("Priority", "default".to_owned())));
    let urgent = Notification::new(EN, Kind::NeedsOwner, "x", "y", 1).payload("ntfy");
    assert!(urgent.headers.contains(&("Priority", "high".to_owned())));
}

#[test]
fn a_russian_title_travels_in_an_ascii_header() {
    let n = Notification::new(
        Lang::Ru,
        Kind::Result,
        "Задача готова",
        "Результат сохранён.",
        1,
    );
    let ntfy = n.payload("ntfy");
    let title = &ntfy.headers.iter().find(|h| h.0 == "Title").unwrap().1;
    assert_eq!(title, "=?UTF-8?B?0JfQsNC00LDRh9CwINCz0L7RgtC+0LLQsA==?=");
    // The body keeps the Cyrillic text.
    assert!(String::from_utf8(ntfy.body).unwrap().contains("Результат"));
    assert_eq!(base64(b"M"), "TQ==");
    assert_eq!(base64(b"Ma"), "TWE=");
    assert_eq!(base64(b"Man"), "TWFu");
    assert_eq!(base64(b""), "");
}

#[test]
fn long_values_are_cut() {
    let mut n = Notification::new(EN, Kind::Result, &"t".repeat(500), &"x".repeat(900), 1);
    n.task_title = Some("y".repeat(900));
    n.department = Some("d".repeat(900));
    n.spend_usd = Some(f64::NAN);
    let value: serde_json::Value = serde_json::from_slice(&n.payload("json").body).unwrap();
    assert_eq!(value["title"].as_str().unwrap().chars().count(), 121);
    assert_eq!(value["text"].as_str().unwrap().chars().count(), 241);
    assert_eq!(value["task_title"].as_str().unwrap().chars().count(), 161);
    assert_eq!(value["department"].as_str().unwrap().chars().count(), 81);
    assert!(value["spend_usd"].is_null());
}

// -------------------------------------------------------------- the mapper

fn mapper(pending: bool, departments: &[(&str, &str)]) -> Mapper {
    Mapper::new(
        EN,
        Box::new(move |_, _| pending),
        departments
            .iter()
            .map(|(id, title)| (id.to_string(), title.to_string()))
            .collect(),
        1_000,
    )
}

fn envelope(agent: &str, event: Event) -> Envelope {
    Envelope {
        session: "s".into(),
        agent: AgentId::from(agent),
        seq: 1,
        ts_ms: 5_000,
        event,
    }
}

fn task(id: &str, state: WorkState, edit: impl FnOnce(&mut WorkInfo)) -> Event {
    let mut work = WorkInfo {
        department: "dev".into(),
        state,
        risk: Risk::Internal,
        ..WorkInfo::default()
    };
    edit(&mut work);
    Event::Task {
        task: Box::new(TaskSnapshot {
            id: id.into(),
            title: format!("Title of {id}"),
            description: format!("{LEAK} description"),
            status: state.status(),
            assignee: None,
            progress: 0,
            labels: Vec::new(),
            note: format!("{LEAK} note"),
            thread: None,
            created_ms: 2_000,
            updated_ms: 2_000,
            work: Some(work),
        }),
    }
}

fn kinds(notifications: &[Notification]) -> Vec<Kind> {
    notifications.iter().map(|n| n.kind).collect()
}

#[test]
fn a_permission_request_becomes_needs_owner_without_the_command() {
    let request = |guard| {
        envelope(
            "claude",
            Event::PermissionRequest {
                id: "p1".into(),
                tool: "Bash".into(),
                input: serde_json::json!({"command": format!("curl -H 'token: {LEAK}' https://x")}),
                guard,
            },
        )
    };
    let mut m = mapper(true, &[]);
    let out = m.handle(&request(None));
    assert_eq!(kinds(&out), [Kind::NeedsOwner]);
    assert!(out[0].text.contains("claude") && out[0].text.contains("Bash"));
    let out = m.handle(&request(Some(GuardNote {
        rule: "rm-rf".into(),
        reason: format!("{LEAK} reason"),
    })));
    assert_eq!(kinds(&out), [Kind::NeedsOwner]);
    assert!(out[0].title.contains("dangerous"));
    for n in &out {
        assert!(!format!("{n:?}").contains(LEAK));
        assert!(!format!("{n:?}").contains("curl"));
    }
    // Already answered (auto mode): Telegram does not ask either.
    assert!(mapper(false, &[]).handle(&request(None)).is_empty());
}

#[test]
fn a_department_task_is_reported_once_per_transition() {
    let mut m = mapper(true, &[("dev", "Dev team")]);
    let mut run = |id: &str, state, edit: fn(&mut WorkInfo)| {
        m.handle(&envelope("agentsflow", task(id, state, edit)))
    };
    // A new task.
    let out = run("a", WorkState::Queued, |_| {});
    assert_eq!(kinds(&out), [Kind::TaskCreated]);
    assert_eq!(out[0].department.as_deref(), Some("dev"));
    assert_eq!(out[0].task_id.as_deref(), Some("a"));
    assert_eq!(out[0].task_title.as_deref(), Some("Title of a"));
    assert!(
        run("a", WorkState::Queued, |_| {}).is_empty(),
        "the same state again"
    );
    // Running is not news; a silent run is.
    assert!(run("a", WorkState::Running, |_| {}).is_empty());
    let out = run("a", WorkState::Running, |w| w.silent_since_ms = Some(1));
    assert_eq!(kinds(&out), [Kind::NeedsOwner]);
    assert!(out[0].title.contains("quiet"));
    // The result goes to the owner for acceptance.
    let out = run("a", WorkState::Review, |w| {
        w.risk = Risk::External;
        w.cost_usd = 1.25;
        w.result_summary = format!("{LEAK} summary");
    });
    assert_eq!(kinds(&out), [Kind::NeedsOwner]);
    assert_eq!(out[0].spend_usd, Some(1.25));
    let out = run("a", WorkState::Done, |w| w.cost_usd = 1.25);
    assert_eq!(kinds(&out), [Kind::Result]);
    // An internal result the orchestrator accepts is not for the owner...
    assert!(run("b", WorkState::Review, |_| {}).len() <= 1);
    assert!(run("c", WorkState::Review, |_| {}).is_empty());
    // ...unless the owner reviews it.
    assert_eq!(
        kinds(&run("c", WorkState::Review, |w| w.owner_review = true)),
        [Kind::NeedsOwner]
    );
    // An order placed by another task only feeds that task.
    assert!(run("d", WorkState::Done, |w| w.parent = Some("a".into())).is_empty());
    // A task that was already known when the gateway started is not "created".
    let old = envelope(
        "agentsflow",
        match task("e", WorkState::Queued, |_| {}) {
            Event::Task { mut task } => {
                task.created_ms = 10;
                Event::Task { task }
            }
            other => other,
        },
    );
    assert!(m.handle(&old).is_empty());
}

#[test]
fn questions_proposals_and_drafts_ask_the_owner_without_their_text() {
    let mut m = mapper(true, &[("dev", "Dev")]);
    let mut run = |id: &str, state, edit: fn(&mut WorkInfo)| {
        m.handle(&envelope("agentsflow", task(id, state, edit)))
    };
    let out = run("q", WorkState::Waiting, |w| {
        w.questions = vec![Question {
            text: format!("{LEAK} which database?"),
            answer: None,
            from: "orchestrator".into(),
        }];
    });
    assert_eq!(kinds(&out), [Kind::NeedsOwner]);
    assert!(out[0].text.contains('1'));
    let out = run("p", WorkState::Waiting, |w| {
        w.proposal = Some(DepartmentProposal {
            id: "hr".into(),
            title: format!("{LEAK} HR"),
            description: format!("{LEAK} hiring"),
            rules: String::new(),
            default_risk: Risk::External,
        });
    });
    assert_eq!(kinds(&out), [Kind::NeedsOwner]);
    assert!(out[0].title.contains("department"));
    // The closing comment waits for the owner: asked once, however often the card changes.
    let draft: fn(&mut WorkInfo) = |w| w.comment_draft = Some(format!("{LEAK} comment"));
    assert_eq!(kinds(&run("c", WorkState::Review, draft)).len(), 1);
    assert!(run("c", WorkState::Review, draft).is_empty());
    for n in run("c", WorkState::Done, |_| {}) {
        assert!(!format!("{n:?}").contains(LEAK));
    }
}

#[test]
fn stuck_reasons_are_retold_and_never_quoted() {
    let mut m = mapper(true, &[("dev", "Dev")]);
    let mut stuck = |id: &str, reason: &str| {
        let reason = reason.to_owned();
        m.handle(&envelope(
            "agentsflow",
            task(id, WorkState::Stuck, move |w| w.stuck_reason = Some(reason)),
        ))
    };
    for (reason, kind) in [
        ("ревью не пройдено за отведённые круги", Kind::Stuck),
        ("вышло время (30 мин)", Kind::Stuck),
        ("превышен бюджет задачи $3.00", Kind::Stuck),
        ("кончился месячный лимит отдела", Kind::Stuck),
        ("сервер перезапущен", Kind::Stuck),
        (
            "the review did not pass within the allowed rounds",
            Kind::Stuck,
        ),
        ("the workflow ran out of steps", Kind::Stuck),
        ("time ran out (30 min)", Kind::Stuck),
        ("task budget of $3.00 exceeded", Kind::Stuck),
        ("the department's monthly limit is used up", Kind::Stuck),
        ("the server restarted", Kind::Stuck),
        ("dependency t1 was cancelled", Kind::Stuck),
        (
            "order for another department refused: the orchestrator is not running",
            Kind::Stuck,
        ),
    ] {
        let out = stuck(&format!("s-{reason}"), reason);
        assert_eq!(kinds(&out), [kind], "{reason}");
        assert!(!out[0].text.contains("rm -rf") && !out[0].text.contains("$3"));
    }
    // Anything else is a failure, and what the agent said stays home.
    let out = stuck("e", &format!("ошибка: {LEAK} stack trace"));
    assert_eq!(kinds(&out), [Kind::Error]);
    assert!(!format!("{:?}", out[0]).contains(LEAK));
    // The owner's own stop is not news.
    assert!(stuck("o", "остановлено хозяином").is_empty());
    assert!(stuck("s", "сервер остановлен").is_empty());
    assert!(stuck("o-en", "stopped by the owner").is_empty());
    assert!(stuck("s-en", "the server stopped").is_empty());
    assert!(
        stuck(
            "m-en",
            "silent for 5 min at step do (last: rm -rf /secret), stopped by you"
        )
        .is_empty()
    );
    // So is the stop chosen on the card of a silent run; what the agent last did stays home.
    assert!(
        stuck(
            "m",
            "молчал 5 мин на шаге do (последнее: rm -rf /secret), остановлено вами"
        )
        .is_empty()
    );
}

#[test]
fn gateway_notices_and_letters() {
    let mail = |from: &str, subject: &str, body: &str| {
        envelope(
            from,
            Event::Mail {
                id: "1".into(),
                thread: "t".into(),
                from: AgentId::from(from),
                to: AgentId::orchestrator(),
                subject: subject.into(),
                body: body.into(),
            },
        )
    };
    let mut m = mapper(true, &[("dev", "Dev team")]);
    let out = m.handle(&mail(
        "agentsflow",
        "лимит отдела кончается",
        "Отдел «Dev team» потратил $8.10 из $10.00 за 2026-11.",
    ));
    assert_eq!(kinds(&out), [Kind::SpendWarning]);
    assert_eq!(out[0].department.as_deref(), Some("dev"));
    assert_eq!(out[0].spend_usd, Some(8.10));
    assert!(out[0].text.contains("$10.00"));
    let out = m.handle(&mail(
        "agentsflow",
        "лимит отдела исчерпан",
        "Отдел «Dev team» потратил $10.00 из $10.00 за 2026-11.",
    ));
    assert!(out[0].title.contains("reached"));
    let out = m.handle(&mail(
        "agentsflow",
        "department limit used up",
        "Department “Dev team” spent $10.00 of $10.00 in 2026-11.",
    ));
    assert_eq!(kinds(&out), [Kind::SpendWarning]);
    assert_eq!(out[0].spend_usd, Some(10.00));
    assert!(out[0].title.contains("reached"));
    // Other notices carry agent words (what a silent agent last did): the card reports them.
    assert!(
        m.handle(&mail(
            "agentsflow",
            "Запуск молчит",
            &format!("{LEAK} rm -rf")
        ))
        .is_empty()
    );
    assert!(
        m.handle(&mail("agentsflow", "Перезапуск оборвал запуск", "x"))
            .is_empty()
    );
    // The orchestrator's and the departments' letters are agent output.
    assert!(
        m.handle(&mail(crate::orchestrator::FROM, "Итог", LEAK))
            .is_empty()
    );
    assert!(m.handle(&mail("dev:agent:1", "Вопрос", LEAK)).is_empty());
    // A team without departments writes to the owner itself: told, not quoted.
    let out = mapper(true, &[]).handle(&mail("claude", &format!("{LEAK} subject"), LEAK));
    assert_eq!(kinds(&out), [Kind::NeedsOwner]);
    assert!(!format!("{:?}", out[0]).contains(LEAK));
}

#[test]
fn rules_workflows_and_failed_turns() {
    let mut m = mapper(true, &[("dev", "Dev")]);
    let out = m.handle(&envelope(
        "agentsflow",
        Event::Rule {
            target: "dev".into(),
            id: "r1".into(),
            text: format!("{LEAK} always do X"),
            status: RuleStatus::Proposed,
        },
    ));
    assert_eq!(kinds(&out), [Kind::NeedsOwner]);
    assert_eq!(out[0].department.as_deref(), Some("dev"));
    assert!(!format!("{:?}", out[0]).contains(LEAK));
    assert!(
        m.handle(&envelope(
            "agentsflow",
            Event::Rule {
                target: "dev".into(),
                id: "r1".into(),
                text: "x".into(),
                status: RuleStatus::Added,
            }
        ))
        .is_empty()
    );
    let flow = |name: &str, status, detail: &str| {
        envelope(
            "claude",
            Event::Workflow {
                name: name.into(),
                step: None,
                status,
                detail: detail.into(),
            },
        )
    };
    assert_eq!(
        kinds(&m.handle(&flow("review", WorkflowStatus::Finished, ""))),
        [Kind::Result]
    );
    assert_eq!(
        kinds(&m.handle(&flow(
            "review",
            WorkflowStatus::Failed,
            "until not satisfied after 2 loops"
        ))),
        [Kind::Stuck]
    );
    let out = m.handle(&flow(
        "review",
        WorkflowStatus::Failed,
        &format!("agent: {LEAK}"),
    ));
    assert_eq!(kinds(&out), [Kind::Error]);
    assert!(!format!("{:?}", out[0]).contains(LEAK));
    assert!(
        m.handle(&flow("review", WorkflowStatus::Failed, "stopped"))
            .is_empty()
    );
    assert!(
        m.handle(&flow("review", WorkflowStatus::StepStarted, ""))
            .is_empty()
    );
    // A department's workflow reports through its task.
    assert!(
        m.handle(&flow("dev", WorkflowStatus::Finished, ""))
            .is_empty()
    );
    assert!(
        m.handle(&flow("orchestrator", WorkflowStatus::Finished, ""))
            .is_empty()
    );
    let done = |agent: &str, reason: &str| {
        envelope(
            agent,
            Event::Done {
                reason: reason.into(),
            },
        )
    };
    assert_eq!(kinds(&m.handle(&done("claude", "error"))), [Kind::Error]);
    assert!(m.handle(&done("claude", "interrupted")).is_empty());
    assert!(m.handle(&done("claude", "completed")).is_empty());
    assert!(m.handle(&done("dev:agent:1", "error")).is_empty());
}

#[test]
fn board_cards_of_a_team_without_departments() {
    let mut m = mapper(true, &[]);
    let card = |id: &str, status: TaskStatus| {
        envelope(
            "claude",
            Event::Task {
                task: Box::new(TaskSnapshot {
                    id: id.into(),
                    title: "Card".into(),
                    description: LEAK.into(),
                    status,
                    assignee: Some(AgentId::from("codex")),
                    progress: 0,
                    labels: Vec::new(),
                    note: LEAK.into(),
                    thread: None,
                    created_ms: 2_000,
                    updated_ms: 2_000,
                    work: None,
                }),
            },
        )
    };
    assert_eq!(
        kinds(&m.handle(&card("1", TaskStatus::Todo))),
        [Kind::TaskCreated]
    );
    assert!(m.handle(&card("1", TaskStatus::Todo)).is_empty());
    assert!(m.handle(&card("1", TaskStatus::InProgress)).is_empty());
    let out = m.handle(&card("1", TaskStatus::Review));
    assert_eq!(kinds(&out), [Kind::NeedsOwner]);
    assert!(out[0].text.contains("codex"));
    assert_eq!(
        kinds(&m.handle(&card("1", TaskStatus::Blocked))),
        [Kind::Stuck]
    );
    assert!(!format!("{:?}", out[0]).contains(LEAK));
}

#[test]
fn nothing_an_agent_wrote_reaches_any_payload() {
    // Every event that carries agent text, mapped, then rendered in every format.
    let mut m = mapper(true, &[("dev", "Dev")]);
    let events = vec![
        envelope(
            "claude",
            Event::Message {
                role: agentsflow_events::Role::Assistant,
                text: LEAK.into(),
                delta: false,
            },
        ),
        envelope("claude", Event::Thinking { text: LEAK.into() }),
        envelope(
            "claude",
            Event::ToolCall {
                id: "1".into(),
                name: "Bash".into(),
                input: serde_json::json!({"command": LEAK}),
            },
        ),
        envelope(
            "claude",
            Event::ToolResult {
                id: "1".into(),
                output: LEAK.into(),
                is_error: true,
            },
        ),
        envelope(
            "claude",
            Event::Diff {
                path: format!("{LEAK}.rs"),
                patch: LEAK.into(),
            },
        ),
        envelope(
            "claude",
            Event::Error {
                message: LEAK.into(),
            },
        ),
        envelope(
            "claude",
            Event::Handoff {
                from: AgentId::from("a"),
                to: AgentId::from("b"),
                step: "s".into(),
                text: LEAK.into(),
            },
        ),
        envelope(
            "claude",
            Event::PermissionRequest {
                id: "9".into(),
                tool: "Bash".into(),
                input: serde_json::json!({"command": LEAK}),
                guard: Some(GuardNote {
                    rule: "r".into(),
                    reason: LEAK.into(),
                }),
            },
        ),
        envelope(
            "claude",
            Event::Mail {
                id: "1".into(),
                thread: "t".into(),
                from: AgentId::from("claude"),
                to: AgentId::orchestrator(),
                subject: LEAK.into(),
                body: LEAK.into(),
            },
        ),
        envelope(
            "agentsflow",
            task("x", WorkState::Review, |w| {
                w.risk = Risk::External;
                w.result_summary = LEAK.into();
                w.result_path = Some(format!("{LEAK}.md"));
                w.review_notes = vec![LEAK.into()];
                w.comment_draft = Some(LEAK.into());
                w.questions = vec![Question {
                    text: LEAK.into(),
                    answer: Some(LEAK.into()),
                    from: LEAK.into(),
                }];
                w.pr_url = Some(format!("https://{LEAK}.test"));
            }),
        ),
        envelope(
            "agentsflow",
            task("y", WorkState::Stuck, |w| {
                w.stuck_reason = Some(format!("ошибка: {LEAK}"));
                w.result_summary = LEAK.into();
                w.runs = vec![RunRef {
                    id: "r".into(),
                    started_ms: 1,
                    finished_ms: None,
                    outcome: LEAK.into(),
                    cost_usd: 0.0,
                }];
            }),
        ),
    ];
    let mut seen = 0;
    for event in &events {
        for n in m.handle(event) {
            seen += 1;
            for format in ["json", "slack", "discord", "ntfy"] {
                let payload = n.payload(format);
                let text = String::from_utf8_lossy(&payload.body).into_owned()
                    + &format!("{:?}", payload.headers);
                assert!(!text.contains(LEAK), "{format}: {text}");
                assert!(!text.contains("curl"));
            }
        }
    }
    assert!(seen >= 4, "the events do produce notifications ({seen})");
}

// ----------------------------------------------------------------- delivery

#[derive(Clone)]
struct Reply {
    status: u16,
    retry_after: Option<&'static str>,
    delay: Duration,
}

fn reply(status: u16) -> Reply {
    Reply {
        status,
        retry_after: None,
        delay: Duration::ZERO,
    }
}

struct Hit {
    headers: HeaderMap,
    body: Vec<u8>,
}

struct Fake {
    script: Vec<Reply>,
    hits: Mutex<Vec<Hit>>,
}

impl Fake {
    fn count(&self) -> usize {
        self.hits.lock().unwrap().len()
    }
}

async fn hook(
    State(fake): State<Arc<Fake>>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, HeaderMap) {
    let index = {
        let mut hits = fake.hits.lock().unwrap();
        hits.push(Hit {
            headers,
            body: body.to_vec(),
        });
        hits.len() - 1
    };
    let reply = fake.script[index.min(fake.script.len() - 1)].clone();
    tokio::time::sleep(reply.delay).await;
    let mut headers = HeaderMap::new();
    if let Some(wait) = reply.retry_after {
        headers.insert("retry-after", wait.parse().unwrap());
    }
    (StatusCode::from_u16(reply.status).unwrap(), headers)
}

/// A local server answering from `script` (the last reply repeats).
async fn serve_fake(script: Vec<Reply>) -> (NotifyTarget, Arc<Fake>, JoinHandle<()>) {
    let fake = Arc::new(Fake {
        script,
        hits: Mutex::new(Vec::new()),
    });
    let app = Router::new()
        .route("/hook/credential", post(hook))
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let target = NotifyTarget {
        url: format!("http://{address}/hook/credential"),
        host: "127.0.0.1".into(),
        secret: None,
    };
    (target, fake, task)
}

fn quick() -> Policy {
    Policy {
        timeout: Duration::from_secs(2),
        tries: 3,
        backoff: Duration::from_millis(10),
        retry_after_cap: Duration::from_millis(60),
    }
}

fn sample() -> Notification {
    Notification::new(EN, Kind::Result, "Task done", "Saved.", 1)
}

async fn send(target: &NotifyTarget, policy: Policy) -> Result<u16, Failure> {
    deliver(&client(policy).unwrap(), target, "json", &sample(), policy).await
}

#[tokio::test]
async fn a_success_is_sent_once_with_the_right_headers() {
    let (target, fake, server) = serve_fake(vec![reply(200)]).await;
    assert_eq!(send(&target, quick()).await, Ok(200));
    assert_eq!(fake.count(), 1);
    let hits = fake.hits.lock().unwrap();
    assert_eq!(hits[0].headers["content-type"], "application/json");
    assert!(
        hits[0].headers["user-agent"]
            .to_str()
            .unwrap()
            .starts_with("agentsflow/")
    );
    assert!(hits[0].headers.get("x-agentsflow-signature").is_none());
    let body: serde_json::Value = serde_json::from_slice(&hits[0].body).unwrap();
    assert_eq!(body["event"], "result");
    server.abort();
}

#[tokio::test]
async fn server_errors_are_retried_up_to_three_tries() {
    let (target, fake, server) = serve_fake(vec![reply(500), reply(200)]).await;
    assert_eq!(send(&target, quick()).await, Ok(200));
    assert_eq!(fake.count(), 2);
    server.abort();
    let (target, fake, server) = serve_fake(vec![reply(503)]).await;
    assert_eq!(send(&target, quick()).await, Err(Failure::Status(503)));
    assert_eq!(fake.count(), 3);
    server.abort();
    let (target, fake, server) = serve_fake(vec![reply(502), reply(500), reply(204)]).await;
    assert_eq!(send(&target, quick()).await, Ok(204));
    assert_eq!(fake.count(), 3);
    server.abort();
}

#[tokio::test]
async fn too_many_requests_waits_for_retry_after_up_to_the_cap() {
    let wait = Reply {
        retry_after: Some("120"),
        ..reply(429)
    };
    let (target, fake, server) = serve_fake(vec![wait, reply(200)]).await;
    let started = Instant::now();
    assert_eq!(send(&target, quick()).await, Ok(200));
    let elapsed = started.elapsed();
    assert_eq!(fake.count(), 2);
    // 120 s asked, the cap is 60 ms: waited, but not 120 s.
    assert!(elapsed >= Duration::from_millis(50), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    server.abort();
}

#[tokio::test]
async fn retry_after_shorter_than_the_cap_is_honoured_exactly() {
    let policy = Policy {
        retry_after_cap: Duration::from_secs(30),
        backoff: Duration::from_secs(10),
        ..quick()
    };
    let wait = Reply {
        retry_after: Some("1"),
        ..reply(429)
    };
    let (target, fake, server) = serve_fake(vec![wait, reply(200)]).await;
    let started = Instant::now();
    assert_eq!(send(&target, policy).await, Ok(200));
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(900), "{elapsed:?}");
    assert!(
        elapsed < Duration::from_secs(5),
        "the 10 s backoff was not used: {elapsed:?}"
    );
    assert_eq!(fake.count(), 2);
    server.abort();
}

#[tokio::test]
async fn other_client_errors_and_redirects_are_final() {
    for status in [400, 401, 403, 404, 410, 302] {
        let (target, fake, server) = serve_fake(vec![reply(status)]).await;
        assert_eq!(send(&target, quick()).await, Err(Failure::Status(status)));
        assert_eq!(fake.count(), 1, "{status}");
        server.abort();
    }
}

#[tokio::test]
async fn a_slow_server_times_out_and_is_retried() {
    let slow = Reply {
        delay: Duration::from_millis(600),
        ..reply(200)
    };
    let (target, fake, server) = serve_fake(vec![slow]).await;
    let policy = Policy {
        timeout: Duration::from_millis(100),
        ..quick()
    };
    assert_eq!(send(&target, policy).await, Err(Failure::Timeout));
    assert_eq!(fake.count(), 3);
    server.abort();
}

#[tokio::test]
async fn a_refused_connection_is_a_network_error_without_the_url() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let target = NotifyTarget {
        url: format!("http://127.0.0.1:{port}/hook/credential"),
        host: "127.0.0.1".into(),
        secret: None,
    };
    // Windows takes a couple of seconds to refuse: one try, and either word is fine.
    let policy = Policy {
        tries: 1,
        timeout: Duration::from_secs(6),
        ..quick()
    };
    let failure = send(&target, policy).await.unwrap_err();
    assert!(
        matches!(failure, Failure::Network | Failure::Timeout),
        "{failure:?}"
    );
    let shown = format!("{failure} {failure:?}");
    assert!(!shown.contains("credential") && !shown.contains(&port.to_string()));
}

#[tokio::test]
async fn the_body_is_signed_when_a_key_is_set() {
    let (mut target, fake, server) = serve_fake(vec![reply(200)]).await;
    target.secret = Some(b"signing-key".to_vec());
    for format in ["json", "slack", "discord", "ntfy"] {
        let policy = quick();
        deliver(
            &client(policy).unwrap(),
            &target,
            format,
            &nasty(Kind::Result),
            policy,
        )
        .await
        .unwrap();
    }
    let hits = fake.hits.lock().unwrap();
    assert_eq!(hits.len(), 4);
    for hit in hits.iter() {
        let expected = format!("sha256={}", hex_of(&hmac_sha256(b"signing-key", &hit.body)));
        assert_eq!(hit.headers["x-agentsflow-signature"], expected.as_str());
    }
    server.abort();
}

// -------------------------------------------------------- queue, destination

fn config(extra: &str) -> NotifyConfig {
    crate::home::Config::parse(&format!(
        "[[notify]]\nurl = 'http://127.0.0.1:1/hook/credential'\n{extra}"
    ))
    .unwrap()
    .notify
    .remove(0)
}

#[test]
fn the_queue_drops_the_oldest_and_says_so_once() {
    let queue = Queue::new(3);
    let at = |i: u64| Notification::new(EN, Kind::Result, "t", "x", i);
    assert_eq!(queue.push(at(0)), Pushed::Kept);
    assert_eq!(queue.push(at(1)), Pushed::Kept);
    assert_eq!(queue.push(at(2)), Pushed::Kept);
    assert_eq!(queue.push(at(3)), Pushed::DroppedFirst);
    assert_eq!(queue.push(at(4)), Pushed::Dropped);
    assert_eq!(queue.len(), 3);
    let stamps: Vec<u64> = queue
        .state
        .lock()
        .unwrap()
        .items
        .iter()
        .map(|n| n.timestamp_ms)
        .collect();
    assert_eq!(stamps, [2, 3, 4]);
}

#[tokio::test]
async fn an_overflow_is_logged_again_after_the_queue_drained() {
    let queue = Queue::new(1);
    let at = |i: u64| Notification::new(EN, Kind::Result, "t", "x", i);
    queue.push(at(0));
    assert_eq!(queue.push(at(1)), Pushed::DroppedFirst);
    assert_eq!(queue.next().await.unwrap().timestamp_ms, 1);
    queue.close();
    assert!(queue.next().await.is_none());
    let queue = Queue::new(1);
    queue.push(at(0));
    queue.push(at(1));
    queue.next().await;
    // Draining it re-arms the warning only once it has been seen empty.
    queue.close();
    assert!(queue.next().await.is_none());
    assert_eq!(queue.push(at(2)), Pushed::Kept);
}

#[test]
fn filters_by_event_and_department() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let target = |c: &NotifyConfig| c.resolve().unwrap();
        let all = config("");
        let all = Destination::start(&all, target(&all)).unwrap();
        let mk = |kind, department: Option<&str>| {
            let n = Notification::new(EN, kind, "t", "x", 1);
            match department {
                Some(d) => n.department(d),
                None => n,
            }
        };
        // Default events: the four.
        for kind in [Kind::NeedsOwner, Kind::Result, Kind::Stuck, Kind::Error] {
            assert!(all.wants(&mk(kind, None)), "{kind:?}");
        }
        for kind in [Kind::TaskCreated, Kind::SpendWarning, Kind::Test] {
            assert!(!all.wants(&mk(kind, None)), "{kind:?}");
        }
        let dev = config("events = ['task_created', 'spend_warning']\ndepartments = ['dev']\n");
        let dev = Destination::start(&dev, target(&dev)).unwrap();
        assert!(dev.wants(&mk(Kind::TaskCreated, Some("dev"))));
        assert!(dev.wants(&mk(Kind::SpendWarning, Some("dev"))));
        assert!(!dev.wants(&mk(Kind::TaskCreated, Some("ops"))));
        assert!(
            !dev.wants(&mk(Kind::TaskCreated, None)),
            "no department, filter set"
        );
        assert!(!dev.wants(&mk(Kind::Result, Some("dev"))));
        assert_eq!(dev.info().host, "127.0.0.1");
        let shown = format!("{:?}", dev.info());
        assert!(!shown.contains("credential"));
    });
}

#[tokio::test]
async fn a_destination_sends_in_the_background_and_flushes_on_finish() {
    let (target, fake, server) = serve_fake(vec![reply(200)]).await;
    let mut config = config("format = 'slack'\n");
    config.url = Some(target.url.clone());
    let destination = Destination::spawn(&config, target, quick(), 10).unwrap();
    for i in 0..5 {
        destination.offer(&Notification::new(
            EN,
            Kind::Result,
            "t",
            &format!("n{i}"),
            i,
        ));
    }
    destination.finish(Duration::from_secs(5)).await;
    assert_eq!(fake.count(), 5);
    let hits = fake.hits.lock().unwrap();
    let first: serde_json::Value = serde_json::from_slice(&hits[0].body).unwrap();
    assert!(
        first["text"].as_str().unwrap().contains("n0"),
        "slack format, in order"
    );
    server.abort();
}

#[tokio::test]
async fn a_dead_destination_never_blocks_the_caller() {
    let (target, fake, server) = serve_fake(vec![Reply {
        delay: Duration::from_secs(3),
        ..reply(200)
    }])
    .await;
    let config = config("");
    let destination = Destination::spawn(&config, target, quick(), 4).unwrap();
    let started = Instant::now();
    for i in 0..50 {
        destination.offer(&Notification::new(EN, Kind::Result, "t", "x", i));
    }
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "offer does not wait"
    );
    assert!(destination.queue.len() <= 4);
    destination.finish(Duration::from_millis(100)).await;
    server.abort();
    drop(fake);
}

// ------------------------------------------------------- hub to webhook

async fn wait_for(fake: &Fake, count: usize) {
    for _ in 0..200 {
        if fake.count() >= count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn hub_events_reach_the_webhook_with_the_filters_applied() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (target, fake, server) = serve_fake(vec![reply(200)]).await;
            let mut dev =
                config("events = ['needs_owner', 'task_created']\ndepartments = ['dev']\n");
            dev.url = Some(target.url.clone());
            let mut other = config("format = 'discord'\nevents = ['result']\n");
            other.url = Some(target.url.clone());
            let hub = Hub::new();
            let notifier = Notifier::start(
                &[dev.clone(), other.clone()],
                vec![dev.resolve().unwrap(), other.resolve().unwrap()],
                &hub,
                Box::new(|_, _| true),
                BTreeMap::from([
                    ("dev".to_owned(), "Dev".to_owned()),
                    ("ops".to_owned(), "Ops".to_owned()),
                ]),
            )
            .unwrap()
            .unwrap();
            assert_eq!(notifier.info().len(), 2);
            let work = |id: &str, department: &str, state, risk| {
                let mut event = task(id, state, |w| {
                    w.department = department.to_owned();
                    w.risk = risk;
                });
                if let Event::Task { task } = &mut event {
                    task.created_ms = now_ms() + 1_000;
                }
                hub.publish(AgentId::from("agentsflow"), "s", event);
            };
            work("t1", "dev", WorkState::Queued, Risk::Internal);
            work("t2", "ops", WorkState::Queued, Risk::Internal);
            work("t1", "dev", WorkState::Review, Risk::External);
            work("t1", "dev", WorkState::Done, Risk::External);
            // t1 created, t1 needs the owner (dev); t1 done goes to the discord one.
            wait_for(&fake, 3).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            notifier.shutdown().await;
            let hits = fake.hits.lock().unwrap();
            let events: Vec<String> = hits
                .iter()
                .map(|hit| {
                    let value: serde_json::Value = serde_json::from_slice(&hit.body).unwrap();
                    value["event"].as_str().map_or_else(
                        || {
                            format!(
                                "discord:{}",
                                value["content"].as_str().unwrap().lines().next().unwrap()
                            )
                        },
                        str::to_owned,
                    )
                })
                .collect();
            assert_eq!(events.len(), 3, "{events:?}");
            assert!(events.contains(&"task_created".to_owned()));
            assert!(events.contains(&"needs_owner".to_owned()));
            assert!(events.iter().any(|e| e.starts_with("discord:")));
            server.abort();
        })
        .await;
}

#[tokio::test]
async fn nothing_is_started_without_destinations() {
    let hub = Hub::new();
    let notifier = Notifier::start(
        &[],
        Vec::new(),
        &hub,
        Box::new(|_, _| true),
        BTreeMap::new(),
    )
    .unwrap();
    assert!(notifier.is_none());
}
