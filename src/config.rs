use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use serde_yaml_ng::{Mapping, Value};
use std::{
    collections::HashMap,
    env, fs,
    io::Read,
    net::{IpAddr, Ipv4Addr},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::OnceLock,
};
use url::Url;

const LINEAR_ENDPOINT: &str = "https://api.linear.app/graphql";
const LINEAR_SECRET: &str = "LINEAR_API_KEY";
const LINEAR_SECRET_FILE: &str = "LINEAR_API_KEY_FILE";
const FALLBACK_PROMPT: &str = "You are working on an issue from the configured tracker.";

#[derive(Clone)]
pub struct Config {
    pub tracker: Tracker,
    pub polling: Polling,
    pub workspace: WorkspaceConfig,
    pub hooks: Hooks,
    pub agent: Agent,
    pub codex: Codex,
    pub server: Server,
    prompt_template: String,
}

#[derive(Clone)]
pub struct Tracker {
    pub kind: String,
    pub provider: Mapping,
    pub endpoint: String,
    pub api_key: String,
    pub project_slug: String,
    pub assignee: Option<String>,
    pub active_states: Vec<String>,
    pub terminal_states: Vec<String>,
    pub required_labels: Vec<String>,
    pub secret_env: Vec<String>,
}

#[derive(Clone, Deserialize)]
#[serde(default)]
pub struct Polling {
    pub interval_ms: u64,
}

impl Default for Polling {
    fn default() -> Self {
        Self {
            interval_ms: 30_000,
        }
    }
}

#[derive(Clone)]
pub struct WorkspaceConfig {
    pub root: PathBuf,
}

#[derive(Clone, Deserialize)]
#[serde(default)]
pub struct Hooks {
    pub after_create: Option<String>,
    pub before_run: Option<String>,
    pub after_run: Option<String>,
    pub before_remove: Option<String>,
    pub timeout_ms: u64,
}

