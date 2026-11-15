use std::{collections::HashMap, path::PathBuf};

use agentsflow_events::{Event, Role};
use anyhow::{Context, Result, bail};
pub use codex_codes::SandboxMode;
use codex_codes::{
    AppServerBuilder, AskForApproval, AsyncClient, CodexErrorInfo, CommandExecutionStatus,
    McpToolCallStatus, Notification, PatchApplyStatus, RequestId, ServerMessage, ServerRequest,
    ThreadItemPayload, ThreadStartParams, TurnError, TurnInterruptParams, TurnStartParams,
    TurnStatus, UserInput,
};
use serde_json::json;
use tokio::sync::mpsc;

pub fn map_message(message: &ServerMessage) -> Vec<Event> {
    match message {
        ServerMessage::Notification(Notification::AgentMessageDelta(delta)) => {
            vec![Event::StreamDelta {
                block_id: delta.item_id.clone(),
                thinking: false,
                text: delta.delta.clone(),
            }]
        }
        ServerMessage::Notification(Notification::ReasoningDelta(delta)) => {
            vec![Event::StreamDelta {
                block_id: delta.item_id.clone(),
                thinking: true,
                text: delta.delta.clone(),
            }]
        }
        ServerMessage::Notification(Notification::ItemStarted(item)) => match &item.item.payload {
            ThreadItemPayload::CommandExecution {
                id, command, cwd, ..
            } => vec![Event::ToolCall {
                id: id.clone(),
                name: "shell".into(),
                input: json!({"command": command, "cwd": cwd}),
            }],
            ThreadItemPayload::FileChange { id, changes, .. } => vec![Event::ToolCall {
                id: id.clone(),
                name: "file_change".into(),
                input: json!(
                    changes
                        .iter()
                        .map(|change| json!({"path": change.path, "kind": change.kind}))
                        .collect::<Vec<_>>()
                ),
            }],
            ThreadItemPayload::McpToolCall {
                id,
                server,
                tool,
                arguments,
                ..
            } => vec![Event::ToolCall {
                id: id.clone(),
                name: format!("{server}/{tool}"),
                input: arguments.clone(),
            }],
            _ => vec![],
        },
        ServerMessage::Notification(Notification::ItemCompleted(item)) => {
            match &item.item.payload {
                ThreadItemPayload::AgentMessage { text, .. } => vec![Event::Message {
                    role: Role::Assistant,
                    text: text.clone(),
                    delta: false,
                }],
                ThreadItemPayload::Reasoning {
                    summary, content, ..
                } => {
                    let parts = summary
                        .as_ref()
                        .filter(|parts| parts.iter().any(|part| !part.trim().is_empty()))
                        .or(content.as_ref());
                    let text = parts
                        .map(|parts| {
                            parts.join(
                                "
",
                            )
                        })
                        .unwrap_or_default();
                    if text.trim().is_empty() {
                        vec![]
                    } else {
                        vec![Event::Thinking {
                            text: text.trim().to_owned(),
                        }]
                    }
                }
                ThreadItemPayload::CommandExecution {
                    id,
                    aggregated_output,
                    status,
                    exit_code,
                    ..
                } => vec![Event::ToolResult {
                    id: id.clone(),
                    output: aggregated_output.clone().unwrap_or_default(),
                    is_error: matches!(
                        status,
                        CommandExecutionStatus::Failed | CommandExecutionStatus::Declined
                    ) || exit_code.is_some_and(|code| code != 0),
                }],
                ThreadItemPayload::FileChange {
                    id,
                    changes,
                    status,
                } => {
                    let mut events = vec![Event::ToolResult {
                        id: id.clone(),
                        output: format!("{status:?}").to_lowercase(),
                        is_error: matches!(
                            status,
                            PatchApplyStatus::Failed | PatchApplyStatus::Declined
                        ),
                    }];
                    events.extend(changes.iter().filter(|change| !change.diff.is_empty()).map(
                        |change| Event::Diff {
                            path: change.path.clone(),
                            patch: change.diff.clone(),
                        },
                    ));
                    events
                }
                ThreadItemPayload::McpToolCall {
                    id,
                    result,
                    error,
                    status,
                    ..
                } => vec![Event::ToolResult {
                    id: id.clone(),
                    output: error
                        .as_ref()
                        .map(|error| error.message.clone())
                        .or_else(|| result.as_ref().map(|result| json!(result).to_string()))
                        .unwrap_or_default(),
                    is_error: error.is_some() || matches!(status, McpToolCallStatus::Failed),
                }],
                _ => vec![],
            }
        }
        ServerMessage::Request {
            id,
            request: ServerRequest::CmdExecApproval(params),
        } => vec![Event::PermissionRequest {
            id: id.to_string(),
            tool: "shell".into(),
            input: json!({"command": params.command, "cwd": params.cwd}),
            guard: None,
        }],
        ServerMessage::Request {
            id,
            request: ServerRequest::FileChangeApproval(params),
        } => vec![Event::PermissionRequest {
            id: id.to_string(),
            tool: "file_change".into(),
            input: json!({"reason": params.reason, "grantRoot": params.grant_root}),
            guard: None,
        }],
        ServerMessage::Notification(Notification::TurnCompleted(notification)) => {
            let mut events = Vec::new();
            if let Some(error) = &notification.turn.error {
                events.push(Event::Error {
                    message: error_message(error),
                });
            }
            let reason = match notification.turn.status {
                TurnStatus::Completed => "completed",
                TurnStatus::Failed => "failed",
                TurnStatus::Interrupted => "interrupted",
                TurnStatus::InProgress => "inprogress",
            };
            events.push(Event::Done {
                reason: reason.into(),
            });
            events
        }
        ServerMessage::Notification(Notification::Error(notification))
            if !notification.will_retry =>
        {
            vec![Event::Error {
                message: error_message(&notification.error),
            }]
        }
        _ => vec![],
    }
}

