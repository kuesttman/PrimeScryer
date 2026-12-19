//! The area's events in the domain event stream (DOMAIN-MODEL section 14).
//!
//! [`DomainCatalogSourceEvents`] is the [`CatalogSourceEvents`] the assembly
//! installs. The catalog source runtime is built before the application, so
//! the sink starts unbound and the services builder binds it to the event
//! log and the live feed's wake signal once both exist. Until then, and in
//! an assembly that never binds it, events are dropped like the null sink
//! does. Each event is a system event on the global stream; its payload holds
//! ids, generations, counts and codes, never a URL, a name or a title.
//! Publishing never fails the operation behind the event: an append that
//! fails is logged by event type and dropped.

use std::fmt;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use scryer_domain::{
    CatalogSourceChangedEventData, CatalogSourceComparisonCompletedEventData,
    CatalogSourceDecisionChangedEventData, CatalogSourceSnapshotActivatedEventData,
    CatalogSourceSyncFailedEventData, DomainEventPayload,
};
use tokio::sync::broadcast;

use super::runtime_ports::{CatalogSourceEvent, CatalogSourceEvents};
use crate::DomainEventRepository;
use crate::events::domain_events::{DomainEventActor, new_global_domain_event};

/// Where a bound sink writes.
struct EventTarget {
    log: Arc<dyn DomainEventRepository>,
    wake: broadcast::Sender<i64>,
}

/// The area's events, appended to the domain event log once bound.
#[derive(Default)]
pub struct DomainCatalogSourceEvents {
    target: OnceLock<EventTarget>,
}

impl fmt::Debug for DomainCatalogSourceEvents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DomainCatalogSourceEvents")
            .field("bound", &self.target.get().is_some())
            .finish()
    }
}

impl DomainCatalogSourceEvents {
    /// An unbound sink.
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the sink to the event log and the live feed's wake signal. The
    /// first binding stays; a later one changes nothing.
    pub(crate) fn bind(&self, log: Arc<dyn DomainEventRepository>, wake: broadcast::Sender<i64>) {
        let _ = self.target.set(EventTarget { log, wake });
    }
}

#[async_trait]
impl CatalogSourceEvents for DomainCatalogSourceEvents {
    async fn publish(&self, event: CatalogSourceEvent) {
        let Some(target) = self.target.get() else {
            return;
        };
        let payload = domain_payload(event);
        let event_type = payload.event_type();
        let new = new_global_domain_event(DomainEventActor::system(), payload);
        match target.log.append(new).await {
            Ok(stored) => {
                crate::events::metrics::record_domain_event_metrics(&stored);
                let _ = target.wake.send(stored.sequence);
            }
            Err(_) => tracing::warn!(
                event_type = event_type.as_str(),
                "could not record a catalog source event"
            ),
        }
    }
}