impl Default for Hooks {
    fn default() -> Self {
        Self {
            after_create: None,
            before_run: None,
            after_run: None,
            before_remove: None,
            timeout_ms: 60_000,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(default)]
pub struct Agent {
    pub max_concurrent_agents: usize,
    pub max_turns: u32,
    pub max_retry_backoff_ms: u64,
    #[serde(deserialize_with = "state_limits")]
    pub max_concurrent_agents_by_state: HashMap<String, usize>,
    pub max_total_tokens: Option<u64>,
    pub max_tokens_per_run: Option<u64>,
    pub max_daily_tokens: Option<u64>,
}

impl Default for Agent {
    fn default() -> Self {
        Self {
            max_concurrent_agents: 10,
            max_turns: 20,
            max_retry_backoff_ms: 300_000,
            max_concurrent_agents_by_state: HashMap::new(),
            max_total_tokens: None,
            max_tokens_per_run: None,
            max_daily_tokens: None,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(default)]
pub struct Codex {
    pub command: String,
    pub approval_policy: Json,
    pub thread_sandbox: Json,
    pub turn_sandbox_policy: Option<Json>,
    pub turn_timeout_ms: u64,
    pub read_timeout_ms: u64,
    pub stall_timeout_ms: i64,
}

impl Default for Codex {
    fn default() -> Self {
        Self {
            command: "codex app-server".into(),
            approval_policy: json!("never"),
            thread_sandbox: json!("workspace-write"),
            turn_sandbox_policy: None,
            turn_timeout_ms: 3_600_000,
            read_timeout_ms: 5_000,
            stall_timeout_ms: 300_000,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(default)]
pub struct Server {
    pub port: Option<u16>,
    pub host: IpAddr,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            port: None,
            host: Ipv4Addr::LOCALHOST.into(),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct FrontMatter {
    tracker: RawTracker,
    workspace: RawWorkspace,
    polling: Polling,
    hooks: Hooks,
    agent: Agent,
    codex: Codex,
    server: Server,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawTracker {
    kind: String,
    provider: Mapping,
    active_states: Option<Vec<String>>,
    terminal_states: Option<Vec<String>>,
    required_labels: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawWorkspace {
    root: Option<String>,
}

impl Config {
    pub fn parse(path: &Path, source: &str) -> Result<Self> {
        let (mut mapping, prompt) = split_workflow(source)?;
        let codex = mapping.get("codex").and_then(Value::as_mapping);
        let explicit_turn_sandbox =
            codex.is_some_and(|map| map.contains_key("turn_sandbox_policy"));
        expand_sections(&mut mapping)?;
        let raw: FrontMatter = serde_yaml_ng::from_value(Value::Mapping(mapping))
            .map_err(|error| yaml_error("invalid workflow setting", &error))?;
        let mut codex = raw.codex;
        if !explicit_turn_sandbox && codex.thread_sandbox == "workspace-write" {
            codex.turn_sandbox_policy = Some(json!({
                "type": "workspaceWrite",
                "writableRoots": [],
                "networkAccess": false,
                "excludeTmpdirEnvVar": true,
                "excludeSlashTmp": true
            }));
        }
        let config = Self {
            tracker: Tracker::from_raw(raw.tracker)?,
            polling: raw.polling,
            workspace: WorkspaceConfig {
                root: workspace_root(path, raw.workspace.root.as_deref())?,
            },
            hooks: raw.hooks,
            agent: raw.agent,
            codex,
            server: raw.server,
            prompt_template: prompt.into(),
        };
        config.validate_ranges()?;
        Ok(config)
    }

    fn validate_ranges(&self) -> Result<()> {
        for (field, value) in [
            ("polling.interval_ms", self.polling.interval_ms),
            ("hooks.timeout_ms", self.hooks.timeout_ms),
            ("agent.max_turns", u64::from(self.agent.max_turns)),
            (
                "agent.max_retry_backoff_ms",
                self.agent.max_retry_backoff_ms,
            ),
            ("codex.read_timeout_ms", self.codex.read_timeout_ms),
            ("codex.turn_timeout_ms", self.codex.turn_timeout_ms),
        ] {
            ensure!(
                (1..=i64::MAX as u64).contains(&value),
                "workflow_parse_error: {field} must be a positive integer"
            );
        }
        Ok(())
    }

    pub fn validate_dispatch(&self) -> Result<()> {
        self.validate_ranges()?;
        self.tracker.validate()?;
        ensure!(
            !self.codex.command.trim().is_empty(),
            "workflow_parse_error: codex.command cannot be empty"
        );
        Ok(())
    }

    pub fn render_prompt(&self, issue: &impl Serialize, attempt: Option<u32>) -> Result<String> {
        static PARSER: OnceLock<std::result::Result<liquid::Parser, liquid::Error>> =
            OnceLock::new();
        let parser = PARSER
            .get_or_init(|| {
                use liquid_lib::stdlib::{IfBlock, UnlessBlock};
                liquid::ParserBuilder::with_stdlib()
                    .block(strict_liquid::StrictBlock(IfBlock::new()))
                    .block(strict_liquid::StrictBlock(UnlessBlock::new()))
                    .build()
            })
            .as_ref()
            .map_err(|_| {
                anyhow::anyhow!("template_parse_error: cannot initialize Liquid parser")
            })?;
        let body = if self.prompt_template.is_empty() {
            FALLBACK_PROMPT
        } else {
            &self.prompt_template
        };
        let template = parser.parse(body).context("template_parse_error")?;
        #[derive(Serialize)]
        struct PromptValues<'a, I> {
            issue: &'a I,
            attempt: Option<u32>,
        }
        let values = liquid::to_object(&PromptValues { issue, attempt }).map_err(|_| {
            anyhow::anyhow!("template_render_error: invalid issue or attempt value")
        })?;
        template
            .render(&values)
            .map_err(|error| anyhow::anyhow!("template_render_error: {}", error))
    }
}

impl Tracker {
    fn from_raw(raw: RawTracker) -> Result<Self> {
        let RawTracker {
            kind,
            provider,
            active_states,
            terminal_states,
            required_labels,
        } = raw;
        let key_setting = provider_string(&provider, "api_key")?;
        let mut secret_env = vec![LINEAR_SECRET.into(), LINEAR_SECRET_FILE.into()];
        if let Some(name) = key_setting.and_then(env_name)
            && ![LINEAR_SECRET, LINEAR_SECRET_FILE].contains(&name)
        {
            secret_env.push(name.into());
        }
        let api_key = match key_setting {
            Some(value) => string_value(value),
            None => linear_secret()?,
        };
        Ok(Self {
            kind,
            endpoint: provider_string(&provider, "endpoint")?
                .map(string_value)
                .unwrap_or_else(|| LINEAR_ENDPOINT.into()),
            project_slug: provider_string(&provider, "project_slug")?
                .map(string_value)
                .unwrap_or_default(),
            assignee: provider_string(&provider, "assignee")?.map(string_value),
            provider,
            api_key,
            active_states: active_states
                .unwrap_or_else(|| ["Todo", "In Progress"].map(String::from).to_vec()),
            terminal_states: terminal_states.unwrap_or_else(|| {
                ["Closed", "Cancelled", "Canceled", "Duplicate", "Done"]
                    .map(String::from)
                    .to_vec()
            }),
            required_labels,
            secret_env,
        })
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            !self.kind.trim().is_empty(),
            "invalid_tracker_config: tracker.kind is required"
        );
        ensure!(
            self.kind == "linear",
            "unsupported_tracker_kind: only linear is supported"
        );
        ensure!(
            !self.api_key.trim().is_empty(),
            "missing_tracker_secret: set tracker.provider.api_key, LINEAR_API_KEY or LINEAR_API_KEY_FILE"
        );
        ensure!(
            self.api_key.bytes().all(|byte| byte.is_ascii_graphic()),
            "invalid_tracker_config: Linear API key contains invalid characters"
        );
        ensure!(
            !self.project_slug.trim().is_empty(),
            "invalid_tracker_config: tracker.provider.project_slug is required"
        );
        if let Some(assignee) = self.assignee.as_deref() {
            ensure!(
                !assignee.trim().is_empty() && !assignee.trim().eq_ignore_ascii_case("me"),
                "invalid_tracker_config: tracker.provider.assignee must specify an ID or email"
            );
        }
        let endpoint = Url::parse(&self.endpoint).map_err(|_| {
            anyhow::anyhow!("invalid_tracker_config: tracker.provider.endpoint must be a valid URL")
        })?;
        let local = endpoint.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        });
        ensure!(
            (endpoint.scheme() == "https" || (endpoint.scheme() == "http" && local))
                && endpoint.host().is_some()
                && !endpoint.cannot_be_a_base()
                && endpoint.username().is_empty()
                && endpoint.password().is_none()
                && endpoint.query().is_none()
                && endpoint.fragment().is_none(),
            "invalid_tracker_config: tracker.provider.endpoint requires an HTTPS URL without credentials, query or fragment (HTTP is supported on loopback)"
        );
        Ok(())
    }
}

fn linear_secret() -> Result<String> {
    if let Ok(secret) = env::var(LINEAR_SECRET)
        && !secret.trim().is_empty()
    {
        return Ok(secret);
    }
    let Some(path) = env::var_os(LINEAR_SECRET_FILE).filter(|value| !value.is_empty()) else {
        return Ok(String::new());
    };
    const MAX_SECRET_BYTES: u64 = 16 * 1024;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .context("missing_tracker_secret: cannot open LINEAR_API_KEY_FILE")?;
    let metadata = file
        .metadata()
        .context("missing_tracker_secret: cannot inspect LINEAR_API_KEY_FILE")?;
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_SECRET_BYTES,
        "invalid_tracker_config: LINEAR_API_KEY_FILE must be a small regular file"
    );
    let mut secret = String::new();
    file.take(MAX_SECRET_BYTES + 1)
        .read_to_string(&mut secret)
        .context("missing_tracker_secret: cannot read LINEAR_API_KEY_FILE as text")?;
    ensure!(
        secret.len() as u64 <= MAX_SECRET_BYTES,
        "invalid_tracker_config: LINEAR_API_KEY_FILE is too large"
    );
    Ok(secret.trim().into())
}

fn provider_string<'a>(mapping: &'a Mapping, key: &str) -> Result<Option<&'a str>> {
    mapping
        .get(key)
        .map(|value| {
            value.as_str().ok_or_else(|| {
                anyhow::anyhow!("invalid_tracker_config: tracker.provider.{key} must be a string")
            })
        })
        .transpose()
}

fn split_workflow(source: &str) -> Result<(Mapping, &str)> {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let mut lines = source.split_inclusive('\n');
    let Some(opening) = lines.next().filter(|line| line.trim_end() == "---") else {
        return Ok((Mapping::new(), source.trim()));
    };

    let mut end = opening.len();
    for line in lines {
        if line.trim_end() == "---" {
            let yaml = &source[opening.len()..end];
            let prompt = source[end + line.len()..].trim();
            if yaml.lines().all(|line| {
                let line = line.trim();
                line.is_empty() || line.starts_with('#')
            }) {
                return Ok((Mapping::new(), prompt));
            }
            let value: Value = serde_yaml_ng::from_str(yaml)
                .map_err(|error| yaml_error("invalid YAML front matter", &error))?;
            let Value::Mapping(map) = value else {
                bail!("workflow_front_matter_not_a_map: expected a YAML mapping");
            };
            return Ok((map, prompt));
        }
        end += line.len();
    }
    bail!("workflow_parse_error: YAML front matter is missing its closing delimiter")
}

fn yaml_error(message: &str, error: &serde_yaml_ng::Error) -> anyhow::Error {
    if let Some(location) = error.location() {
        anyhow::anyhow!(
            "workflow_parse_error: {message} at line {}, column {}",
            location.line() + 1,
            location.column()
        )
    } else {
        anyhow::anyhow!("workflow_parse_error: {message}")
    }
}

fn env_name(value: &str) -> Option<&str> {
    let name = value.strip_prefix('$')?;
    let mut chars = name.bytes();
    let first = chars.next()?;
    ((first == b'_' || first.is_ascii_alphabetic())
        && chars.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric()))
    .then_some(name)
}

fn string_value(value: &str) -> String {
    match env_name(value) {
        Some(name) => env::var(name).unwrap_or_default(),
        None => value.to_owned(),
    }
}

fn expand_sections(mapping: &mut Mapping) -> Result<()> {
    for (section, fields) in [
        ("tracker", &["kind"][..]),
        ("polling", &["interval_ms"][..]),
        ("hooks", &["timeout_ms"][..]),
        (
            "agent",
            &[
                "max_concurrent_agents",
                "max_turns",
                "max_retry_backoff_ms",
                "max_total_tokens",
                "max_tokens_per_run",
                "max_daily_tokens",
            ][..],
        ),
        (
            "codex",
            &["turn_timeout_ms", "read_timeout_ms", "stall_timeout_ms"][..],
        ),
        ("server", &["host", "port"][..]),
    ] {
        let Some(section_map) = mapping.get_mut(section).and_then(Value::as_mapping_mut) else {
            continue;
        };
        for field in fields {
            let Some(value) = section_map.get_mut(*field) else {
                continue;
            };
            let Some(name) = value.as_str().and_then(env_name) else {
                continue;
            };
            let resolved = env::var(name).with_context(|| {
                format!(
                    "workflow_parse_error: environment reference for {section}.{field} is missing"
                )
            })?;
            *value = if *field == "kind" || *field == "host" {
                Value::String(resolved)
            } else if let Ok(number) = resolved.parse::<i64>() {
                Value::Number(number.into())
            } else if let Ok(number) = resolved.parse::<u64>() {
                Value::Number(number.into())
            } else {
                bail!(
                    "workflow_parse_error: environment reference for {section}.{field} must be an integer"
                );
            };
        }
    }
    Ok(())
}

fn workspace_root(path: &Path, value: Option<&str>) -> Result<PathBuf> {
    let root = match value {
        Some(value) => {
            let expanded = string_value(value);
            ensure!(
                !expanded.trim().is_empty(),
                "workflow_parse_error: workspace.root cannot be empty"
            );
            if expanded == "~" || expanded.starts_with("~/") {
                let home = env::var_os("HOME")
                    .filter(|home| !home.is_empty())
                    .context("workflow_parse_error: HOME required to expand workspace.root")?;
                let mut root = PathBuf::from(home);
                if let Some(tail) = expanded.strip_prefix("~/") {
                    root.push(tail.trim_start_matches('/'));
                }
                root
            } else {
                PathBuf::from(expanded)
            }
        }
        None => env::temp_dir().join("symphony_workspaces"),
    };
    let root = if root.is_absolute() {
        root
    } else {
        let path = std::path::absolute(path)?;
        path.parent()
            .context("workflow_parse_error: workflow has no parent directory")?
            .join(root)
    };

    let mut cleaned = PathBuf::new();
    for part in root.components() {
        if part == std::path::Component::ParentDir {
            let _ = cleaned.pop();
        } else if part != std::path::Component::CurDir {
            cleaned.push(part.as_os_str());
        }
    }
    ensure!(
        cleaned.is_absolute() && cleaned.parent().is_some(),
        "workflow_parse_error: workspace.root must be an absolute non-root directory"
    );
    Ok(cleaned)
}

pub fn normalize_state(state: &str) -> String {
    state.trim().to_lowercase()
}

fn state_limits<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<HashMap<String, usize>, D::Error> {
    let map = Mapping::deserialize(deserializer)?;
    Ok(map
        .into_iter()
        .filter_map(|(name, value)| {
            let name = normalize_state(name.as_str()?);
            let limit = usize::try_from(value.as_u64()?).ok()?;
            (!name.is_empty() && limit > 0).then_some((name, limit))
        })
        .collect())
}

mod strict_liquid {
    use liquid_core::{
        BlockReflection, Error, Language, ParseBlock, Renderable, Result, Runtime,
        model::{KString, KStringCow, KStringRef, ScalarCow, Value, ValueCow},
        parser::{TagBlock, TagTokenIter},
        runtime::{PartialStore, Registers},
    };
    use std::{cell::Cell, collections::BTreeSet, io::Write};

