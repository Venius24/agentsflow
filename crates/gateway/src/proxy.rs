//! One proxy for what the gateway sends out and what it starts: its own
//! Telegram traffic, `gh`/`git` for repository events and pull requests, and
//! the agent CLIs.
//!
//! Rules that hold everywhere:
//! - the URL may carry a login and password; nothing here prints them, and
//!   every `Debug` of a type that holds a URL shows it [`masked`];
//! - a configured proxy is never silently dropped: a client built for it has
//!   no direct route, so an unreachable proxy fails the request;
//! - the gateway's own listener on 127.0.0.1 is a server, never proxied.
use agentsflow_adapters::EnvPairs;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    sync::{Arc, RwLock},
    time::Duration,
};

/// What `--proxy`, `AGENTSFLOW_PROXY` and `proxy = "..."` say to switch the
/// proxy off.
pub const OFF: &str = "off";
/// Never sent through a proxy by agent processes: their own calls back to the
/// gateway (mail and task tools) go to loopback.
const LOOPBACK: [&str; 3] = ["localhost", "127.0.0.1", "::1"];

/// `[proxy]` in `agentsflow.toml`.
#[derive(Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default = "yes")]
    pub telegram: bool,
    #[serde(default = "yes")]
    pub github: bool,
    #[serde(default = "yes")]
    pub agents: bool,
    #[serde(default)]
    pub no_proxy: Vec<String>,
}
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("url", &self.url.as_deref().map(masked))
            .field("telegram", &self.telegram)
            .field("github", &self.github)
            .field("agents", &self.agents)
            .field("no_proxy", &self.no_proxy)
            .finish()
    }
}
fn yes() -> bool {
    true
}
impl Default for Config {
    fn default() -> Self {
        Self {
            url: None,
            telegram: true,
            github: true,
            agents: true,
            no_proxy: Vec::new(),
        }
    }
}
impl Config {
    /// What `home check` and the loader refuse early: a broken URL or a
    /// `no_proxy` entry that would corrupt the environment variable.
    pub fn validate(&self) -> Result<()> {
        if let Some(url) = self.url.as_deref().filter(|url| *url != OFF) {
            normalize(url).context("proxy.url")?;
        }
        for entry in &self.no_proxy {
            if entry.trim().is_empty()
                || entry.contains(|c: char| c == ',' || c.is_whitespace() || c.is_control())
            {
                bail!(
                    "proxy.no_proxy: an entry is empty or has spaces, commas or control characters"
                );
            }
        }
        Ok(())
    }
}

/// A proxy URL as the owner typed it, kept for `Debug` and parsing flags: the
/// text may hold a password, so it prints masked.
#[derive(Clone, PartialEq, Eq)]
pub struct RawUrl(String);
impl RawUrl {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl std::fmt::Debug for RawUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&masked(&self.0))
    }
}

/// The proxy of one department: its own URL, or none at all.
#[derive(Clone, PartialEq, Eq)]
pub enum Override {
    Off,
    Url(String),
}
impl Override {
    /// `off` or a proxy URL (`tor` too); the stored URL is normalised.
    pub fn parse(value: &str) -> Result<Self> {
        if value.trim() == OFF {
            Ok(Self::Off)
        } else {
            normalize(value.trim()).map(Self::Url)
        }
    }
    /// Strings a log must not show.
    pub fn secrets(&self) -> Vec<String> {
        match self {
            Self::Off => Vec::new(),
            Self::Url(url) => secrets_of(url),
        }
    }
}
impl std::fmt::Debug for Override {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Off => f.write_str("Off"),
            Self::Url(url) => write!(f, "Url({})", masked(url)),
        }
    }
}

