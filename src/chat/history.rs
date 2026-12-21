use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ledger::Ledger;

use super::{Attachment, MAX_ATTACHMENT_BYTES, MAX_MESSAGE_BYTES, presentation::Block};

pub const MAX_THREAD_BODY: usize = 2 * 1024 * 1024;
const MAX_HISTORY_BYTES: usize = 16 * 1024 * 1024;

pub struct ThreadHistory {
    ledger: Arc<Ledger>,
    cache: Mutex<Option<Archive>>,
}

type Archive = BTreeMap<String, SavedThread>;

#[derive(Clone, Deserialize, Serialize)]
pub struct SavedThread {
    revision: u64,
    #[serde(flatten)]
    thread: ThreadRecord,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ThreadRecord {
    id: String,
    title: String,
    updated_at: u64,
    turns: Vec<Value>,
}

#[derive(Deserialize)]
pub struct ThreadUpdate {
    revision: Option<u64>,
    thread: ThreadRecord,
}

#[derive(Deserialize, Serialize)]
struct Turn {
    id: String,
    question: String,
    files: Vec<Attachment>,
    variants: Vec<Variant>,
    selected: usize,
}

#[derive(Deserialize, Serialize)]
struct Variant {
    reply: HistoricalReply,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    decision: Option<HistoricalDecision>,
}

#[derive(Deserialize, Serialize)]
struct HistoricalReply {
    answer: String,
    sources: Vec<HistoricalSource>,
    #[serde(default)]
    blocks: Vec<Block>,
    #[serde(default)]
    lookups: Vec<HistoricalLookup>,
    proposal: Option<HistoricalProposal>,
}

#[derive(Deserialize, Serialize)]
struct HistoricalSource {
    label: String,
    url: String,
}

#[derive(Deserialize, Serialize)]
struct HistoricalLookup {
    tool: String,
    ok: bool,
}

#[derive(Deserialize, Serialize)]
struct HistoricalProposal {
    operation: String,
    target: String,
    url: Option<String>,
    changes: Vec<HistoricalChange>,
}

#[derive(Deserialize, Serialize)]
struct HistoricalChange {
    field: String,
    value: String,
}

#[derive(Deserialize, Serialize)]
struct HistoricalDecision {
    text: String,
    url: Option<String>,
}

#[derive(Debug)]
pub enum HistoryError {
    Invalid,
    Conflict,
    Full,
    Storage,
}

impl ThreadHistory {
    pub fn new(ledger: Arc<Ledger>) -> Self {
        Self {
            ledger,
            cache: Mutex::new(None),
        }
    }

    pub fn list(&self) -> Result<Vec<SavedThread>, HistoryError> {
        let mut cache = self.cache.lock().map_err(|_| HistoryError::Storage)?;
        self.load(&mut cache)
            .map(|threads| threads.values().cloned().collect())
    }

    pub fn save(&self, id: &str, update: ThreadUpdate) -> Result<u64, HistoryError> {
        let ThreadUpdate {
            revision,
            mut thread,
        } = update;
        if !valid_id(id)
            || thread.id != id
            || thread.title.trim().is_empty()
            || thread.title.len() > 384
            || thread.turns.is_empty()
        {
            return Err(HistoryError::Invalid);
        }
        for entry in &mut thread.turns {
            let turn: Turn =
                serde_json::from_value(entry.take()).map_err(|_| HistoryError::Invalid)?;
            if !turn.valid() {
                return Err(HistoryError::Invalid);
            }
            // The stored proposal has display fields only. Approval IDs are session capabilities.
            *entry = serde_json::to_value(turn).map_err(|_| HistoryError::Invalid)?;
        }
        let mut cache = self.cache.lock().map_err(|_| HistoryError::Storage)?;
        let threads = self.load(&mut cache)?;
        let current = threads.get(id);
        let next_revision = revision
            .unwrap_or_default()
            .checked_add(1)
            .ok_or(HistoryError::Invalid)?;
        if current.is_some_and(|item| {
            item.revision == next_revision
                && item.thread.title == thread.title
                && item.thread.updated_at == thread.updated_at
                && item.thread.turns == thread.turns
        }) {
            return Ok(next_revision);
        }
        if current.map(|item| item.revision) != revision {
            return Err(HistoryError::Conflict);
        }

        let previous = threads.insert(
            id.to_owned(),
            SavedThread {
                revision: next_revision,
                thread,
            },
        );
        let data = serde_json::to_vec(threads).map_err(|_| HistoryError::Storage)?;
        if data.len() + 1 > MAX_HISTORY_BYTES {
            if let Some(previous) = previous {
                threads.insert(id.to_owned(), previous);
            } else {
                threads.remove(id);
            }
            return Err(HistoryError::Full);
        }
        if self.ledger.save_thread_history(&data).is_err() {
            // An atomic rename may have finished before a directory sync failed.
            *cache = None;
            return Err(HistoryError::Storage);
        }
        Ok(next_revision)
    }

    fn load<'a>(&self, cache: &'a mut Option<Archive>) -> Result<&'a mut Archive, HistoryError> {
        if cache.is_none() {
            *cache = Some(
                self.ledger
                    .load_thread_history(MAX_HISTORY_BYTES)
                    .map_err(|_| HistoryError::Storage)?
                    .unwrap_or_default(),
            );
        }
        cache.as_mut().ok_or(HistoryError::Storage)
    }
}

impl Turn {
    fn valid(&self) -> bool {
        valid_id(&self.id)
            && !self.question.trim().is_empty()
            && self.question.len() <= MAX_MESSAGE_BYTES
            && self.files.len() <= 3
            && self.files.iter().all(|file| {
                !file.name.trim().is_empty() && file.name.len() <= 180 && !file.text.contains('\0')
            })
            && self.files.iter().map(|file| file.text.len()).sum::<usize>() <= MAX_ATTACHMENT_BYTES
            && self.selected < self.variants.len()
            && self.variants.iter().all(|variant| {
                let reply = &variant.reply;
                reply.answer.len() <= 32_000
                    && reply.sources.len() <= 12
                    && reply.blocks.len() <= 4
                    && reply.blocks.iter().all(Block::usable)
            })
    }
}

fn valid_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}
