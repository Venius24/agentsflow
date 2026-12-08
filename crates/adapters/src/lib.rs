//! Адаптеры агентов.

pub mod acp;
pub mod claude;
pub mod codex;

use agentsflow_events::Event;
use anyhow::Result;
use std::rc::Rc;

/// Agents do not inherit this variable of the gateway.
pub const TELEGRAM_TOKEN_VAR: &str = "AGENTSFLOW_TELEGRAM_TOKEN";

/// The gateway's own proxy setting, which may hold a password. An agent gets
/// the proxy only through the usual `HTTPS_PROXY` variables, and only when the
/// owner allows it.
pub const PROXY_VAR: &str = "AGENTSFLOW_PROXY";

/// Nor do they inherit the gateway's GitHub tokens: pushing a branch, opening
/// a pull request and commenting is done by the gateway, after the owner's
/// rules, not by an agent that has read text from outside.
pub const GITHUB_TOKEN_VARS: [&str; 4] = [
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
];

/// `AGENTSFLOW_THINKING=off` stops asking the CLIs for thinking summaries:
/// Claude's `--thinking-display` is an undocumented flag, and a CLI that
/// drops it would refuse to start.
pub const THINKING_VAR: &str = "AGENTSFLOW_THINKING";

/// Variables that point an agent's own network calls through a proxy. The
/// gateway builds the pairs (see `proxy.rs` there); the adapters only pass
/// them on, and none of them is ever printed.
pub type EnvPairs = Vec<(String, String)>;

/// `Debug` for options that carry environment pairs: names only, because a
/// value may be a proxy address with a password.
pub(crate) fn env_names(env: &[(String, String)]) -> Vec<&str> {
    env.iter().map(|(name, _)| name.as_str()).collect()
}

pub fn stream_enabled() -> bool {
    !matches!(
        std::env::var("AGENTSFLOW_STREAM").as_deref().map(str::trim),
        Ok("off" | "0" | "false" | "no")
    )
}

pub fn show_thinking() -> bool {
    !matches!(
        std::env::var(THINKING_VAR).as_deref().map(str::trim),
        Ok("off" | "0" | "false" | "no")
    )
}

#[derive(Clone, Debug)]
pub struct MailConfig {
    pub url: String,
    pub token: String,
    pub exe: std::path::PathBuf,
    pub thread_limit: usize,
    pub id: String,
    pub peers: Vec<String>,
}

/// More MCP servers for one agent: `servers` is the value of `mcpServers`,
/// `allowed` are the tools that need no permission request.
#[derive(Clone, Debug)]
pub struct ExtraMcp {
    pub servers: serde_json::Value,
    pub allowed: Vec<String>,
}

/// Cloneable handle that asks an agent to stop its current turn. `next_events`
/// is not cancel-safe and keeps `&mut` on the agent while it waits, so the
/// request has to travel through a handle taken before the turn starts.
#[derive(Clone)]
pub struct Interrupter(Rc<dyn Fn() -> Result<()>>);

impl Interrupter {
    pub fn new(request: impl Fn() -> Result<()> + 'static) -> Self {
        Self(Rc::new(request))
    }
    pub fn unsupported() -> Self {
        Self::new(|| anyhow::bail!("interrupt is not supported by this agent"))
    }
    pub fn interrupt(&self) -> Result<()> {
        (self.0)()
    }
}

#[allow(async_fn_in_trait)]
pub trait Agent {
    async fn send(&mut self, prompt: &str) -> Result<()>;
    async fn next_events(&mut self) -> Result<Vec<Event>>;
    async fn respond(&mut self, request_id: &str, allow: bool) -> Result<()>;
    async fn respond_with_reason(
        &mut self,
        request_id: &str,
        allow: bool,
        _reason: Option<&str>,
    ) -> Result<()> {
        self.respond(request_id, allow).await
    }
    /// Handle for interrupting the active turn while `next_events` is pending.
    fn interrupter(&self) -> Interrupter {
        Interrupter::unsupported()
    }
    fn interrupt(&self) -> Result<()> {
        self.interrupter().interrupt()
    }
    async fn shutdown(self) -> Result<()>;
}

#[cfg(test)]
mod tests {
    #[test]
    fn debug_of_options_shows_environment_names_not_values() {
        let env = vec![("HTTPS_PROXY".to_owned(), "http://u:s3cret@h:1".to_owned())];
        let claude = crate::claude::ClaudeOptions {
            env: env.clone(),
            ..Default::default()
        };
        let codex = crate::codex::CodexOptions {
            env,
            ..Default::default()
        };
        for shown in [format!("{claude:?}"), format!("{codex:?}")] {
            assert!(shown.contains("HTTPS_PROXY"), "{shown}");
            assert!(!shown.contains("s3cret"), "{shown}");
        }
    }
}