/// The proxy URL in its one spelling, or an error. The error never repeats
/// the input, which may hold a password.
pub fn normalize(value: &str) -> Result<String> {
    let value = if value == "tor" {
        "socks5h://127.0.0.1:9050"
    } else {
        value
    };
    let url = reqwest::Url::parse(value).map_err(|_| anyhow::anyhow!("invalid proxy URL"))?;
    if !matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h") || url.host_str().is_none()
    {
        bail!("proxy URL must use http, https, socks5 or socks5h and include a host");
    }
    if !matches!(url.path(), "" | "/") || url.query().is_some() || url.fragment().is_some() {
        bail!("proxy URL must not have a path, query or fragment");
    }
    Ok(url.to_string())
}

/// The URL with login and password replaced, safe to print anywhere.
pub fn masked(value: &str) -> String {
    if matches!(value, "tor" | OFF) {
        return value.to_owned();
    }
    let Ok(mut url) = reqwest::Url::parse(value) else {
        return "[invalid proxy URL]".into();
    };
    if !url.username().is_empty() || url.password().is_some() {
        let _ = url.set_username("***");
        let _ = url.set_password(Some("***"));
    }
    url.set_query(None);
    url.set_fragment(None);
    url.to_string()
}

/// A warning for a Tor port given as plain `socks5://`: the name would be
/// resolved here, not by Tor, and leak.
fn dns_leak_warning(url: &str) -> Option<&'static str> {
    let url = reqwest::Url::parse(url).ok()?;
    (url.scheme() == "socks5"
        && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
        && matches!(url.port(), Some(9050 | 9150)))
    .then_some("[proxy] warning: use socks5h:// (or `tor`) for Tor, so names are resolved by Tor and do not leak")
}

/// The pieces of the URL that must never reach a log or a message.
fn secrets_of(url: &str) -> Vec<String> {
    let Ok(url) = reqwest::Url::parse(url) else {
        return Vec::new();
    };
    let (user, password) = (url.username(), url.password().unwrap_or(""));
    if user.is_empty() && password.is_empty() {
        return Vec::new();
    }
    let mut found = vec![url.to_string()];
    for form in [
        (user.to_owned(), password.to_owned()),
        (decode(user), decode(password)),
    ] {
        found.push(format!("{}:{}", form.0, form.1));
        // A short password would blank out ordinary words in a log.
        if form.1.chars().count() >= 4 {
            found.push(form.1);
        }
    }
    found.retain(|secret| secret.len() > 1 && secret != ":");
    found.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
    found.dedup();
    found
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push((high * 16 + low) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Everything decided about the proxy for one process.
#[derive(Clone, PartialEq)]
pub struct Settings {
    url: Option<String>,
    telegram: bool,
    github: bool,
    agents: bool,
    no_proxy: Vec<String>,
}
impl Default for Settings {
    fn default() -> Self {
        Self::from_parts(None, &Config::default())
    }
}
impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settings")
            .field("url", &self.url.as_deref().map(masked))
            .field("telegram", &self.telegram)
            .field("github", &self.github)
            .field("agents", &self.agents)
            .field("no_proxy", &self.no_proxy)
            .finish()
    }
}
impl Settings {
    fn from_parts(url: Option<String>, config: &Config) -> Self {
        Self {
            url,
            telegram: config.telegram,
            github: config.github,
            agents: config.agents,
            no_proxy: config.no_proxy.clone(),
        }
    }

    /// The strongest source wins: the command line, then `AGENTSFLOW_PROXY`,
    /// then `[proxy]` of the home. `off` from either of the first two
    /// switches the proxy off. Empty values count as absent.
    pub fn resolve(cli: Option<&RawUrl>, env: Option<&str>, config: &Config) -> Result<Self> {
        config.validate()?;
        let chosen = cli
            .map(RawUrl::as_str)
            .or(env)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or(config.url.as_deref());
        let url = match chosen {
            Some(OFF) | None => None,
            Some(value) => Some(normalize(value)?),
        };
        if let Some(warning) = url.as_deref().and_then(dns_leak_warning) {
            eprintln!("{warning}");
        }
        Ok(Self::from_parts(url, config))
    }