    // Liquid's plain `if value` and `unless value` treat a missing lookup as false.
    // Keep Liquid's conditional grammar while rejecting unresolved lookups during rendering.
    #[derive(Clone)]
    pub(super) struct StrictBlock<B>(pub B);

    impl<B: ParseBlock + Clone + 'static> ParseBlock for StrictBlock<B> {
        fn parse(
            &self,
            arguments: TagTokenIter<'_>,
            block: TagBlock<'_, '_>,
            options: &Language,
        ) -> Result<Box<dyn Renderable>> {
            self.0
                .parse(arguments, block, options)
                .map(|inner| Box::new(StrictConditional(inner)) as Box<dyn Renderable>)
        }

        fn reflection(&self) -> &dyn BlockReflection {
            self.0.reflection()
        }
    }

    #[derive(Debug)]
    struct StrictConditional(Box<dyn Renderable>);

    impl Renderable for StrictConditional {
        fn render_to(&self, writer: &mut dyn Write, runtime: &dyn Runtime) -> Result<()> {
            let strict = StrictLookup {
                runtime,
                missing_variable: Cell::new(false),
            };
            self.0.render_to(writer, &strict)?;
            if strict.missing_variable.get() {
                return Err(Error::with_msg("unknown variable in Liquid conditional"));
            }
            Ok(())
        }
    }