/// Starts the message of an error caused by the subscription's usage limit.
pub const USAGE_LIMIT: &str = "usage_limit_exceeded";

fn error_message(error: &TurnError) -> String {
    let limit = matches!(
        error.codex_error_info,
        Some(CodexErrorInfo::UsageLimitExceeded)
    ) || error.message.contains("hit your usage limit");
    if limit {
        format!("{USAGE_LIMIT}: {}", error.message)
    } else {
        error.message.clone()
    }
}

#[derive(Default)]
pub struct CodexOptions {
    pub model: Option<String>,
    pub cwd: Option<PathBuf>,
    pub sandbox: Option<SandboxMode>,
    pub bin: Option<PathBuf>,
    pub mail: Option<crate::MailConfig>,
    pub effort: Option<String>,
    pub bypass: bool,
    /// Extra environment of the app server (the proxy variables among them).
    pub env: crate::EnvPairs,
}
// By hand: a value of `env` may be a proxy address with a password.
impl std::fmt::Debug for CodexOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodexOptions")
            .field("model", &self.model)
            .field("cwd", &self.cwd)
            .field("sandbox", &self.sandbox)
            .field("bin", &self.bin)
            .field("mail", &self.mail)
            .field("effort", &self.effort)
            .field("bypass", &self.bypass)
            .field("env", &crate::env_names(&self.env))
            .finish()
    }
}

fn access_settings(bypass: bool, sandbox: Option<SandboxMode>) -> (AskForApproval, SandboxMode) {
    if bypass {
        (AskForApproval::Never, SandboxMode::Danger_full_access)
    } else {
        (
            AskForApproval::OnRequest,
            sandbox.unwrap_or(SandboxMode::Read_only),
        )
    }
}

fn choose_binary(
    explicit: Option<PathBuf>,
    environment: Option<PathBuf>,
    installed: impl FnOnce() -> Option<PathBuf>,
) -> PathBuf {
    explicit
        .or(environment)
        .or_else(installed)
        .unwrap_or_else(|| PathBuf::from("codex"))
}

