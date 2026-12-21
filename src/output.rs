use std::{
    borrow::Cow,
    collections::VecDeque,
    env,
    io::{self, Write},
    sync::{LazyLock, Mutex},
};

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;

use crate::config::Config;

const MAX_ENTRIES: usize = 160;
const MAX_BYTES: usize = 192 * 1024;
const MAX_TEXT_BYTES: usize = 64 * 1024;
const MAX_LABEL_BYTES: usize = 8 * 1024;

static KEY_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|\z)",
    )
    .expect("valid private key expression")
});
static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:Bearer[ \t]+|gh[pousr]_|github_pat_|sk-)[a-z0-9._~+/=\-]{12,}")
        .expect("valid token expression")
});

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Message,
    Command,
    Change,
    Tool,
}

struct Entry {
    turn: String,
    item: String,
    content: OutputEntry,
    text_full: bool,
}

#[derive(Clone, Serialize)]
struct OutputEntry {
    sequence: u64,
    at: DateTime<Utc>,
    kind: Kind,
    label: Option<String>,
    text: String,
    exit_code: Option<i64>,
    complete: bool,
    truncated: bool,
}

impl Entry {
    fn bytes(&self) -> usize {
        self.content.text.len() + self.content.label.as_ref().map_or(0, String::len)
    }
}

#[derive(Default)]
struct Buffer {
    entries: VecDeque<Entry>,
    sequence: u64,
    revision: u64,
    bytes: usize,
    evicted: bool,
}

#[derive(Serialize)]
pub struct OutputView {
    entries: Vec<OutputEntry>,
    revision: u64,
    truncated: bool,
}

// The transcript is only exposed via its authenticated endpoint. Activity and
// failure logs continue to record sanitized summaries.
pub struct Transcript {
    pub id: String,
    buffer: Mutex<Buffer>,
    secrets: Vec<String>,
}

struct Update<'a> {
    kind: Kind,
    label: Option<Cow<'a, str>>,
    text: Option<Cow<'a, str>>,
    append: bool,
    complete: bool,
    exit_code: Option<i64>,
    truncated: bool,
}

impl Transcript {
    pub fn new(id: String, config: &Config) -> Self {
        let names = [
            "OPENAI_API_KEY",
            "CODEX_API_KEY",
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "SYMPHONY_DASHBOARD_TOKEN",
            "SYMPHONY_REMOTE_SSH_KEY",
        ];
        let mut secrets = vec![config.tracker.api_key.clone()];
        secrets.extend(
            config
                .tracker
                .secret_env
                .iter()
                .map(String::as_str)
                .chain(names)
                .filter(|name| !name.ends_with("_FILE"))
                .filter_map(|name| env::var(name).ok()),
        );
        let mut secrets: Vec<_> = secrets
            .into_iter()
            .flat_map(|value| {
                let lines: Vec<_> = value
                    .lines()
                    .map(str::trim)
                    .filter(|line| line.len() >= 16)
                    .map(str::to_owned)
                    .collect();
                std::iter::once(value.trim().to_owned()).chain(lines)
            })
            .filter(|value| !value.is_empty())
            .collect();
        secrets.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        secrets.dedup();
        Self {
            id,
            buffer: Mutex::default(),
            secrets,
        }
    }

    pub fn observe(&self, method: &str, params: &Value) {
        let Some(turn) = params["turnId"].as_str().filter(|id| id.len() <= 200) else {
            return;
        };
        let update = match method {
            "item/agentMessage/delta" => delta(params, Kind::Message),
            "item/commandExecution/outputDelta" => delta(params, Kind::Command),
            "item/fileChange/outputDelta" => delta(params, Kind::Change),
            "item/started" | "item/completed" => {
                item_update(&params["item"], method == "item/completed")
            }
            _ => None,
        };
        if let Some((item, update)) = update
            && !item.is_empty()
            && item.len() <= 200
        {
            self.record(turn, item, update);
        }
    }

