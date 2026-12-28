use chrono::{DateTime, Utc};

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