#[cfg(windows)]
fn installed_binary() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("OpenAI/Codex/bin");
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| {
            let path = entry.ok()?.path().join("codex.exe");
            let meta = path.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            Some((meta.modified().ok()?, path))
        })
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, path)| path)
}

#[cfg(not(windows))]
fn installed_binary() -> Option<PathBuf> {
    None
}

pub fn find_binary(explicit: Option<PathBuf>) -> PathBuf {
    choose_binary(
        explicit,
        std::env::var_os("CODEX_BIN")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
        installed_binary,
    )
}

pub struct CodexSession {
    client: AsyncClient,
    thread_id: String,
    pending: HashMap<String, RequestId>,
    /// The turn `turn/interrupt` has to name; set by `send`, cleared when it completes.
    turn_id: Option<String>,
    interrupt_tx: mpsc::UnboundedSender<()>,
    interrupt_rx: mpsc::UnboundedReceiver<()>,
    /// Running thread totals (input, output) at the end of the previous turn.
    usage_baseline: (u64, u64),
    /// The latest running totals reported during the current turn.
    usage_latest: Option<(u64, u64)>,
    summary_indices: HashMap<String, i64>,
}

/// The tokens one turn spent: the difference of the running thread totals
/// (`thread/tokenUsage/updated` reports totals for the whole conversation).
/// Codex does not report a cost.
fn turn_usage(baseline: &mut (u64, u64), latest: Option<(u64, u64)>) -> Option<Event> {
    let latest = latest?;
    let (input, output) = if latest.0 < baseline.0 || latest.1 < baseline.1 {
        latest // the counters restarted
    } else {
        (latest.0 - baseline.0, latest.1 - baseline.1)
    };
    *baseline = latest;
    Some(Event::Usage {
        input_tokens: input,
        output_tokens: output,
        cost_usd: None,
    })
}

impl CodexSession {
    pub async fn start(opts: CodexOptions) -> Result<Self> {
        let cwd = match opts.cwd {
            Some(cwd) => std::path::absolute(cwd)?,
            None => std::env::current_dir()?,
        };
        let cwd_string = cwd
            .to_str()
            .context("working directory is not valid Unicode")?
            .to_owned();
        let mut builder = AppServerBuilder::new()
            .command(find_binary(opts.bin))
            .working_directory(&cwd)
            // The bot's token is not the agent's business.
            .env(crate::TELEGRAM_TOKEN_VAR, "");
        for var in crate::GITHUB_TOKEN_VARS {
            builder = builder.env(var, "");
        }
        // The gateway's own proxy setting may hold a password; the agent gets
        // the proxy only through `opts.env`.
        builder = builder.env(crate::PROXY_VAR, "");
        for (key, value) in &opts.env {
            builder = builder.env(key, value);
        }
        if let Some(effort) = opts.effort {
            builder = builder.config_override("model_reasoning_effort", json!(effort).to_string());
        }
        if crate::show_thinking() {
            // Reasoning summaries are what the page shows as the agent's thinking.
            builder =
                builder.config_override("model_reasoning_summary", json!("detailed").to_string());
        }
        if let Some(mail) = opts.mail {
            let exe = mail
                .exe
                .to_str()
                .context("mail executable path is not valid Unicode")?;
            for (key, value) in [
                ("mcp_servers.mail.command", json!(exe).to_string()),
                (
                    "mcp_servers.mail.args",
                    json!(["mail-mcp", "--as", mail.id]).to_string(),
                ),
                (
                    "mcp_servers.mail.env.AGENTSFLOW_URL",
                    json!(mail.url).to_string(),
                ),
                (
                    "mcp_servers.mail.env.AGENTSFLOW_TOKEN",
                    json!(mail.token).to_string(),
                ),
                (
                    "mcp_servers.mail.env.AGENTSFLOW_PEERS",
                    json!(mail.peers.join(",")).to_string(),
                ),
                (
                    "mcp_servers.mail.default_tools_approval_mode",
                    json!("approve").to_string(),
                ),
            ] {
                builder = builder.config_override(key, value);
            }
        }
        let (approval_policy, sandbox) = access_settings(opts.bypass, opts.sandbox);
        let mut client = AsyncClient::start_with(builder).await?;
        let thread = client
            .thread_start(&ThreadStartParams {
                cwd: Some(cwd_string),
                model: opts.model,
                approval_policy: Some(approval_policy),
                sandbox: Some(sandbox),
                ..Default::default()
            })
            .await;
        let thread = match thread {
            Ok(thread) => thread,
            Err(error) => {
                let _ = client.shutdown().await;
                return Err(error.into());
            }
        };
        let (interrupt_tx, interrupt_rx) = mpsc::unbounded_channel();
        Ok(Self {
            client,
            thread_id: thread.thread.id,
            pending: HashMap::new(),
            turn_id: None,
            interrupt_tx,
            interrupt_rx,
            usage_baseline: (0, 0),
            usage_latest: None,
            summary_indices: HashMap::new(),
        })
    }