    struct StrictLookup<'a> {
        runtime: &'a dyn Runtime,
        missing_variable: Cell<bool>,
    }

    impl Runtime for StrictLookup<'_> {
        fn partials(&self) -> &dyn PartialStore {
            self.runtime.partials()
        }

        fn name(&self) -> Option<KStringRef<'_>> {
            self.runtime.name()
        }

        fn roots(&self) -> BTreeSet<KStringCow<'_>> {
            self.runtime.roots()
        }

        fn try_get(&self, path: &[ScalarCow<'_>]) -> Option<ValueCow<'_>> {
            let result = self.runtime.try_get(path);
            if result.is_none() {
                self.missing_variable.set(true);
            }
            result
        }

        fn get(&self, path: &[ScalarCow<'_>]) -> Result<ValueCow<'_>> {
            self.runtime.get(path)
        }

        fn set_global(&self, name: KString, value: Value) -> Option<Value> {
            self.runtime.set_global(name, value)
        }

        fn set_index(&self, name: KString, value: Value) -> Option<Value> {
            self.runtime.set_index(name, value)
        }

        fn get_index(&self, name: &str) -> Option<ValueCow<'_>> {
            self.runtime.get_index(name)
        }

        fn registers(&self) -> &Registers {
            self.runtime.registers()
        }
    }
}
