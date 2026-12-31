use chrono::{DateTime, Utc};

/// Canonical codes for names reported by the local analyzer and FFmpeg.
pub const CONTAINER_ALIASES: &[(&str, &str)] = &[
    ("MATROSKA", "MKV"),
    ("MATROSKA,WEBM", "MKV"),
    ("MOV", "MP4"),
    ("MOV,MP4,M4A,3GP,3G2,MJ2", "MP4"),
];

pub const DEFAULT_CONTAINER_ALLOWLIST: &str = "MKV,MP4";
pub const DEFAULT_VIDEO_CODEC_ALLOWLIST: &str = "H.264,H.265";
pub const DEFAULT_AUDIO_CODEC_ALLOWLIST: &str = "AAC,AC3,EAC3,FLAC,MP3,OPUS";

/// Stream links, playlists and disc images do not identify the video container.
pub const INDETERMINATE_CONTAINERS: &[&str] = &[
    "UNKNOWN", "STRM", "ASX", "M3U", "WPL", "ISO", "BIN", "IMG", "NRG",
];

pub fn analyzed_container(format: &str) -> Option<String> {
    let name = format.trim().to_ascii_uppercase();
    if name.is_empty() || INDETERMINATE_CONTAINERS.contains(&name.as_str()) {
        return None;
    }
    for &(alias, code) in CONTAINER_ALIASES {
        if name == alias {
            return Some(code.to_owned());
        }
    }
    Some(name)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileTagDefinition {
    pub id: String,
    pub code: String,
    pub name: Option<String>,
    pub color: String,
    pub symbol: String,
    pub created_by: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileTagSource {
    Manual,
    Rule {
        rule_id: String,
        measure: String,
        measured_value: Option<String>,
        threshold: Option<String>,
    },
    Computed,
}

#[derive(Clone, Debug)]
pub struct FileTagAssignment {
    pub definition: FileTagDefinition,
    pub source: FileTagSource,
    pub assigned_at: DateTime<Utc>,
}