    pub async fn send(&mut self, prompt: &str) -> Result<()> {
        while self.interrupt_rx.try_recv().is_ok() {}
        let turn = self
            .client
            .turn_start(&TurnStartParams {
                thread_id: self.thread_id.clone(),
                input: vec![UserInput::Text {
                    text: prompt.into(),
                    text_elements: None,
                }],
                ..Default::default()
            })
            .await?;
        self.turn_id = Some(turn.turn.id);
        Ok(())
    }

    /// Interrupt requests are served here, between reads of the app-server:
    /// `next_message` keeps a partial frame when it is dropped, and
    /// `turn/interrupt` buffers whatever arrives before its response.
    pub async fn next_events(&mut self) -> Result<Vec<Event>> {
        let message = loop {
            tokio::select! {
                biased;
                _ = self.interrupt_rx.recv() => self.interrupt_turn().await?,
                message = self.client.next_message() => {
                    break message?.context("codex app-server closed")?;
                }
            }
        };
        if let ServerMessage::Notification(Notification::ThreadTokenUsageUpdated(update)) = &message
        {
            let total = &update.token_usage.total;
            self.usage_latest = Some((
                u64::try_from(total.input_tokens).unwrap_or(0),
                u64::try_from(total.output_tokens).unwrap_or(0),
            ));
        }
        let turn_done = matches!(
            &message,
            ServerMessage::Notification(Notification::TurnCompleted(_))
        );
        if turn_done {
            self.turn_id = None;
        }
        if let ServerMessage::Request { id, request } = &message {
            if !matches!(
                request,
                ServerRequest::CmdExecApproval(_) | ServerRequest::FileChangeApproval(_)
            ) {
                self.client
                    .respond_error(id.clone(), -32601, "unsupported by agentsflow")
                    .await?;
                return Ok(vec![]);
            }
            let key = id.to_string();
            if self.pending.contains_key(&key) {
                bail!("duplicate permission request ID: {key}");
            }
            self.pending.insert(key, id.clone());
        }
        let mut events = map_message(&message);
        if let ServerMessage::Notification(Notification::ReasoningDelta(delta)) = &message {
            let previous = self
                .summary_indices
                .insert(delta.item_id.clone(), delta.summary_index);
            if previous.is_some_and(|index| index != delta.summary_index) {
                if let Some(Event::StreamDelta { text, .. }) = events.first_mut() {
                    text.insert(0, '\n');
                }
            }
        }
        if !crate::stream_enabled() {
            events.retain(|event| !matches!(event, Event::StreamDelta { .. }));
        } else if let ServerMessage::Notification(Notification::ItemCompleted(item)) = &message {
            let end = match &item.item.payload {
                ThreadItemPayload::AgentMessage { id, .. } => Some((id, false)),
                ThreadItemPayload::Reasoning { id, .. } => Some((id, true)),
                _ => None,
            };
            if let Some((id, thinking)) = end.filter(|_| !events.is_empty()) {
                if thinking {
                    self.summary_indices.remove(id);
                }
                events.insert(
                    0,
                    Event::StreamEnd {
                        block_id: id.clone(),
                        thinking,
                    },
                );
            }
        }
        if turn_done {
            self.summary_indices.clear();
            let usage = turn_usage(&mut self.usage_baseline, self.usage_latest.take());
            if let Some(usage) = usage {
                let at = events
                    .iter()
                    .position(|event| matches!(event, Event::Done { .. }))
                    .unwrap_or(events.len());
                events.insert(at, usage);
            }
        }
        Ok(events)
    }