/// The domain payload of an event of the area.
pub(crate) fn domain_payload(event: CatalogSourceEvent) -> DomainEventPayload {
    match event {
        CatalogSourceEvent::Changed { source_id, change } => {
            DomainEventPayload::CatalogSourceChanged(CatalogSourceChangedEventData {
                source_id,
                change: change.as_str().to_owned(),
            })
        }
        CatalogSourceEvent::SnapshotActivated {
            source_id,
            snapshot_id,
            generation,
            entries_accepted,
            entries_rejected,
        } => DomainEventPayload::CatalogSourceSnapshotActivated(
            CatalogSourceSnapshotActivatedEventData {
                source_id,
                snapshot_id,
                generation,
                entries_accepted,
                entries_rejected,
            },
        ),
        CatalogSourceEvent::SyncFailed {
            source_id,
            snapshot_id,
            generation,
            reason,
        } => DomainEventPayload::CatalogSourceSyncFailed(CatalogSourceSyncFailedEventData {
            source_id,
            snapshot_id,
            generation,
            reason: reason.to_owned(),
        }),
        CatalogSourceEvent::ComparisonCompleted {
            source_id,
            snapshot_id,
            run,
            counts,
        } => DomainEventPayload::CatalogSourceComparisonCompleted(
            CatalogSourceComparisonCompletedEventData {
                source_id,
                snapshot_id,
                run,
                owned: counts.owned,
                missing: counts.missing,
                version_differs: counts.version_differs,
                not_in_catalog: counts.not_in_catalog,
                uncertain: counts.uncertain,
            },
        ),
        CatalogSourceEvent::DecisionChanged {
            source_id,
            offer_key,
            decision,
        } => DomainEventPayload::CatalogSourceDecisionChanged(
            CatalogSourceDecisionChangedEventData {
                source_id,
                offer_key: offer_key.as_str().to_owned(),
                decision: decision.map(|decision| decision.as_str().to_owned()),
            },
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_sources::comparison_ports::VerdictCounts;
    use crate::catalog_sources::domain::{OfferKey, ReviewDecision};
    use crate::catalog_sources::runtime_ports::SourceChange;

    #[test]
    fn every_event_keeps_its_ids_counts_and_codes() {
        assert_eq!(
            domain_payload(CatalogSourceEvent::Changed {
                source_id: "src-1".into(),
                change: SourceChange::Archived,
            }),
            DomainEventPayload::CatalogSourceChanged(CatalogSourceChangedEventData {
                source_id: "src-1".into(),
                change: "archived".into(),
            })
        );
        assert_eq!(
            domain_payload(CatalogSourceEvent::SnapshotActivated {
                source_id: "src-1".into(),
                snapshot_id: "snap-1".into(),
                generation: 3,
                entries_accepted: 10,
                entries_rejected: 2,
            }),
            DomainEventPayload::CatalogSourceSnapshotActivated(
                CatalogSourceSnapshotActivatedEventData {
                    source_id: "src-1".into(),
                    snapshot_id: "snap-1".into(),
                    generation: 3,
                    entries_accepted: 10,
                    entries_rejected: 2,
                }
            )
        );
        assert_eq!(
            domain_payload(CatalogSourceEvent::SyncFailed {
                source_id: "src-1".into(),
                snapshot_id: "snap-2".into(),
                generation: 4,
                reason: crate::catalog_sources::refusal::EMPTY,
            }),
            DomainEventPayload::CatalogSourceSyncFailed(CatalogSourceSyncFailedEventData {
                source_id: "src-1".into(),
                snapshot_id: "snap-2".into(),
                generation: 4,
                reason: "CATALOG_SOURCE_EMPTY".into(),
            })
        );
        assert_eq!(
            domain_payload(CatalogSourceEvent::ComparisonCompleted {
                source_id: "src-1".into(),
                snapshot_id: "snap-1".into(),
                run: 2,
                counts: VerdictCounts {
                    owned: 1,
                    missing: 2,
                    version_differs: 3,
                    not_in_catalog: 4,
                    uncertain: 5,
                },
            }),
            DomainEventPayload::CatalogSourceComparisonCompleted(
                CatalogSourceComparisonCompletedEventData {
                    source_id: "src-1".into(),
                    snapshot_id: "snap-1".into(),
                    run: 2,
                    owned: 1,
                    missing: 2,
                    version_differs: 3,
                    not_in_catalog: 4,
                    uncertain: 5,
                }
            )
        );
        let key = OfferKey::parse(&"b".repeat(64)).expect("a key");
        assert_eq!(
            domain_payload(CatalogSourceEvent::DecisionChanged {
                source_id: "src-1".into(),
                offer_key: key.clone(),
                decision: Some(ReviewDecision::Reject),
            }),
            DomainEventPayload::CatalogSourceDecisionChanged(
                CatalogSourceDecisionChangedEventData {
                    source_id: "src-1".into(),
                    offer_key: "b".repeat(64),
                    decision: Some("reject".into()),
                }
            )
        );
        assert_eq!(
            domain_payload(CatalogSourceEvent::DecisionChanged {
                source_id: "src-1".into(),
                offer_key: key,
                decision: None,
            }),
            DomainEventPayload::CatalogSourceDecisionChanged(
                CatalogSourceDecisionChangedEventData {
                    source_id: "src-1".into(),
                    offer_key: "b".repeat(64),
                    decision: None,
                }
            )
        );
    }

    #[tokio::test]
    async fn an_unbound_sink_drops_events() {
        let sink = DomainCatalogSourceEvents::new();
        sink.publish(CatalogSourceEvent::Changed {
            source_id: "src-1".into(),
            change: SourceChange::Created,
        })
        .await;
        assert!(format!("{sink:?}").contains("bound: false"));
    }
}
