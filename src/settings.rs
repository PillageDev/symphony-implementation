use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{Config, normalize_state};

pub const MAX_RUN_SETTINGS_BYTES: usize = 64 * 1024;
pub type RunOverrides = BTreeMap<String, Value>;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunSettings {
    max_concurrent_agents: usize,
    max_concurrent_agents_by_state: BTreeMap<String, usize>,
    max_turns: u32,
    max_runs_per_issue: u32,
    max_tokens_per_run: Option<u64>,
    max_daily_tokens: Option<u64>,
    max_total_tokens: Option<u64>,
    max_retry_backoff_ms: u64,
    poll_interval_ms: u64,
    hook_timeout_ms: u64,
    read_timeout_ms: u64,
    turn_timeout_ms: u64,
    stall_timeout_ms: i64,
    codex_model: Option<String>,
}

impl RunSettings {
    pub fn from_config(config: &Config) -> Self {
        Self {
            max_concurrent_agents: config.agent.max_concurrent_agents,
            max_concurrent_agents_by_state: config
                .agent
                .max_concurrent_agents_by_state
                .iter()
                .map(|(state, limit)| (state.clone(), *limit))
                .collect(),
            max_turns: config.agent.max_turns,
            max_runs_per_issue: config.agent.max_runs_per_issue,
            max_tokens_per_run: config.agent.max_tokens_per_run,
            max_daily_tokens: config.agent.max_daily_tokens,
            max_total_tokens: config.agent.max_total_tokens,
            max_retry_backoff_ms: config.agent.max_retry_backoff_ms,
            poll_interval_ms: config.polling.interval_ms,
            hook_timeout_ms: config.hooks.timeout_ms,
            read_timeout_ms: config.codex.read_timeout_ms,
            turn_timeout_ms: config.codex.turn_timeout_ms,
            stall_timeout_ms: config.codex.stall_timeout_ms,
            codex_model: config.codex.model.clone(),
        }
    }

    pub fn apply(self, config: &mut Config) -> Result<()> {
        config.agent.max_concurrent_agents = self.max_concurrent_agents;
        config.agent.max_concurrent_agents_by_state =
            self.max_concurrent_agents_by_state.into_iter().collect();
        config.agent.max_turns = self.max_turns;
        config.agent.max_runs_per_issue = self.max_runs_per_issue;
        config.agent.max_tokens_per_run = self.max_tokens_per_run;
        config.agent.max_daily_tokens = self.max_daily_tokens;
        config.agent.max_total_tokens = self.max_total_tokens;
        config.agent.max_retry_backoff_ms = self.max_retry_backoff_ms;
        config.polling.interval_ms = self.poll_interval_ms;
        config.hooks.timeout_ms = self.hook_timeout_ms;
        config.codex.read_timeout_ms = self.read_timeout_ms;
        config.codex.turn_timeout_ms = self.turn_timeout_ms;
        config.codex.stall_timeout_ms = self.stall_timeout_ms;
        config.codex.model = self.codex_model;
        config.validate_dispatch()
    }

    pub fn resolve(&self, overrides: &RunOverrides) -> Result<Self> {
        let mut values = serde_json::to_value(self)?;
        for (key, value) in overrides {
            let field = values.get_mut(key).context("Unknown run setting.")?;
            *field = value.clone();
        }
        let mut settings: Self = serde_json::from_value(values)
            .map_err(|_| anyhow::anyhow!("Enter a valid value for each run setting."))?;
        if overrides.contains_key("codex_model") {
            settings.codex_model = settings.codex_model.map(|value| value.trim().to_owned());
            if let Some(model) = &settings.codex_model {
                ensure!(
                    model.len() <= 200 && !model.chars().any(char::is_control),
                    "Enter a Codex model identifier of at most 200 bytes."
                );
            }
            settings.codex_model = settings.codex_model.filter(|model| !model.is_empty());
        }
        if overrides.contains_key("max_concurrent_agents_by_state") {
            let mut limits = BTreeMap::new();
            for (name, limit) in settings.max_concurrent_agents_by_state {
                let name = normalize_state(&name);
                ensure!(
                    !name.is_empty() && name.len() <= 200 && !name.chars().any(char::is_control),
                    "Enter a state name for every concurrency limit."
                );
                ensure!(limit > 0, "Each state limit must be at least 1.");
                ensure!(
                    limits.insert(name, limit).is_none(),
                    "Set only one concurrency limit for each state."
                );
            }
            settings.max_concurrent_agents_by_state = limits;
        }

        Ok(settings)
    }

    pub fn update(
        &self,
        mut overrides: RunOverrides,
        changes: RunOverrides,
    ) -> Result<(RunOverrides, Self)> {
        overrides.extend(
            changes
                .iter()
                .map(|(key, value)| (key.clone(), value.clone())),
        );
        let settings = self.resolve(&overrides)?;
        let defaults = serde_json::to_value(self)?;
        let normalized = serde_json::to_value(&settings)?;
        for key in changes.into_keys() {
            if normalized[&key] == defaults[&key] {
                overrides.remove(&key);
            } else {
                overrides.insert(key.clone(), normalized[&key].clone());
            }
        }
        Ok((overrides, settings))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn saving_one_setting_preserves_other_overrides_and_workflow_defaults() {
        let mut defaults = RunSettings {
            max_concurrent_agents: 10,
            max_concurrent_agents_by_state: BTreeMap::new(),
            max_turns: 20,
            max_runs_per_issue: 3,
            max_tokens_per_run: Some(25_000),
            max_daily_tokens: None,
            max_total_tokens: None,
            max_retry_backoff_ms: 300_000,
            poll_interval_ms: 30_000,
            hook_timeout_ms: 60_000,
            read_timeout_ms: 5000,
            turn_timeout_ms: 3_600_000,
            stall_timeout_ms: 300_000,
            codex_model: Some("workflow-model".into()),
        };
        let (overrides, saved) = defaults
            .update(
                RunOverrides::new(),
                RunOverrides::from([("max_tokens_per_run".into(), Value::Null)]),
            )
            .unwrap();
        assert_eq!(saved.max_tokens_per_run, None);
        assert_eq!(saved.codex_model.as_deref(), Some("workflow-model"));

        defaults.max_turns = 30;
        defaults.max_tokens_per_run = None;
        let (overrides, saved) = defaults
            .update(
                overrides,
                RunOverrides::from([("max_concurrent_agents".into(), json!(4))]),
            )
            .unwrap();
        assert_eq!(saved.max_turns, 30);
        assert_eq!(saved.max_concurrent_agents, 4);
        assert_eq!(overrides.get("max_tokens_per_run"), Some(&Value::Null));

        defaults.max_tokens_per_run = Some(50_000);
        assert_eq!(
            defaults.resolve(&overrides).unwrap().max_tokens_per_run,
            None
        );
        let (overrides, saved) = defaults
            .update(
                overrides,
                RunOverrides::from([("max_tokens_per_run".into(), json!(50_000))]),
            )
            .unwrap();
        assert!(!overrides.contains_key("max_tokens_per_run"));
        assert_eq!(saved.max_tokens_per_run, Some(50_000));
    }
}