    /// A settings value from a URL alone, everything on: for tests.
    #[cfg(test)]
    pub fn with_url(url: Option<&str>) -> Result<Self> {
        Self::resolve(url.map(RawUrl::new).as_ref(), None, &Config::default())
    }

    pub fn url(&self) -> Option<&str> {
        self.url.as_deref()
    }
    pub fn enabled(&self) -> bool {
        self.url.is_some()
    }
    pub fn masked(&self) -> Option<String> {
        self.url.as_deref().map(masked)
    }
    /// The proxy of the gateway's Telegram traffic.
    pub fn telegram_url(&self) -> Option<&str> {
        self.url.as_deref().filter(|_| self.telegram)
    }

    /// For `/api/state`: no secret in it.
    pub fn state(&self) -> Value {
        json!({
            "enabled": self.enabled(),
            "url_masked": self.masked(),
            "telegram": self.telegram,
            "github": self.github,
            "agents": self.agents,
        })
    }

    /// Strings a log must not show: the password and the URL that holds it.
    pub fn secrets(&self) -> Vec<String> {
        self.url.as_deref().map(secrets_of).unwrap_or_default()
    }

    /// The environment of one agent process. A department's own `proxy`
    /// decides alone: `off` sets nothing, a URL is used even when `agents`
    /// is off for the gateway's proxy. Without a department setting the
    /// gateway's proxy applies when `agents` is on.
    pub fn agent_env(&self, department: Option<&Override>) -> EnvPairs {
        match department {
            Some(Override::Off) => Vec::new(),
            Some(Override::Url(url)) => env_for(url, &self.no_proxy),
            None => match self.url.as_deref().filter(|_| self.agents) {
                Some(url) => env_for(url, &self.no_proxy),
                None => Vec::new(),
            },
        }
    }

    /// The environment of `gh` and `git` calls that go to the network.
    pub fn github_env(&self) -> EnvPairs {
        match self.url.as_deref().filter(|_| self.github) {
            Some(url) => env_for(url, &self.no_proxy),
            None => Vec::new(),
        }
    }
}

/// `HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY` (upper and lower case) and
/// `NO_PROXY` with loopback and the owner's own list.
pub fn env_for(url: &str, no_proxy: &[String]) -> EnvPairs {
    let mut exempt: Vec<String> = LOOPBACK.iter().map(|host| (*host).to_owned()).collect();
    for entry in no_proxy.iter().map(|entry| entry.trim()) {
        if !entry.is_empty() && !exempt.iter().any(|known| known.eq_ignore_ascii_case(entry)) {
            exempt.push(entry.to_owned());
        }
    }
    let exempt = exempt.join(",");
    let mut env = Vec::new();
    for name in ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY"] {
        env.push((name.to_owned(), url.to_owned()));
        env.push((name.to_ascii_lowercase(), url.to_owned()));
    }
    env.push(("NO_PROXY".to_owned(), exempt.clone()));
    env.push(("no_proxy".to_owned(), exempt));
    env
}

static CURRENT: RwLock<Option<Arc<Settings>>> = RwLock::new(None);

/// Makes `settings` the process's proxy for the calls that have no handle to
/// pass it through: `gh`/`git`, `/api/state`, the bot's status screen, and
/// log redaction. Called once at start of `serve` and `flow`.
pub fn install(settings: Settings) {
    for secret in settings.secrets() {
        crate::diag::add_secret(secret);
    }
    *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(settings));
}

/// The installed settings; no proxy before `install`.
pub fn current() -> Arc<Settings> {
    CURRENT
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default()
}

/// Text with the installed proxy's credentials replaced: for what a child
/// process printed, which may quote its proxy.
pub fn scrub(text: &str) -> String {
    scrub_with(text, &current().secrets())
}
fn scrub_with(text: &str, secrets: &[String]) -> String {
    secrets
        .iter()
        .fold(text.to_owned(), |text, secret| text.replace(secret, "***"))
}

