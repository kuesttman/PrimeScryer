//! The versioned identification payload and the local evidence used to build it.

pub mod duration;
pub mod duration_page;
pub mod duration_suspects;
mod level_zero;
mod redact;
pub mod refusal;
mod types;

pub use level_zero::{LevelZero, ScanVideo, relative_path};
pub use redact::Redactor;
pub use types::*;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

use scryer_domain::ExternalId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const SCHEMA_VERSION: &str = "identify-dossier-v1";
pub const DOSSIER_SCHEMA: &str = include_str!("identify-dossier-v1.json");
pub const MAX_DOSSIER_BYTES: usize = 49_152;
const EMPTY_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

static VALIDATOR: LazyLock<jsonschema::Validator> = LazyLock::new(|| {
    let schema = serde_json::from_str(DOSSIER_SCHEMA).expect("embedded dossier schema JSON");
    jsonschema::validator_for(&schema).expect("embedded dossier schema is valid")
});

/// Server-only state, serialized independently of the external payload.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ServerEnvelope {
    pub candidates: BTreeMap<String, Vec<ExternalId>>,
    pub neighbors: Vec<NeighborIdentity>,
    pub files: BTreeMap<String, String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct NeighborIdentity {
    pub candidate_key: Option<String>,
    pub relative_path: String,
    pub external_ids: Vec<ExternalId>,
}

#[derive(Debug, thiserror::Error)]
pub enum DossierError {
    #[error("Identification dossier violates its schema")]
    Schema,
    #[error("Identification dossier contains an invalid reference")]
    Reference,
    #[error("Identification dossier needs the original scan sample for compression")]
    SampleEvidenceRequired,
    #[error("Identification dossier hash is invalid")]
    Hash,
    #[error("Identification dossier exceeds its byte limit")]
    TooLarge { bytes: usize },
}

impl DossierError {
    pub fn reason_code(&self) -> Option<&'static str> {
        matches!(self, Self::TooLarge { .. }).then_some(refusal::DOSSIER_TOO_LARGE)
    }

    pub fn facts(&self) -> Option<refusal::DossierSizeFacts> {
        match *self {
            Self::TooLarge { bytes } => Some(refusal::DossierSizeFacts {
                bytes: bytes as u64,
                max_bytes: MAX_DOSSIER_BYTES as u64,
            }),
            _ => None,
        }
    }
}

/// A validated and redacted payload. The server envelope has a separate
/// accessor so serializing the payload never includes IDs or local paths.
pub struct Dossier {
    payload: String,
    canonical_payload: String,
    dossier_hash: String,
    envelope: ServerEnvelope,
    level: u64,
    scope: String,
    facet_hint: String,
}

impl Dossier {
    pub fn build(
        draft: DossierDraft,
        mut envelope: ServerEnvelope,
        redactor: &Redactor,
        reduced_sample: Option<&[String]>,
    ) -> Result<Self, DossierError> {
        let mut value = serde_json::to_value(draft).map_err(|_| DossierError::Schema)?;
        value["schema_version"] = json!(SCHEMA_VERSION);
        redactor.apply(&mut value, "");
        order_lists(&mut value)?;
        validate_references(&value)?;

        if serialized_size(&value)? > MAX_DOSSIER_BYTES {
            for candidate in array_mut(&mut value["candidates"])? {
                if let Some(overview) = candidate.get_mut("overview_short") {
                    shorten(overview, 160);
                }
            }
        }
        if serialized_size(&value)? > MAX_DOSSIER_BYTES {
            let sample = array_mut(&mut value["folder_context"]["file_sample"])?;
            if let Some(reduced) = reduced_sample {
                *sample = reduced.iter().take(16).map(|name| json!(name)).collect();
                for name in sample.iter_mut() {
                    redactor.apply(name, "file_sample");
                }
                dedup_sample(sample);
            } else if sample.len() > 16 {
                // The original scan evidence is needed to rank size anomalies.
                return Err(DossierError::SampleEvidenceRequired);
            }
        }
        if serialized_size(&value)? > MAX_DOSSIER_BYTES
            && let Some(excerpt) = value.get_mut("subtitle_excerpt").filter(|v| v.is_object())
        {
            shorten(&mut excerpt["text"], 800);
            update_excerpt_chars(excerpt);
        }
        if serialized_size(&value)? > MAX_DOSSIER_BYTES {
            reduce_candidates(&mut value, &mut envelope)?;
        }

        validate_references(&value)?;
        let canonical_payload = canonical_json(&mut value)?;
        let dossier_hash = blake3::hash(canonical_payload.as_bytes())
            .to_hex()
            .to_string();
        value["dossier_hash"] = json!(dossier_hash);
        let payload = canonical_json(&mut value)?;
        validate_schema(&value, payload.len())?;
        Ok(Self {
            payload,
            canonical_payload,
            dossier_hash,
            envelope,
            level: value["level"].as_u64().ok_or(DossierError::Schema)?,
            scope: value["scope"]
                .as_str()
                .ok_or(DossierError::Schema)?
                .to_owned(),
            facet_hint: value["facet_hint"]
                .as_str()
                .ok_or(DossierError::Schema)?
                .to_owned(),
        })
    }

