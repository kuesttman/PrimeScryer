//! Payloads of the PrimeScryer catalog source events (DOMAIN-MODEL section
//! 14). They carry ids, generations, counts and reason codes only: never a
//! URL, a source name or a title, so the event log and the live feed hold
//! nothing a list or its operator considers secret.

use serde::{Deserialize, Serialize};

/// `CatalogSourceChanged`: a source was created, edited, archived or
/// unarchived.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CatalogSourceChangedEventData {
    /// The source.
    pub source_id: String,
    /// What changed: `created`, `edited`, `archived` or `unarchived`.
    pub change: String,
}

/// `CatalogSourceSnapshotActivated`: a sync activated its snapshot.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CatalogSourceSnapshotActivatedEventData {
    /// The source.
    pub source_id: String,
    /// The activated snapshot.
    pub snapshot_id: String,
    /// Its generation.
    pub generation: i64,
    /// Entries it accepted.
    pub entries_accepted: i64,
    /// Entries it rejected.
    pub entries_rejected: i64,
}

/// `CatalogSourceSyncFailed`: a sync failed its own snapshot.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CatalogSourceSyncFailedEventData {
    /// The source.
    pub source_id: String,
    /// The failed snapshot.
    pub snapshot_id: String,
    /// Its generation.
    pub generation: i64,
    /// The `CATALOG_SOURCE_*` reason code.
    pub reason: String,
}

/// `CatalogSourceComparisonCompleted`: a comparison round of the active
/// snapshot closed as `complete`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CatalogSourceComparisonCompletedEventData {
    /// The source.
    pub source_id: String,
    /// The compared snapshot.
    pub snapshot_id: String,
    /// The round.
    pub run: i64,
    /// Offers the local catalog has a file for.
    pub owned: i64,
    /// Offers whose target exists locally without a file.
    pub missing: i64,
    /// Offers the local catalog has in another version.
    pub version_differs: i64,
    /// Offers not in the local catalog.
    pub not_in_catalog: i64,
    /// Offers the comparison could not decide.
    pub uncertain: i64,
}

/// `CatalogSourceDecisionChanged`: the operator decided on an offer key or
/// cleared the decision.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CatalogSourceDecisionChangedEventData {
    /// The source.
    pub source_id: String,
    /// The decided offer key (64 hex digits).
    pub offer_key: String,
    /// The decision now stored (`accept`, `reject` or `ignore`); none once
    /// it was cleared.
    pub decision: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DomainEventPayload, DomainEventType};

    #[test]
    fn payloads_name_their_event_type_and_round_trip() {
        let payloads = [
            DomainEventPayload::CatalogSourceChanged(CatalogSourceChangedEventData {
                source_id: "src-1".into(),
                change: "created".into(),
            }),
            DomainEventPayload::CatalogSourceSnapshotActivated(
                CatalogSourceSnapshotActivatedEventData {
                    source_id: "src-1".into(),
                    snapshot_id: "snap-1".into(),
                    generation: 1,
                    entries_accepted: 10,
                    entries_rejected: 2,
                },
            ),
            DomainEventPayload::CatalogSourceSyncFailed(CatalogSourceSyncFailedEventData {
                source_id: "src-1".into(),
                snapshot_id: "snap-2".into(),
                generation: 2,
                reason: "CATALOG_SOURCE_EMPTY".into(),
            }),
            DomainEventPayload::CatalogSourceComparisonCompleted(
                CatalogSourceComparisonCompletedEventData {
                    source_id: "src-1".into(),
                    snapshot_id: "snap-1".into(),
                    run: 1,
                    owned: 1,
                    missing: 2,
                    version_differs: 3,
                    not_in_catalog: 4,
                    uncertain: 5,
                },
            ),
            DomainEventPayload::CatalogSourceDecisionChanged(
                CatalogSourceDecisionChangedEventData {
                    source_id: "src-1".into(),
                    offer_key: "a".repeat(64),
                    decision: None,
                },
            ),
        ];
        let types = [
            DomainEventType::CatalogSourceChanged,
            DomainEventType::CatalogSourceSnapshotActivated,
            DomainEventType::CatalogSourceSyncFailed,
            DomainEventType::CatalogSourceComparisonCompleted,
            DomainEventType::CatalogSourceDecisionChanged,
        ];
        for (payload, event_type) in payloads.into_iter().zip(types) {
            assert_eq!(payload.event_type(), event_type);
            let stored = serde_json::to_value(&payload).expect("serializes");
            assert_eq!(stored["type"], event_type.as_str());
            let read: DomainEventPayload = serde_json::from_value(stored).expect("deserializes");
            assert_eq!(read, payload);
        }
    }
}