    /// A JSON-RPC refusal means the turn is already over, its `turn/completed`
    /// is on the way; a broken connection is an error of the session.
    async fn interrupt_turn(&mut self) -> Result<()> {
        let Some(turn_id) = self.turn_id.clone() else {
            return Ok(());
        };
        let params = TurnInterruptParams {
            thread_id: self.thread_id.clone(),
            turn_id,
        };
        match self.client.turn_interrupt(&params).await {
            Err(codex_codes::Error::JsonRpc { code, message }) => {
                eprintln!("codex turn/interrupt refused ({code}): {message}");
                Ok(())
            }
            result => Ok(result.map(drop)?),
        }
    }

    pub fn interrupter(&self) -> crate::Interrupter {
        let tx = self.interrupt_tx.clone();
        crate::Interrupter::new(move || {
            tx.send(())
                .map_err(|_| anyhow::anyhow!("codex session closed"))
        })
    }

    pub async fn respond(&mut self, request_id: &str, allow: bool) -> Result<()> {
        let id = self
            .pending
            .get(request_id)
            .context("unknown permission request")?
            .clone();
        let decision = if allow { "accept" } else { "decline" };
        self.client
            .respond(id, &json!({"decision": decision}))
            .await?;
        self.pending.remove(request_id);
        Ok(())
    }

    pub async fn shutdown(self) -> Result<()> {
        self.client.shutdown().await?;
        Ok(())
    }
}