    pub fn payload(&self) -> &str {
        &self.payload
    }
    pub fn canonical_payload(&self) -> &str {
        &self.canonical_payload
    }
    pub fn dossier_hash(&self) -> &str {
        &self.dossier_hash
    }
    pub fn envelope(&self) -> &ServerEnvelope {
        &self.envelope
    }
    pub fn level(&self) -> u64 {
        self.level
    }
    pub fn scope(&self) -> &str {
        &self.scope
    }
    pub fn facet_hint(&self) -> &str {
        &self.facet_hint
    }

    pub fn cache_key(&self, prompt_version: &str, model_id: &str, response_schema: &str) -> String {
        let mut hash = blake3::Hasher::new();
        hash.update(b"identify-cache-v1\0");
        for part in [SCHEMA_VERSION, prompt_version, model_id, response_schema] {
            hash.update(part.as_bytes());
            hash.update(b"\0");
        }
        hash.update(self.dossier_hash.as_bytes());
        hash.finalize().to_hex().to_string()
    }
}

/// Checks the stored/received representation without including its contents in errors.
pub fn validate_payload(payload: &str, redactor: &Redactor) -> Result<(), DossierError> {
    check_size(payload.len())?;
    let mut value: Value = serde_json::from_str(payload).map_err(|_| DossierError::Schema)?;
    validate_schema(&value, payload.len())?;
    if value.get("subtitle_excerpt").is_some_and(Value::is_null) {
        return Err(DossierError::Schema);
    }
    let hash = value
        .as_object_mut()
        .ok_or(DossierError::Schema)?
        .remove("dossier_hash")
        .ok_or(DossierError::Schema)?;
    for candidate in array_mut(&mut value["candidates"])? {
        let fields = candidate.as_object_mut().ok_or(DossierError::Schema)?;
        for key in [
            "overview_short",
            "original_language",
            "seasons_summary",
            "community_bridge",
            "episode_groups",
            "specials_window",
        ] {
            if fields.get(key).is_some_and(Value::is_null) {
                return Err(DossierError::Schema);
            }
        }
    }
    redactor.apply(&mut value, "");
    order_lists(&mut value)?;
    validate_references(&value)?;
    if hash.as_str()
        != Some(
            blake3::hash(canonical_json(&mut value)?.as_bytes())
                .to_hex()
                .as_str(),
        )
    {
        return Err(DossierError::Hash);
    }
    value["dossier_hash"] = hash;
    if canonical_json(&mut value)? != payload {
        return Err(DossierError::Schema);
    }
    Ok(())
}

fn validate_schema(value: &Value, bytes: usize) -> Result<(), DossierError> {
    check_size(bytes)?;
    if !VALIDATOR.is_valid(value) {
        return Err(DossierError::Schema);
    }
    Ok(())
}

fn check_size(bytes: usize) -> Result<(), DossierError> {
    if bytes > MAX_DOSSIER_BYTES {
        return Err(DossierError::TooLarge { bytes });
    }
    Ok(())
}

fn array_mut(value: &mut Value) -> Result<&mut Vec<Value>, DossierError> {
    value.as_array_mut().ok_or(DossierError::Schema)
}

fn canonical_json(value: &mut Value) -> Result<String, DossierError> {
    value.sort_all_objects();
    serde_json::to_string(value).map_err(|_| DossierError::Schema)
}