/// Gives a `gh` process the proxy environment (when `github` is on).
pub fn apply_github(command: &mut std::process::Command) {
    apply_to(command, &current());
}
fn apply_to(command: &mut std::process::Command, settings: &Settings) {
    for (name, value) in settings.github_env() {
        command.env(name, value);
    }
}
/// The same for `git`, but only for the commands that talk to a remote:
/// local ones (status, diff, log, a clone from a folder) are left alone.
pub fn apply_git(command: &mut std::process::Command, args: &[&str]) {
    if git_is_network(args) {
        apply_github(command);
    }
}
/// Whether this `git` invocation can open a connection to a remote.
pub fn git_is_network(args: &[&str]) -> bool {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match *arg {
            // Options with a value in front of the command.
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" => {
                args.next();
            }
            option if option.starts_with('-') => {}
            command => {
                return matches!(
                    command,
                    "fetch" | "push" | "pull" | "clone" | "ls-remote" | "remote" | "submodule"
                ) && !(command == "remote"
                    && !args.any(|a| matches!(*a, "update" | "prune")));
            }
        }
    }
    false
}

/// A client for the gateway's own traffic. With a proxy the client has no
/// direct route, so an unreachable proxy is an error, never a quiet direct
/// connection. Without one it behaves like reqwest's default (the system's
/// own proxy variables still apply).
pub fn client(url: Option<&str>, timeout: Duration) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder().timeout(timeout);
    builder = match url {
        Some(url) => {
            let proxy = reqwest::Proxy::all(url)
                .map_err(|_| anyhow::anyhow!("invalid proxy {}", masked(url)))?;
            // Tor may need a while to build a circuit.
            builder
                .no_proxy()
                .proxy(proxy)
                .connect_timeout(Duration::from_secs(30))
        }
        None => builder.connect_timeout(Duration::from_secs(10)),
    };
    builder
        .build()
        .map_err(|_| anyhow::anyhow!("cannot build HTTP client"))
}

/// A client that never uses a proxy, whatever the environment says: for the
/// check of the gateway's own address.
pub fn direct_client(timeout: Duration) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(timeout)
        .build()
        .map_err(|_| anyhow::anyhow!("cannot build HTTP client"))
}