    fn record(&self, turn: &str, item: &str, update: Update<'_>) {
        let mut buffer = self
            .buffer
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let index = buffer
            .entries
            .iter()
            .position(|entry| entry.turn == turn && entry.item == item)
            .unwrap_or_else(|| {
                buffer.sequence += 1;
                let sequence = buffer.sequence;
                buffer.entries.push_back(Entry {
                    turn: turn.to_owned(),
                    item: item.to_owned(),
                    content: OutputEntry {
                        sequence,
                        at: Utc::now(),
                        kind: update.kind,
                        label: None,
                        text: String::new(),
                        exit_code: None,
                        complete: false,
                        truncated: false,
                    },
                    text_full: false,
                });
                buffer.entries.len() - 1
            });
        let entry = &mut buffer.entries[index];
        if entry.content.complete {
            return;
        }
        let previous = entry.bytes();
        if let Some(label) = update.label {
            let end = label.floor_char_boundary(MAX_LABEL_BYTES);
            entry.content.truncated |= end < label.len();
            entry.content.label = Some(label[..end].to_owned());
        }
        if let Some(text) = update.text
            && (!update.append || !entry.text_full)
        {
            if !update.append {
                entry.content.text.clear();
            }
            let room = MAX_TEXT_BYTES - entry.content.text.len();
            let end = text.floor_char_boundary(room);
            entry.content.text.push_str(&text[..end]);
            entry.text_full = end < text.len() || update.truncated;
            entry.content.truncated |= end < text.len();
        }
        entry.content.truncated |= update.truncated;
        entry.content.complete = update.complete;
        entry.content.exit_code = update.exit_code;
        let current = entry.bytes();
        buffer.bytes = buffer.bytes - previous + current;
        while buffer.entries.len() > MAX_ENTRIES || buffer.bytes > MAX_BYTES {
            if let Some(oldest) = buffer.entries.pop_front() {
                buffer.bytes -= oldest.bytes();
                buffer.evicted = true;
            }
        }
        buffer.revision += 1;
    }

    pub fn view(&self) -> OutputView {
        let buffer = self
            .buffer
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut view = OutputView {
            entries: buffer
                .entries
                .iter()
                .map(|entry| entry.content.clone())
                .collect(),
            revision: buffer.revision,
            truncated: buffer.evicted,
        };
        drop(buffer);
        for entry in &mut view.entries {
            view.truncated |= entry.truncated;
            entry.text = self.redact(&entry.text, !entry.complete || entry.truncated);
            if let Some(label) = &mut entry.label {
                *label = self.redact(label, entry.truncated);
            }
        }
        view
    }

    fn redact(&self, value: &str, may_end_mid_secret: bool) -> String {
        let mut value = KEY_BLOCK.replace_all(value, "[redacted]").into_owned();
        for secret in &self.secrets {
            value = value.replace(secret, "[redacted]");
            if may_end_mid_secret
                && let Some(end) = secret
                    .char_indices()
                    .rev()
                    .map(|(index, _)| index)
                    .take_while(|index| *index >= 4)
                    .find(|index| value.ends_with(&secret[..*index]))
            {
                value.truncate(value.len() - end);
                value.push_str("[redacted]");
            }
        }
        TOKEN.replace_all(&value, "[redacted]").into_owned()
    }
}

fn delta(params: &Value, kind: Kind) -> Option<(&str, Update<'_>)> {
    let text = params["delta"].as_str().filter(|text| !text.is_empty())?;
    Some((
        params["itemId"].as_str()?,
        Update {
            kind,
            label: None,
            text: Some(Cow::Borrowed(text)),
            append: true,
            complete: false,
            exit_code: None,
            truncated: false,
        },
    ))
}

