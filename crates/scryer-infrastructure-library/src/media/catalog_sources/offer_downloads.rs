//! Transactional admission and deduplication for downloads from catalog offers.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_application::catalog_sources::SourceOrigin;
use scryer_application::catalog_sources::offer_downloads::{
    CatalogOfferDownloadRepository, OfferDownloadAdmission, OfferDownloadReservation,
};
use scryer_application::{AppError, AppResult};
use scryer_domain::download_identity::DownloadId;

use super::{CatalogSourceStore, is_postgres_tx, lock_source, narrow_int, time_arg, unreadable};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRuntime};

const ACTIVE_OFFER: &str = "SELECT o.id FROM ps_catalog_offers o
    JOIN ps_catalog_source_snapshots s ON s.id = o.snapshot_id
    WHERE o.id = {} AND o.snapshot_id = {} AND o.source_id = {} AND s.status = 'active'";

const INSERT_REQUEST: &str = "INSERT INTO ps_catalog_offer_downloads
    (download_id, source_id, snapshot_id, offer_id, offer_key, offer_key_version,
     target_title_id, target_episode_ids, target_scope_key, output_stem, requested_at)
    VALUES ({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {})
    ON CONFLICT (source_id, offer_key_version, offer_key, target_title_id, target_scope_key) WHERE closed_at IS NULL
    DO NOTHING RETURNING download_id";

const OPEN_REQUEST: &str = "SELECT download_id, target_episode_ids FROM ps_catalog_offer_downloads
    WHERE source_id = {} AND offer_key_version = {} AND offer_key = {}
      AND target_title_id = {} AND target_scope_key = {} AND closed_at IS NULL";

#[async_trait]
impl CatalogOfferDownloadRepository for CatalogSourceStore {
    async fn reserve_offer_download(
        &self,
        reservation: OfferDownloadReservation,
        now: DateTime<Utc>,
    ) -> AppResult<OfferDownloadAdmission> {
        let episodes = serde_json::to_string(reservation.target().episode_ids())
            .map_err(|_| unreadable("target_episode_ids"))?;
        let scope_key = blake3::hash(episodes.as_bytes()).to_hex().to_string();
        SqlRuntime::run_in_transaction(
            &self.datastore,
            "reserve_catalog_offer_download",
            move |tx| {
                let reservation = reservation.clone();
                let episodes = episodes.clone();
                let scope_key = scope_key.clone();
                Box::pin(async move {
                    let offer = reservation.offer();
                    let Some(source) = lock_source(
                        tx,
                        &offer.source_id,
                        "origin, archived_at, acquisition_enabled",
                    )
                    .await?
                    else {
                        return Ok(OfferDownloadAdmission::Withdrawn);
                    };
                    if source.opt_timestamp("archived_at")?.is_some() {
                        return Ok(OfferDownloadAdmission::Withdrawn);
                    }
                    if source.text("origin")? != SourceOrigin::Url.as_str() {
                        return Ok(OfferDownloadAdmission::PlaylistUnavailable);
                    }
                    if narrow_int(&source, "acquisition_enabled")? == 0 {
                        return Ok(OfferDownloadAdmission::Unauthorized);
                    }
                    let active = SqlRuntime::fetch_optional(
                        SqlExec::Tx(tx),
                        ACTIVE_OFFER,
                        &[
                            SqlArg::Text(offer.id.clone()),
                            SqlArg::Text(offer.snapshot_id.clone()),
                            SqlArg::Text(offer.source_id.clone()),
                        ],
                    )
                    .await?;
                    if active.is_none() {
                        return Ok(OfferDownloadAdmission::Withdrawn);
                    }

                    let title_id = reservation.target().title_id().to_owned();
                    let download_id = reservation.download_id();
                    let requested_at = time_arg(is_postgres_tx(tx), now);
                    let inserted = SqlRuntime::fetch_optional(
                        SqlExec::Tx(tx),
                        INSERT_REQUEST,
                        &[
                            SqlArg::Text(download_id.as_str()),
                            SqlArg::Text(offer.source_id.clone()),
                            SqlArg::Text(offer.snapshot_id.clone()),
                            SqlArg::Text(offer.id.clone()),
                            SqlArg::Text(offer.offer_key.as_str().to_owned()),
                            SqlArg::I64(offer.key_version),
                            SqlArg::Text(title_id.clone()),
                            SqlArg::Text(episodes.clone()),
                            SqlArg::Text(scope_key.clone()),
                            SqlArg::Text(reservation.output_stem().to_owned()),
                            requested_at,
                        ],
                    )
                    .await?;
                    if inserted.is_some() {
                        return Ok(OfferDownloadAdmission::Created(download_id));
                    }
                    let open = SqlRuntime::fetch_optional(
                        SqlExec::Tx(tx),
                        OPEN_REQUEST,
                        &[
                            SqlArg::Text(offer.source_id.clone()),
                            SqlArg::I64(offer.key_version),
                            SqlArg::Text(offer.offer_key.as_str().to_owned()),
                            SqlArg::Text(title_id),
                            SqlArg::Text(scope_key),
                        ],
                    )
                    .await?
                    .ok_or_else(|| unreadable("download_id"))?;
                    if open.text("target_episode_ids")? != episodes {
                        return Err(AppError::Repository(
                            "catalog offer download scope does not match its key".into(),
                        ));
                    }
                    let existing = DownloadId::parse(&open.text("download_id")?)
                        .ok_or_else(|| unreadable("download_id"))?;
                    Ok(OfferDownloadAdmission::Existing(existing))
                })
            },
        )
        .await
    }
}