fn serialized_size(value: &Value) -> Result<usize, DossierError> {
    // The added field has a constant byte cost regardless of key order.
    let bytes = serde_json::to_vec(value)
        .map_err(|_| DossierError::Schema)?
        .len();
    Ok(bytes + r#","dossier_hash":""#.len() + EMPTY_HASH.len() + 1)
}

fn sort_unique_strings(values: &mut Value) -> Result<(), DossierError> {
    let values = array_mut(values)?;
    values.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    values.dedup();
    Ok(())
}

fn sort_unique_numbers(values: &mut Value) -> Result<(), DossierError> {
    let values = array_mut(values)?;
    values.sort_by_key(Value::as_u64);
    values.dedup();
    Ok(())
}

fn dedup_sample(values: &mut Vec<Value>) {
    let mut seen = BTreeSet::new();
    values.retain(|value| seen.insert(value.as_str().map(str::to_owned)));
}

fn order_lists(value: &mut Value) -> Result<(), DossierError> {
    sort_unique_strings(&mut value["subject"]["sidecar_subtitles"])?;
    let folder = &mut value["folder_context"];
    sort_unique_strings(&mut folder["sibling_folders"])?;
    sort_unique_numbers(&mut folder["unique_episode_numbers"])?;
    dedup_sample(array_mut(&mut folder["file_sample"])?);
    let releases = array_mut(&mut folder["releases"])?;
    releases.sort_by(|a, b| a["release_key"].as_str().cmp(&b["release_key"].as_str()));
    for release in releases {
        sort_unique_numbers(&mut release["regular_episodes"])?;
    }
    if let Some(duration) = folder.get_mut("duration_summary").filter(|v| v.is_object()) {
        for outlier in array_mut(&mut duration["outlier_files"])? {
            let ratio = outlier["ratio_to_median"]
                .as_f64()
                .ok_or(DossierError::Schema)?;
            let rounded = if ratio <= f64::MAX / 100.0 {
                (ratio * 100.0).round() / 100.0
            } else {
                ratio
            };
            outlier["ratio_to_median"] =
                if rounded >= 0.0 && rounded < u64::MAX as f64 && rounded.fract() == 0.0 {
                    json!(rounded as u64)
                } else {
                    json!(rounded)
                };
        }
    }
    array_mut(&mut folder["batch_files"])?.sort_by_key(batch_file_index);
    array_mut(&mut value["known_neighbors"])?.sort_by(|a, b| {
        let keys = ["relation", "folder_name", "title"];
        keys.map(|key| a[key].as_str())
            .cmp(&keys.map(|key| b[key].as_str()))
    });
    for candidate in array_mut(&mut value["candidates"])? {
        sort_unique_strings(&mut candidate["aliases"])?;
    }
    if let Some(probe) = value.get_mut("probe").filter(|v| v.is_object()) {
        sort_unique_strings(&mut probe["audio_languages"])?;
        sort_unique_strings(&mut probe["subtitle_languages"])?;
    }
    if let Some(frames) = value.get_mut("frames") {
        array_mut(frames)?.sort_by(|a, b| a["frame_id"].as_str().cmp(&b["frame_id"].as_str()));
    }
    if let Some(excerpt) = value.get_mut("subtitle_excerpt").filter(|v| v.is_object()) {
        update_excerpt_chars(excerpt);
    }
    Ok(())
}

fn update_excerpt_chars(excerpt: &mut Value) {
    if let Some(text) = excerpt["text"].as_str() {
        excerpt["chars"] = json!(text.chars().count());
    }
}

fn batch_file_index(file: &Value) -> Option<usize> {
    file["file_ref"].as_str()?.strip_prefix('v')?.parse().ok()
}

fn validate_references(value: &Value) -> Result<(), DossierError> {
    let candidates = value["candidates"].as_array().ok_or(DossierError::Schema)?;
    for (i, candidate) in candidates.iter().enumerate() {
        if candidate["key"] != format!("c{}", i + 1) {
            return Err(DossierError::Reference);
        }
    }
    let candidate_keys: BTreeSet<_> = candidates
        .iter()
        .filter_map(|c| c["key"].as_str())
        .collect();
    let neighbors = value["known_neighbors"]
        .as_array()
        .ok_or(DossierError::Schema)?;
    let refs = neighbors.iter().map(|n| &n["candidate_key"]);
    for key in refs.chain([&value["deterministic_attempt"]["heuristic_leader_key"]]) {
        if !key.is_null() && !key.as_str().is_some_and(|key| candidate_keys.contains(key)) {
            return Err(DossierError::Reference);
        }
    }

    let folder = &value["folder_context"];
    let mut release_keys = BTreeSet::new();
    for release in folder["releases"].as_array().ok_or(DossierError::Schema)? {
        let key = release["release_key"]
            .as_str()
            .ok_or(DossierError::Schema)?;
        if key.chars().any(char::is_control)
            || redact::sensitive_content(key)
            || !release_keys.insert(key)
        {
            return Err(DossierError::Reference);
        }
    }
    let files = folder["batch_files"]
        .as_array()
        .ok_or(DossierError::Schema)?;
    if value["scope"] == "file" && files.len() != 1 {
        return Err(DossierError::Reference);
    }
    let mut indices = BTreeSet::new();
    for file in files {
        let index = batch_file_index(file).ok_or(DossierError::Reference)?;
        if index >= files.len()
            || !indices.insert(index)
            || !file["release_key"]
                .as_str()
                .is_some_and(|key| release_keys.contains(key))
            || (index == 0 && file["name"] != value["subject"]["target_file"])
        {
            return Err(DossierError::Reference);
        }
    }
    if let Some(frames) = value.get("frames") {
        for (i, frame) in frames
            .as_array()
            .ok_or(DossierError::Schema)?
            .iter()
            .enumerate()
        {
            if frame["frame_id"] != format!("f{i}") {
                return Err(DossierError::Reference);
            }
        }
    }
    Ok(())
}

fn shorten(value: &mut Value, bytes: usize) {
    if let Some(text) = value.as_str().filter(|text| text.len() > bytes) {
        *value = json!(&text[..text.floor_char_boundary(bytes)]);
    }
}

fn reduce_candidates(value: &mut Value, envelope: &mut ServerEnvelope) -> Result<(), DossierError> {
    let leader = value["deterministic_attempt"]["heuristic_leader_key"].as_str();
    let neighbors = value["known_neighbors"]
        .as_array()
        .ok_or(DossierError::Schema)?;
    let candidates = value["candidates"].as_array().ok_or(DossierError::Schema)?;
    let mut keep = BTreeSet::new();
    for key in leader
        .into_iter()
        .chain(
            neighbors
                .iter()
                .filter_map(|neighbor| neighbor["candidate_key"].as_str()),
        )
        .chain(
            candidates
                .iter()
                .filter_map(|candidate| candidate["key"].as_str()),
        )
    {
        keep.insert(key.to_owned());
        if keep.len() == 5 {
            break;
        }
    }
    let candidates = array_mut(&mut value["candidates"])?;
    candidates.retain(|candidate| {
        candidate["key"]
            .as_str()
            .is_some_and(|key| keep.contains(key))
    });
    let mut remap = BTreeMap::new();
    for (i, candidate) in candidates.iter_mut().enumerate() {
        let key = candidate["key"]
            .as_str()
            .ok_or(DossierError::Schema)?
            .to_owned();
        let new_key = format!("c{}", i + 1);
        candidate["key"] = json!(new_key);
        if let Some(specials) = candidate.get_mut("specials_window") {
            array_mut(specials)?.truncate(6);
        }
        remap.insert(key, new_key);
    }
    let rewrite = |key: &mut Value| {
        *key = json!(key.as_str().and_then(|old| remap.get(old)));
    };
    rewrite(&mut value["deterministic_attempt"]["heuristic_leader_key"]);
    for neighbor in array_mut(&mut value["known_neighbors"])? {
        rewrite(&mut neighbor["candidate_key"]);
    }
    envelope.candidates = std::mem::take(&mut envelope.candidates)
        .into_iter()
        .filter_map(|(key, ids)| Some((remap.get(&key)?.clone(), ids)))
        .collect();
    for neighbor in &mut envelope.neighbors {
        neighbor.candidate_key = neighbor
            .candidate_key
            .as_ref()
            .and_then(|key| remap.get(key))
            .cloned();
    }
    Ok(())
}

#[cfg(test)]
mod tests;