impl crate::Agent for CodexSession {
    async fn send(&mut self, prompt: &str) -> Result<()> {
        Self::send(self, prompt).await
    }
    async fn next_events(&mut self) -> Result<Vec<Event>> {
        Self::next_events(self).await
    }
    async fn respond(&mut self, request_id: &str, allow: bool) -> Result<()> {
        Self::respond(self, request_id, allow).await
    }
    fn interrupter(&self) -> crate::Interrupter {
        Self::interrupter(self)
    }
    async fn shutdown(self) -> Result<()> {
        Self::shutdown(self).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bypass_changes_approval_and_sandbox() {
        let (approval, sandbox) = access_settings(true, Some(SandboxMode::Read_only));
        assert!(matches!(approval, AskForApproval::Never));
        assert!(matches!(sandbox, SandboxMode::Danger_full_access));
        let (approval, sandbox) = access_settings(false, Some(SandboxMode::Workspace_write));
        assert!(matches!(approval, AskForApproval::OnRequest));
        assert!(matches!(sandbox, SandboxMode::Workspace_write));
    }
    use serde_json::Value;

    fn map(frame: Value) -> Vec<Event> {
        map_message(&ServerMessage::from_value(frame).unwrap())
    }
    fn item(method: &str, item: Value) -> Vec<Event> {
        map(json!({"method":method, "params":{"threadId":"t", "turnId":"v", "item":item}}))
    }
    fn command(status: &str, exit: Option<i32>) -> Value {
        json!({"type":"commandExecution", "id":"i", "command":"echo hi", "commandActions":[], "cwd":"/tmp", "status":status, "exitCode":exit, "aggregatedOutput":"hi"})
    }

    #[test]
    fn agent_message_and_deltas() {
        assert_eq!(
            item(
                "item/completed",
                json!({"type":"agentMessage", "id":"i", "text":"hello"})
            ),
            vec![Event::Message {
                role: Role::Assistant,
                text: "hello".into(),
                delta: false
            }]
        );
        assert_eq!(
            map(
                json!({"method":"item/agentMessage/delta", "params":{"threadId":"t", "turnId":"v", "itemId":"i", "delta":"x"}})
            ),
            vec![Event::StreamDelta {
                block_id: "i".into(),
                thinking: false,
                text: "x".into()
            }]
        );
        assert_eq!(
            map(
                json!({"method":"item/reasoning/summaryTextDelta", "params":{"threadId":"t", "turnId":"v", "itemId":"r", "summaryIndex":0, "delta":"why"}})
            ),
            vec![Event::StreamDelta {
                block_id: "r".into(),
                thinking: true,
                text: "why".into()
            }]
        );
    }
    #[test]
    fn reasoning_summary_is_thinking() {
        assert_eq!(
            item(
                "item/completed",
                json!({"type":"reasoning", "id":"r", "summary":["**Checking rules**", "**Comparing stock**"]})
            ),
            vec![Event::Thinking {
                text: "**Checking rules**
**Comparing stock**"
                    .into()
            }]
        );
        assert_eq!(
            item(
                "item/completed",
                json!({"type":"reasoning", "id":"r", "summary":[], "content":["raw"]})
            ),
            vec![Event::Thinking { text: "raw".into() }]
        );
        assert!(
            item(
                "item/completed",
                json!({"type":"reasoning", "id":"r", "summary":[" "]})
            )
            .is_empty()
        );
    }
    #[test]
    fn command_start_and_results() {
        assert_eq!(
            item("item/started", command("inProgress", None)),
            vec![Event::ToolCall {
                id: "i".into(),
                name: "shell".into(),
                input: json!({"command":"echo hi", "cwd":"/tmp"})
            }]
        );
        for (status, code, error) in [
            ("completed", Some(0), false),
            ("failed", Some(1), true),
            ("declined", None, true),
            ("completed", Some(1), true),
        ] {
            assert_eq!(
                item("item/completed", command(status, code)),
                vec![Event::ToolResult {
                    id: "i".into(),
                    output: "hi".into(),
                    is_error: error
                }]
            );
        }
    }
    #[test]
    fn approvals() {
        assert_eq!(
            map(
                json!({"id":7,"method":"item/commandExecution/requestApproval", "params":{"command":"pwd","cwd":"/tmp"}})
            ),
            vec![Event::PermissionRequest {
                id: "7".into(),
                tool: "shell".into(),
                input: json!({"command":"pwd","cwd":"/tmp"}),
                guard: None,
            }]
        );
        assert_eq!(
            map(
                json!({"id":"f","method":"item/fileChange/requestApproval", "params":{"reason":"edit","grantRoot":"/tmp"}})
            ),
            vec![Event::PermissionRequest {
                id: "f".into(),
                tool: "file_change".into(),
                input: json!({"reason":"edit","grantRoot":"/tmp"}),
                guard: None,
            }]
        );
    }
    #[test]
    fn file_change_and_mcp() {
        let file = |status| json!({"type":"fileChange","id":"f","status":status,"changes":[{"path":"a","kind":{"type":"add"},"diff":"+hello"}]});
        assert_eq!(
            item("item/started", file("inProgress")),
            vec![Event::ToolCall {
                id: "f".into(),
                name: "file_change".into(),
                input: json!([{"path":"a","kind":{"type":"add"}}])
            }]
        );
        assert_eq!(
            item("item/completed", file("completed")),
            vec![
                Event::ToolResult {
                    id: "f".into(),
                    output: "completed".into(),
                    is_error: false
                },
                Event::Diff {
                    path: "a".into(),
                    patch: "+hello".into()
                }
            ]
        );
        let mcp = json!({"type":"mcpToolCall","id":"m","server":"s","tool":"t","arguments":{"x":1},"status":"inProgress"});
        assert_eq!(
            item("item/started", mcp),
            vec![Event::ToolCall {
                id: "m".into(),
                name: "s/t".into(),
                input: json!({"x":1})
            }]
        );
    }
    #[test]
    fn usage_limit_is_marked() {
        let failed = |error: serde_json::Value| {
            map(
                json!({"method":"turn/completed", "params":{"turn":{"id":"v","status":"failed","items":[],"error":error}}}),
            )
        };
        let limit = failed(json!({"message":"bad","codexErrorInfo":"usageLimitExceeded"}));
        assert_eq!(
            limit[0],
            Event::Error {
                message: format!("{USAGE_LIMIT}: bad")
            }
        );
        let text = failed(json!({"message":"You\u{2019}ve hit your usage limit. Upgrade"}));
        assert!(matches!(&text[0], Event::Error { message } if message.starts_with(USAGE_LIMIT)));
        let other = failed(json!({"message":"bad","codexErrorInfo":"rateLimitExceeded"}));
        assert_eq!(
            other[0],
            Event::Error {
                message: "bad".into()
            }
        );
    }

    #[test]
    fn turn_results_and_noise() {
        assert_eq!(
            map(
                json!({"method":"turn/completed", "params":{"turn":{"id":"v","status":"completed","items":[]}}})
            ),
            vec![Event::Done {
                reason: "completed".into()
            }]
        );
        assert_eq!(
            map(
                json!({"method":"turn/completed", "params":{"turn":{"id":"v","status":"failed","items":[],"error":{"message":"bad"}}}})
            ),
            vec![
                Event::Error {
                    message: "bad".into()
                },
                Event::Done {
                    reason: "failed".into()
                }
            ]
        );
        assert!(
            map(json!({"method":"error","params":{"error":{"message":"retry"},"willRetry":true}}))
                .is_empty()
        );
        assert_eq!(
            map(json!({"method":"error","params":{"error":{"message":"bad"},"willRetry":false}})),
            vec![Event::Error {
                message: "bad".into()
            }]
        );
        assert!(map(json!({"method":"future/noise", "params":{}})).is_empty());
    }
    #[test]
    fn turn_usage_is_the_difference_of_running_totals() {
        let mut baseline = (0, 0);
        assert_eq!(turn_usage(&mut baseline, None), None);
        assert_eq!(
            turn_usage(&mut baseline, Some((100, 10))),
            Some(Event::Usage {
                input_tokens: 100,
                output_tokens: 10,
                cost_usd: None
            })
        );
        assert_eq!(
            turn_usage(&mut baseline, Some((250, 40))),
            Some(Event::Usage {
                input_tokens: 150,
                output_tokens: 30,
                cost_usd: None
            })
        );
        // counters that went back mean a new thread: count what arrived
        assert_eq!(
            turn_usage(&mut baseline, Some((20, 5))),
            Some(Event::Usage {
                input_tokens: 20,
                output_tokens: 5,
                cost_usd: None
            })
        );
        assert_eq!(baseline, (20, 5));
    }

    #[test]
    fn binary_priority() {
        let path = |s: &str| Some(PathBuf::from(s));
        assert_eq!(
            choose_binary(path("explicit"), path("env"), || panic!(
                "must not inspect installation"
            )),
            PathBuf::from("explicit")
        );
        assert_eq!(
            choose_binary(None, path("env"), || panic!(
                "must not inspect installation"
            )),
            PathBuf::from("env")
        );
        assert_eq!(
            choose_binary(None, None, || path("installed")),
            PathBuf::from("installed")
        );
        assert_eq!(choose_binary(None, None, || None), PathBuf::from("codex"));
    }
    #[tokio::test]
    #[ignore = "requires a configured Codex CLI and network access"]
    async fn real_codex_session() -> Result<()> {
        let mut session = CodexSession::start(CodexOptions::default()).await?;
        session
            .send("Reply with a short greeting without using tools.")
            .await?;
        let mut saw_message = false;
        loop {
            let events = session.next_events().await?;
            for event in &events {
                match event {
                    Event::Message { .. } => saw_message = true,
                    Event::PermissionRequest { id, .. } => session.respond(id, false).await?,
                    Event::Error { message } => anyhow::bail!("Codex error: {message}"),
                    _ => {}
                }
            }
            if events
                .iter()
                .any(|event| matches!(event, Event::Done { .. }))
            {
                break;
            }
        }
        session.shutdown().await?;
        assert!(saw_message);
        Ok(())
    }
}