/// A transport error as one line for a log, naming the (masked) proxy and
/// without any credentials the error chain might quote.
pub fn describe_error(error: &dyn std::error::Error, url: &str) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(next) = source {
        text.push_str(": ");
        text.push_str(&next.to_string());
        source = next.source();
    }
    scrub_with(&text, &secrets_of(url)).replace(['\r', '\n'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn resolved(cli: Option<&str>, env: Option<&str>, config: &Config) -> Result<Option<String>> {
        Settings::resolve(cli.map(RawUrl::new).as_ref(), env, config)
            .map(|settings| settings.url().map(str::to_owned))
    }

    #[test]
    fn normalizes_urls_and_the_tor_shortcut() {
        assert_eq!(normalize("tor").unwrap(), "socks5h://127.0.0.1:9050");
        assert_eq!(
            normalize("socks5h://127.0.0.1:9150").unwrap(),
            "socks5h://127.0.0.1:9150"
        );
        assert_eq!(
            normalize("http://proxy:3128").unwrap(),
            "http://proxy:3128/"
        );
        assert_eq!(normalize("https://proxy").unwrap(), "https://proxy/");
        assert!(normalize("socks5://10.0.0.1:1080").is_ok());
    }

    #[test]
    fn refuses_bad_urls_without_echoing_them() {
        for bad in [
            "ftp://user:hunter2@host",
            "socks4://user:hunter2@host",
            "user:hunter2@host:80",
            "http://",
            "",
            "http://user:hunter2@host/path",
            "http://user:hunter2@host/?x=1",
            "not a url hunter2",
        ] {
            let error = normalize(bad).unwrap_err().to_string();
            assert!(!error.contains("hunter2"), "{bad}: {error}");
        }
    }

    #[test]
    fn plain_socks5_on_a_tor_port_warns() {
        assert!(dns_leak_warning("socks5://127.0.0.1:9050").is_some());
        assert!(dns_leak_warning("socks5://127.0.0.1:9150").is_some());
        assert!(dns_leak_warning("socks5h://127.0.0.1:9050").is_none());
        assert!(dns_leak_warning("socks5://127.0.0.1:1080").is_none());
        assert!(dns_leak_warning("http://127.0.0.1:9050").is_none());
    }

    #[test]
    fn masking_hides_login_password_and_query() {
        let text = masked("http://alice:s3cret@host:8080");
        assert_eq!(text, "http://***:***@host:8080/");
        assert!(!masked("socks5h://alice:s3cret@127.0.0.1:9050").contains("s3cret"));
        assert!(!masked("http://alice@host").contains("alice"));
        assert!(!masked("http://host/?key=s3cret").contains("s3cret"));
        assert_eq!(
            masked("socks5h://127.0.0.1:9050"),
            "socks5h://127.0.0.1:9050"
        );
        assert_eq!(masked("tor"), "tor");
        assert_eq!(masked("garbage hunter2"), "[invalid proxy URL]");
    }

    #[test]
    fn debug_output_never_shows_the_password() {
        let url = "http://alice:s3cret@host:8080";
        let config = Config {
            url: Some(url.into()),
            ..Config::default()
        };
        let settings = Settings::resolve(None, None, &config).unwrap();
        let shown = format!(
            "{config:?} {settings:?} {:?} {:?} {:?} {:?}",
            RawUrl::new(url),
            Override::parse(url).unwrap(),
            Some(RawUrl::new("garbage s3cret")),
            settings.state(),
        );
        assert!(!shown.contains("s3cret"), "{shown}");
        assert!(!shown.contains("alice"), "{shown}");
        assert!(shown.contains("***"));
    }

    #[test]
    fn state_has_no_secret() {
        let off = Settings::default().state();
        assert_eq!(off["enabled"], false);
        assert!(off["url_masked"].is_null());
        let on = Settings::with_url(Some("socks5h://alice:s3cret@127.0.0.1:9050"))
            .unwrap()
            .state();
        assert_eq!(on["enabled"], true);
        assert_eq!(on["url_masked"], "socks5h://***:***@127.0.0.1:9050");
        assert_eq!(on["telegram"], true);
        assert!(!on.to_string().contains("s3cret"));
    }

    #[test]
    fn config_precedence_is_flag_then_environment_then_file() {
        let config = Config {
            url: Some("http://config".into()),
            ..Config::default()
        };
        let pick = |cli, env| resolved(cli, env, &config).unwrap();
        assert_eq!(
            pick(Some("http://cli"), Some("http://env")).unwrap(),
            "http://cli/"
        );
        assert_eq!(pick(None, Some("http://env")).unwrap(), "http://env/");
        assert_eq!(pick(None, None).unwrap(), "http://config/");
        // An empty variable is the same as none.
        assert_eq!(pick(None, Some("  ")).unwrap(), "http://config/");
        assert_eq!(pick(Some("tor"), None).unwrap(), "socks5h://127.0.0.1:9050");
        // `off` beats the file; with nothing at all there is no proxy.
        assert_eq!(pick(Some("off"), Some("http://env")), None);
        assert_eq!(pick(None, Some("off")), None);
        assert_eq!(resolved(None, None, &Config::default()).unwrap(), None);
        assert!(resolved(Some("ftp://x"), None, &config).is_err());
    }

    #[test]
    fn config_table_parses_and_is_validated() {
        let config: Config =
            toml::from_str("url = \"tor\"\ntelegram = false\nno_proxy = [\"example.com\"]\n")
                .unwrap();
        assert!(!config.telegram && config.github && config.agents);
        config.validate().unwrap();
        assert!(toml::from_str::<Config>("unknown = 1").is_err());
        for bad in [
            "url = \"ftp://x\"",
            "no_proxy = [\"a,b\"]",
            "no_proxy = [\"\"]",
            "no_proxy = [\"a b\"]",
        ] {
            assert!(
                toml::from_str::<Config>(bad).unwrap().validate().is_err(),
                "{bad}"
            );
        }
        let home =
            crate::home::Config::parse("[proxy]\nurl = \"http://alice:s3cret@h:1\"\n").unwrap();
        assert!(!format!("{home:?}").contains("s3cret"));
        assert!(crate::home::Config::parse("[proxy]\nurl = \"nope\"\n").is_err());
    }

    fn pairs(env: &EnvPairs, name: &str) -> Vec<String> {
        env.iter()
            .filter(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
            .collect()
    }

    #[test]
    fn agent_environment_has_proxy_variables_and_loopback_exemption() {
        let config = Config {
            url: Some("socks5h://alice:s3cret@127.0.0.1:9050".into()),
            no_proxy: vec!["corp.example".into(), "LOCALHOST".into()],
            ..Config::default()
        };
        let settings = Settings::resolve(None, None, &config).unwrap();
        let env = settings.agent_env(None);
        for name in [
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            assert_eq!(
                pairs(&env, name),
                ["socks5h://alice:s3cret@127.0.0.1:9050"],
                "{name}"
            );
        }
        for name in ["NO_PROXY", "no_proxy"] {
            let list = pairs(&env, name);
            let hosts: Vec<_> = list[0].split(',').collect();
            assert_eq!(hosts, ["localhost", "127.0.0.1", "::1", "corp.example"]);
        }
        assert_eq!(env.len(), 8);
    }

    #[test]
    fn agents_flag_and_department_override() {
        let off = Config {
            url: Some("http://global:1".into()),
            agents: false,
            ..Config::default()
        };
        let settings = Settings::resolve(None, None, &off).unwrap();
        assert!(settings.agent_env(None).is_empty());
        // The department's own URL still applies.
        let own = Override::parse("http://dept:2").unwrap();
        assert_eq!(
            pairs(&settings.agent_env(Some(&own)), "HTTPS_PROXY"),
            ["http://dept:2/"]
        );
        let on = Settings::with_url(Some("http://global:1")).unwrap();
        assert_eq!(
            pairs(&on.agent_env(None), "HTTP_PROXY"),
            ["http://global:1/"]
        );
        assert_eq!(
            pairs(&on.agent_env(Some(&own)), "HTTP_PROXY"),
            ["http://dept:2/"]
        );
        // `off` sets nothing, even though the gateway has a proxy.
        assert!(on.agent_env(Some(&Override::Off)).is_empty());
        assert_eq!(Override::parse("off").unwrap(), Override::Off);
        assert_eq!(
            Override::parse("tor").unwrap(),
            Override::Url("socks5h://127.0.0.1:9050".into())
        );
        assert!(Override::parse("ftp://x").is_err());
        // No proxy at all: nothing is set.
        assert!(Settings::default().agent_env(None).is_empty());
    }

    #[test]
    fn github_environment_follows_the_github_flag() {
        let on = Settings::with_url(Some("http://p:3128")).unwrap();
        let env = on.github_env();
        assert_eq!(pairs(&env, "HTTPS_PROXY"), ["http://p:3128/"]);
        assert!(pairs(&env, "NO_PROXY")[0].contains("127.0.0.1"));
        let off = Settings::resolve(
            None,
            None,
            &Config {
                url: Some("http://p:3128".into()),
                github: false,
                ..Config::default()
            },
        )
        .unwrap();
        assert!(off.github_env().is_empty());
        assert!(Settings::default().github_env().is_empty());
    }

    fn command_env(command: &std::process::Command, name: &str) -> Option<String> {
        command
            .get_envs()
            .find(|(key, _)| key.to_string_lossy().eq_ignore_ascii_case(name))
            .and_then(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()))
    }

    #[test]
    fn child_commands_get_the_environment_only_when_github_is_on() {
        let on = Settings::with_url(Some("http://p:3128")).unwrap();
        let mut command = std::process::Command::new("gh");
        apply_to(&mut command, &on);
        assert_eq!(
            command_env(&command, "HTTPS_PROXY").as_deref(),
            Some("http://p:3128/")
        );
        assert_eq!(
            command_env(&command, "https_proxy").as_deref(),
            Some("http://p:3128/")
        );
        assert!(
            command_env(&command, "NO_PROXY")
                .unwrap()
                .contains("127.0.0.1")
        );
        let mut command = std::process::Command::new("gh");
        apply_to(&mut command, &Settings::default());
        assert!(command.get_envs().next().is_none());
    }

    #[test]
    fn only_git_commands_that_reach_a_remote_count_as_network() {
        let network = |args: &[&str]| git_is_network(args);
        for args in [
            &["fetch", "-q", "origin", "main"][..],
            &["push", "-q", "origin", "b:b"],
            &["-C", "/x", "pull"],
            &["-c", "core.quotepath=false", "ls-remote", "origin"],
            &["clone", "https://github.com/o/r.git"],
            &["remote", "update"],
        ] {
            assert!(network(args), "{args:?}");
        }
        for args in [
            &["diff", "--name-only", "a...b"][..],
            &["config", "--get", "remote.origin.url"],
            &["rev-list", "--count", "a..b"],
            &["-c", "core.quotepath=false", "diff"],
            &["--no-pager", "log", "-1"],
            &["remote", "add", "origin", "u"],
            &["remote", "get-url", "origin"],
            &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
            &[],
        ] {
            assert!(!network(args), "{args:?}");
        }
    }

    #[test]
    fn scrub_removes_the_credentials_of_the_proxy() {
        let secrets = Settings::with_url(Some("http://alice:s3cretpw@host:8080"))
            .unwrap()
            .secrets();
        let text = scrub_with(
            "fatal: unable to access via http://alice:s3cretpw@host:8080/ (alice:s3cretpw) s3cretpw",
            &secrets,
        );
        assert!(!text.contains("s3cretpw"), "{text}");
        assert!(!text.contains("alice"), "{text}");
        // Nothing to hide: the text is unchanged.
        assert_eq!(scrub_with("plain", &[]), "plain");
        assert!(
            Settings::with_url(Some("http://host:1"))
                .unwrap()
                .secrets()
                .is_empty()
        );
        // An encoded password is hidden in both spellings.
        let secrets = Settings::with_url(Some("http://bob:p%40ss%2Fword@host:1"))
            .unwrap()
            .secrets();
        let text = scrub_with("p@ss/word and p%40ss%2Fword", &secrets);
        assert!(!text.contains("p@ss") && !text.contains("p%40ss"), "{text}");
    }

    #[test]
    fn transport_errors_are_described_without_credentials() {
        #[derive(Debug)]
        struct Inner(String);
        impl std::fmt::Display for Inner {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "connect to {}", self.0)
            }
        }
        impl std::error::Error for Inner {}
        #[derive(Debug)]
        struct Outer(Inner);
        impl std::fmt::Display for Outer {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("error sending request")
            }
        }
        impl std::error::Error for Outer {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }
        let url = "http://alice:s3cretpw@127.0.0.1:9";
        let text = describe_error(&Outer(Inner(url.into())), url);
        assert!(text.contains("error sending request: connect to"), "{text}");
        assert!(
            !text.contains("s3cretpw") && !text.contains("alice"),
            "{text}"
        );
    }

    /// Serves one connection like a forward HTTP proxy: answers whatever it
    /// is asked, and reports the request it saw.
    async fn http_proxy(reply: &'static str) -> (String, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = [0; 4096];
            let len = socket.read(&mut bytes).await.unwrap();
            let request = String::from_utf8_lossy(&bytes[..len]).into_owned();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            request
        });
        (format!("http://{address}"), task)
    }

    #[tokio::test]
    async fn a_request_goes_through_the_http_proxy() {
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_address = target.local_addr().unwrap();
        let (proxy, seen) = http_proxy("{\"ok\":true}").await;
        let client = client(Some(&proxy), Duration::from_secs(5)).unwrap();
        let response = client
            .get(format!("http://{target_address}/botfake/getMe"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.text().await.unwrap(), "{\"ok\":true}");
        let request = seen.await.unwrap();
        assert!(
            request.starts_with(&format!("GET http://{target_address}/botfake/getMe ")),
            "{request}"
        );
        // The target itself was never contacted.
        assert!(
            tokio::time::timeout(Duration::from_millis(100), target.accept())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_dead_proxy_fails_the_request_instead_of_going_direct() {
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_address = target.local_addr().unwrap();
        let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_address = dead.local_addr().unwrap();
        drop(dead);
        let client = client(
            Some(&format!("http://{dead_address}")),
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(
            client
                .get(format!("http://{target_address}/botfake/getMe"))
                .send()
                .await
                .is_err()
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(200), target.accept())
                .await
                .is_err(),
            "the request must not reach the target directly"
        );
    }

    /// A SOCKS5 server for one connection that asks for no login. It records
    /// the destination the client named, then plays the destination itself.
    async fn socks5_proxy() -> (String, tokio::task::JoinHandle<(String, u16)>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = [0; 2];
            socket.read_exact(&mut head).await.unwrap();
            assert_eq!(head[0], 5);
            let mut methods = vec![0; usize::from(head[1])];
            socket.read_exact(&mut methods).await.unwrap();
            socket.write_all(&[5, 0]).await.unwrap();
            let mut request = [0; 4];
            socket.read_exact(&mut request).await.unwrap();
            assert_eq!(&request[..2], &[5, 1]);
            let host = match request[3] {
                3 => {
                    let mut len = [0; 1];
                    socket.read_exact(&mut len).await.unwrap();
                    let mut name = vec![0; usize::from(len[0])];
                    socket.read_exact(&mut name).await.unwrap();
                    String::from_utf8(name).unwrap()
                }
                1 => {
                    let mut ip = [0; 4];
                    socket.read_exact(&mut ip).await.unwrap();
                    std::net::Ipv4Addr::from(ip).to_string()
                }
                other => panic!("address type {other}"),
            };
            let mut port = [0; 2];
            socket.read_exact(&mut port).await.unwrap();
            socket
                .write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])
                .await
                .unwrap();
            let mut bytes = [0; 4096];
            let len = socket.read(&mut bytes).await.unwrap();
            assert!(String::from_utf8_lossy(&bytes[..len]).starts_with("POST /botfake/getMe"));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}")
                .await
                .unwrap();
            (host, u16::from_be_bytes(port))
        });
        (format!("{address}"), task)
    }

    #[tokio::test]
    async fn socks5h_hands_the_name_to_the_proxy() {
        let (address, seen) = socks5_proxy().await;
        // The name does not resolve here: only the proxy can know where it goes.
        let client = client(
            Some(&format!("socks5h://{address}")),
            Duration::from_secs(5),
        )
        .unwrap();
        let response = client
            .post("http://api.telegram.invalid:80/botfake/getMe")
            .send()
            .await
            .unwrap();
        assert_eq!(response.text().await.unwrap(), "{\"ok\":true}");
        assert_eq!(seen.await.unwrap(), ("api.telegram.invalid".to_owned(), 80));
    }

    #[tokio::test]
    async fn the_direct_client_talks_to_the_server_itself() {
        // The local alive check must reach the local address itself.
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = target.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = target.accept().await.unwrap();
            let mut bytes = [0; 1024];
            let len = socket.read(&mut bytes).await.unwrap();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await
                .unwrap();
            String::from_utf8_lossy(&bytes[..len]).into_owned()
        });
        let direct = direct_client(Duration::from_secs(5)).unwrap();
        let response = direct
            .get(format!("http://{address}/api/alive"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.text().await.unwrap(), "ok");
        // Origin-form request: it went to the server, not to a proxy.
        assert!(task.await.unwrap().starts_with("GET /api/alive "));
    }
}
