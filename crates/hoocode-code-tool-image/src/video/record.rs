//! The job record, `videos/vid-N.json` (0600): what was asked, and where the job is. It is
//! written before the create call, so a charge is never forgotten. It holds no key and no URL.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::files::{media_dir, number_after, numbers_on_disk, replace_file, save_new, SaveError};
use crate::request::unique_token;

const PREFIX: &str = "vid-";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// The create call was sent, or is about to be. No job id: it may have been charged.
    Creating,
    /// The provider has the job.
    Created,
    /// The file is on disk.
    Saved,
    /// No file will come: refused, never sent, or failed at the provider.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    pub state: State,
    pub idempotency_key: String,
    pub provider: String,
    pub model: String,
    pub prompt: String,
    pub seconds: u32,
    pub resolution: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aspect_ratio: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// What the provider says is charged, as text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The finished file was refused, gone or too large: a session no longer offers it.
    /// An explicit resume may still try.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub undeliverable: bool,
    /// The job id could not be written after the create, so only this run knows it.
    #[serde(skip)]
    pub unsaved: bool,
}

/// The folder the session's videos and records are in.
pub fn videos_dir(session_file: Option<&Path>) -> PathBuf {
    media_dir(session_file, "videos")
}

pub fn id_number(raw: &str) -> Option<u32> {
    number_after(raw, PREFIX)
}

pub fn format_id(n: u32) -> String {
    format!("{PREFIX}{n}")
}

pub fn ids_on_disk(dir: &Path) -> Vec<u32> {
    numbers_on_disk(dir, PREFIX)
}

/// The ids whose job can still be fetched, lowest first.
pub fn resumable(dir: &Path) -> Vec<String> {
    let mut ids = ids_on_disk(dir);
    ids.sort_unstable();
    ids.dedup();
    ids.into_iter()
        .filter(|n| {
            Record::read(dir, *n).is_some_and(|r| {
                r.state == State::Created && r.job_id.is_some() && !r.undeliverable
            })
        })
        .map(format_id)
        .collect()
}

fn file_name(n: u32) -> String {
    format!("{}.json", format_id(n))
}

impl Record {
    pub fn read(dir: &Path, n: u32) -> Option<Self> {
        let bytes = std::fs::read(dir.join(file_name(n))).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec_pretty(self).map_err(|e| format!("cannot write the job record: {e}"))
    }

    /// Writes a new record. Fails when `vid-n` has one already.
    pub fn create(&self, dir: &Path, n: u32) -> Result<(), String> {
        match save_new(dir, &format_id(n), "json", &self.bytes()?, &unique_token()) {
            Ok(_) => Ok(()),
            Err(SaveError::Taken) => Err(format!("{} is already in use", format_id(n))),
            Err(SaveError::Failed(message)) => Err(message),
        }
    }

    /// Replaces the record of `vid-n`.
    pub fn update(&self, dir: &Path, n: u32) -> Result<(), String> {
        replace_file(dir, &file_name(n), &self.bytes()?, &unique_token())
    }
}