fn item_update(item: &Value, complete: bool) -> Option<(&str, Update<'_>)> {
    let (kind, label, text, truncated) = match item["type"].as_str()? {
        "agentMessage" => (
            Kind::Message,
            None,
            item["text"].as_str().map(Cow::Borrowed),
            false,
        ),
        "commandExecution" => (
            Kind::Command,
            item["command"].as_str().map(Cow::Borrowed),
            item["aggregatedOutput"].as_str().map(Cow::Borrowed),
            false,
        ),
        "fileChange" => structured_update(Kind::Change, None, item.get("changes")),
        "mcpToolCall" => structured_update(
            Kind::Tool,
            item["tool"].as_str(),
            item.get("result")
                .filter(|value| !value.is_null())
                .or_else(|| item.get("error")),
        ),
        "dynamicToolCall" => {
            structured_update(Kind::Tool, item["tool"].as_str(), item.get("contentItems"))
        }
        _ => return None,
    };
    Some((
        item["id"].as_str()?,
        Update {
            kind,
            label,
            text: text.filter(|text| !text.is_empty()),
            append: false,
            complete,
            exit_code: item["exitCode"].as_i64(),
            truncated,
        },
    ))
}

fn structured_update<'a>(
    kind: Kind,
    label: Option<&'a str>,
    value: Option<&Value>,
) -> (Kind, Option<Cow<'a, str>>, Option<Cow<'a, str>>, bool) {
    let mut output = BoundedJson(Vec::new());
    let truncated = value
        .filter(|value| !value.is_null())
        .is_some_and(|value| serde_json::to_writer_pretty(&mut output, value).is_err());
    let text = if output.0.is_empty() {
        None
    } else {
        match String::from_utf8(output.0) {
            Ok(text) => Some(Cow::Owned(text)),
            Err(error) => {
                let length = error.utf8_error().valid_up_to();
                let mut bytes = error.into_bytes();
                bytes.truncate(length);
                String::from_utf8(bytes).ok().map(Cow::Owned)
            }
        }
    };
    (kind, label.map(Cow::Borrowed), text, truncated)
}

struct BoundedJson(Vec<u8>);

impl Write for BoundedJson {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = bytes.len().min(MAX_TEXT_BYTES - self.0.len());
        if count == 0 && !bytes.is_empty() {
            return Err(io::Error::other("output buffer is full"));
        }
        self.0.extend_from_slice(&bytes[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn output() -> Transcript {
        Transcript {
            id: "fixture".into(),
            buffer: Mutex::default(),
            secrets: vec!["fixture-sensitive-value".into()],
        }
    }

    #[test]
    fn reconciles_streamed_text_with_the_final_item_and_redacts_split_credentials() {
        let transcript = output();
        for text in ["Response fixture-sens", "itive-value"] {
            transcript.observe(
                "item/agentMessage/delta",
                &json!({"turnId":"t1","itemId":"m1","delta":text}),
            );
            assert!(!transcript.view().entries[0].text.contains("fixture-sens"));
        }
        transcript.observe(
            "item/completed",
            &json!({"turnId":"t1","item":{"id":"m1","type":"agentMessage","text":"Response fixture-sensitive-value"}}),
        );
        transcript.observe(
            "item/completed",
            &json!({"turnId":"t1","item":{"id":"r1","type":"reasoning","content":["private"]}}),
        );
        let view = transcript.view();
        assert_eq!(view.entries.len(), 1);
        assert_eq!(view.entries[0].text, "Response [redacted]");
        assert!(view.entries[0].complete);
    }

    #[test]
    fn bounds_large_output_and_keeps_only_the_recent_items() {
        let transcript = output();
        for index in 0..MAX_ENTRIES + 10 {
            transcript.observe(
                "item/commandExecution/outputDelta",
                &json!({"turnId":"t1","itemId":index.to_string(),"delta":"é".repeat(MAX_TEXT_BYTES)}),
            );
        }
        let view = transcript.view();
        assert!(view.truncated);
        assert_eq!(view.entries.len(), MAX_BYTES / MAX_TEXT_BYTES);
        assert_eq!(view.entries.last().unwrap().text.len(), MAX_TEXT_BYTES);
        assert!(view.entries.iter().all(|entry| entry.truncated));
    }
}
