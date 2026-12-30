use std::collections::{BTreeSet, HashMap};

use scryer_application::intake::identification::*;
use scryer_application::stored_paths::{path_to_stored_string, stored_path_to_path_buf};
use scryer_domain::MediaFacet;

use super::*;

const INPUT: &str = "i.decision = 'INCLUDED' AND i.target = 'FILE'";
const FILE: &str = "i.sequence, i.drive_file_id, i.name_json, i.path, i.size_bytes, i.md5";
const GROUP: &str =
    "g.id AS group_id, g.sequence AS group_sequence, g.label, g.title_id, g.version";
const READY: &str = "p.state = 'READY'";
const BLOCK: i64 = INVENTORY_PAGE as i64;

fn filter_values(count: usize) -> String {
    vec!["{}"; count].join(", ")
}

fn plan_group(row: &SqlRow) -> AppResult<PlanGroup> {
    Ok(PlanGroup {
        id: row.text("group_id")?,
        sequence: row.i64("group_sequence")?,
        label: row.text("label")?,
        title_id: row.opt_text("title_id")?,
        version: row.i64("version")?,
    })
}

fn observed_file(row: &SqlRow) -> AppResult<ObservedFile> {
    Ok(ObservedFile {
        sequence: row.i64("sequence")?,
        drive_file_id: row.text("drive_file_id")?,
        name: deserialize(row, "name_json")?,
        path: row.text("path")?,
        size: row.opt_i64("size_bytes")?,
        md5: row.opt_text("md5")?,
    })
}

fn plan_state(value: &str) -> AppResult<PlanState> {
    match value {
        "RESOLVING" => Ok(PlanState::Resolving),
        "READY" => Ok(PlanState::Ready),
        "FAILED" => Ok(PlanState::Failed),
        _ => Err(AppError::Repository(
            "invalid intake identification state".into(),
        )),
    }
}

#[async_trait]
impl IdentificationRepository for IntakeStore {
    async fn start(
        &self,
        owner: &str,
        batch: &str,
        revision: i64,
        expected_plan_version: Option<i64>,
        routes: Vec<PlanRoute>,
    ) -> AppResult<()> {
        let (owner, id) = (owner.to_owned(), batch.to_owned());
        SqlRuntime::run_in_transaction(&self.datastore, "start_intake_identification", move |tx| {
            let (owner, id, routes) = (owner.clone(), id.clone(), routes.clone());
            Box::pin(async move {
                lock(tx).await?;
                let now = Utc::now();
                let at = tx_time(tx, now);
                let row = owned_batch(SqlExec::Tx(tx), &owner, &id, at, "state, revision").await?;
                if row.text("state")? != "READY" {
                    return Err(refusal(refusal::BATCH_STATE));
                }
                if row.i64("revision")? != revision {
                    return Err(refusal(refusal::BATCH_REVISION));
                }
                let current = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    "SELECT version FROM ps_intake_plans WHERE batch_id = {}",
                    &[text(&id)],
                ).await?;
                if let Some(current) = current {
                    if Some(current.i64("version")?) != expected_plan_version {
                        return Err(refusal(refusal::PLAN_VERSION));
                    }
                    SqlRuntime::execute(
                        SqlExec::Tx(tx),
                        "UPDATE ps_intake_plans SET state = 'RESOLVING', phase = 'RESET',
                         version = version + 1, cursor = 0, group_id = NULL, reason = NULL, routes = {}
                         WHERE batch_id = {}",
                        &[serialize(&routes)?, text(&id)],
                    ).await?;
                } else {
                    if expected_plan_version.is_some() {
                        return Err(refusal(refusal::PLAN_VERSION));
                    }
                    SqlRuntime::execute(
                        SqlExec::Tx(tx),
                        "INSERT INTO ps_intake_plans (batch_id, routes) VALUES ({}, {})",
                        &[text(&id), serialize(&routes)?],
                    ).await?;
                }
                extend(tx, &id, now).await?;
                Ok(())
            })
        }).await
    }

    async fn status(&self, owner: &str, batch: &str) -> AppResult<Option<PlanStatus>> {
        let now = self.time(Utc::now());
        owned_batch(self.datastore.read_exec(), owner, batch, now.clone(), "id").await?;
        let row = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            "SELECT p.state, p.routes, p.reason, p.version FROM ps_intake_plans p
             JOIN ps_intake_batches b ON b.id = p.batch_id
             WHERE p.batch_id = {} AND b.owner_id = {} AND b.expires_at > {}",
            &[text(batch), text(owner), now],
        )
        .await?;
        row.map(|row| {
            let state = plan_state(&row.text("state")?)?;
            let reason = row.opt_text("reason")?;
            let routes = match deserialize(&row, "routes") {
                Err(_)
                    if state == PlanState::Failed
                        && reason.as_deref() == Some(refusal::PLAN_ROUTE) =>
                {
                    Vec::new()
                }
                result => result?,
            };
            Ok(PlanStatus {
                state,
                routes,
                reason,
                version: row.i64("version")?,
            })
        })
        .transpose()
    }

    async fn resume(&self, owner: &str, batch: &str, version: i64) -> AppResult<()> {
        let (owner, batch) = (owner.to_owned(), batch.to_owned());
        SqlRuntime::run_in_transaction(&self.datastore, "resume_intake_identification", move |tx| {
            let (owner, batch) = (owner.clone(), batch.clone());
            Box::pin(async move {
                lock(tx).await?;
                let now = Utc::now();
                let at = tx_time(tx, now);
                let inventory = owned_batch(SqlExec::Tx(tx), &owner, &batch, at, "state").await?;
                if inventory.text("state")? != "READY" {
                    return Err(refusal(refusal::BATCH_STATE));
                }
                let plan = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    "SELECT state, version, reason, routes FROM ps_intake_plans WHERE batch_id = {}",
                    &[text(&batch)],
                ).await?.ok_or_else(|| refusal(refusal::PLAN_STATE))?;
                if plan.i64("version")? != version {
                    return Err(refusal(refusal::PLAN_VERSION));
                }
                if plan.text("state")? != "FAILED" {
                    return Err(refusal(refusal::PLAN_STATE));
                }
                match plan.opt_text("reason")?.as_deref() {
                    Some(refusal::PLAN_FAILED) => {}
                    Some(refusal::PLAN_ROUTE) => {
                        // Unreadable routes also produce PLAN_ROUTE and cannot be retried.
                        let _: Vec<PlanRoute> = deserialize(&plan, "routes")
                            .map_err(|_| refusal(refusal::PLAN_STATE))?;
                    }
                    _ => return Err(refusal(refusal::PLAN_STATE)),
                }
                // The plan version identifies the affected rows of an ongoing replay.
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_intake_plans SET state = 'RESOLVING', reason = NULL WHERE batch_id = {}",
                    &[text(&batch)],
                ).await?;
                extend(tx, &batch, now).await
            })
        }).await
    }

    async fn resolve(
        &self,
        owner: &str,
        batch: &str,
        group: &str,
        version: i64,
        resolution: GroupResolution,
    ) -> AppResult<()> {
        let (owner, batch, group) = (owner.to_owned(), batch.to_owned(), group.to_owned());
        SqlRuntime::run_in_transaction(&self.datastore, "resolve_intake_group", move |tx| {
            let (owner, batch, group, mut resolution) = (owner.clone(), batch.clone(), group.clone(), resolution.clone());
            Box::pin(async move {
                lock(tx).await?;
                let now = Utc::now();
                let at = tx_time(tx, now);
                owned_batch(SqlExec::Tx(tx), &owner, &batch, at, "id").await?;
                let row = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    "SELECT g.version, g.title_id, g.resolution, p.state, p.version AS plan_version FROM ps_intake_groups g JOIN ps_intake_plans p
                       ON p.batch_id = g.batch_id WHERE g.batch_id = {} AND g.id = {}",
                    &[text(&batch), text(&group)],
                ).await?.ok_or_else(|| refusal(refusal::GROUP_NOT_FOUND))?;
                if row.i64("version")? != version {
                    return Err(refusal(refusal::GROUP_VERSION));
                }
                if row.text("state")? != "READY" {
                    return Err(refusal(refusal::PLAN_STATE));
                }
                if !resolution.keep {
                    let previous = if row.opt_text("resolution")?.is_some() {
                        deserialize(&row, "resolution")?
                    } else {
                        GroupResolution::default()
                    };
                    resolution = merge_resolution(resolution, previous, row.opt_text("title_id")?);
                }
                let next_version = row.i64("plan_version")? + 1;
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_intake_groups SET version = {}, resolution = {}
                     WHERE batch_id = {} AND id = {}",
                    &[SqlArg::I64(next_version), serialize(&resolution)?, text(&batch), text(&group)],
                ).await?;
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_intake_plans SET state = 'RESOLVING', phase = 'CLASSIFY',
                     version = {}, cursor = 0, group_id = {} WHERE batch_id = {}",
                    &[SqlArg::I64(next_version), text(group), text(&batch)],
                ).await?;
                extend(tx, &batch, now).await?;
                Ok(())
            })
        }).await
    }

    async fn work(&self, deferred: &[String]) -> AppResult<Option<PlanWork>> {
        let mut args = vec![self.time(Utc::now())];
        let mut sql = format!(
            "SELECT p.batch_id, p.routes, p.cursor, p.version AS plan_version, p.phase, b.owner_id, b.snapshot, {GROUP}, g.resolution
             FROM ps_intake_plans p JOIN ps_intake_batches b ON b.id = p.batch_id
             LEFT JOIN ps_intake_groups g ON g.batch_id = p.batch_id AND g.id = p.group_id
             WHERE p.state = 'RESOLVING' AND b.expires_at > {{}}"
        );
        if !deferred.is_empty() {
            let ids = match &self.datastore {
                StoreDatastore::Sqlite { .. } => "SELECT value FROM json_each({})",
                StoreDatastore::Postgres { .. } => {
                    "SELECT jsonb_array_elements_text(CAST({} AS JSONB))"
                }
            };
            sql.push_str(&format!(" AND p.batch_id NOT IN ({ids})"));
            args.push(serialize(&deferred)?);
        }
        sql.push_str(" ORDER BY p.batch_id LIMIT 1");
        loop {
            args[0] = self.time(Utc::now());
            let Some(row) =
                SqlRuntime::fetch_optional(self.datastore.read_exec(), &sql, &args).await?
            else {
                return Ok(None);
            };
            let batch = row.text("batch_id")?;
            let cursor = row.i64("cursor")?;
            let version = row.i64("plan_version")?;
            let phase = row.text("phase")?;
            let reason = match deserialize(&row, "routes") {
                Ok(routes) => match plan_work(&row, &batch, cursor, version, &phase, routes) {
                    Ok(work) => return Ok(Some(work)),
                    Err(_) => refusal::PLAN_FAILED,
                },
                Err(_) => refusal::PLAN_ROUTE,
            };
            SqlRuntime::run_in_transaction(&self.datastore, "fail_unreadable_intake_plan", move |tx| {
                let (batch, phase) = (batch.clone(), phase.clone());
                Box::pin(async move {
                    lock(tx).await?;
                    let at = tx_time(tx, Utc::now());
                    SqlRuntime::execute(
                        SqlExec::Tx(tx),
                        "UPDATE ps_intake_plans SET state = 'FAILED', reason = {}
                         WHERE batch_id = {} AND state = 'RESOLVING' AND version = {} AND phase = {} AND cursor = {}
                           AND EXISTS (SELECT 1 FROM ps_intake_batches b WHERE b.id = ps_intake_plans.batch_id AND b.expires_at > {})",
                        &[text(reason), text(batch), SqlArg::I64(version), text(phase), SqlArg::I64(cursor), at],
                    ).await?;
                    Ok(())
                })
            }).await?;
        }
    }

    async fn reset_page(&self, work: &PlanWork) -> AppResult<()> {
        let work = work.clone();
        SqlRuntime::run_in_transaction(&self.datastore, "reset_intake_plan_page", move |tx| {
            let work = work.clone();
            Box::pin(async move {
                lock(tx).await?;
                let now = Utc::now();
                if !accepts_page(tx, &work, now).await? {
                    return Ok(());
                }
                // Drain child rows before touching groups, bounding the cascade.
                let items = SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "DELETE FROM ps_intake_plan_items WHERE batch_id = {} AND sequence IN (
                         SELECT sequence FROM ps_intake_plan_items WHERE batch_id = {}
                         ORDER BY sequence LIMIT {})",
                    &[
                        text(&work.batch_id),
                        text(&work.batch_id),
                        SqlArg::I64(BLOCK),
                    ],
                )
                .await?;
                if items == 0 {
                    let groups = SqlRuntime::execute(
                        SqlExec::Tx(tx),
                        "DELETE FROM ps_intake_groups WHERE batch_id = {} AND sequence IN (
                             SELECT sequence FROM ps_intake_groups WHERE batch_id = {}
                             ORDER BY sequence LIMIT {})",
                        &[
                            text(&work.batch_id),
                            text(&work.batch_id),
                            SqlArg::I64(BLOCK),
                        ],
                    )
                    .await?;
                    if groups == 0 && !prune_replay_keys(tx, &work.batch_id, BLOCK).await? {
                        SqlRuntime::execute(
                            SqlExec::Tx(tx),
                            "UPDATE ps_intake_plans SET phase = 'CLASSIFY' WHERE batch_id = {}",
                            &[text(&work.batch_id)],
                        )
                        .await?;
                    }
                }
                extend(tx, &work.batch_id, now).await
            })
        })
        .await
    }

    async fn discover_page(&self, work: &PlanWork) -> AppResult<()> {
        let work = work.clone();
        SqlRuntime::run_in_transaction(&self.datastore, "discover_intake_replay_page", move |tx| {
            let work = work.clone();
            Box::pin(async move {
                lock(tx).await?;
                let now = Utc::now();
                if !accepts_page(tx, &work, now).await? {
                    return Ok(());
                }
                if mark_affected_page(tx, &work).await? {
                    save_cursor(tx, &work.batch_id, work.cursor + 1).await?;
                } else {
                    SqlRuntime::execute(
                        SqlExec::Tx(tx),
                        "UPDATE ps_intake_plans SET phase = 'REPLAY', cursor = 0 WHERE batch_id = {}",
                        &[text(&work.batch_id)],
                    )
                    .await?;
                }
                extend(tx, &work.batch_id, now).await
            })
        })
        .await
    }

    async fn replay_page(&self, work: &PlanWork, disabled: &[MediaFacet]) -> AppResult<()> {
        let work = work.clone();
        let disabled = disabled.to_vec();
        SqlRuntime::run_in_transaction(&self.datastore, "replay_intake_plan_page", move |tx| {
            let (work, disabled) = (work.clone(), disabled.clone());
            Box::pin(async move {
                lock(tx).await?;
                let now = Utc::now();
                if !accepts_page(tx, &work, now).await? {
                    return Ok(());
                }
                let items = affected_page(tx, &work).await?;
                if let Some(last) = items.last() {
                    let cursor = last.position;
                    let items = items
                        .into_iter()
                        .map(|mut entry| {
                            let disabled_route = entry
                                .item
                                .details
                                .destination
                                .as_ref()
                                .and_then(|destination| route(&work, destination))
                                .is_some_and(|route| {
                                    disabled.contains(&route.selection.kind.facet())
                                });
                            if disabled_route {
                                entry.item = entry.item.keep(refusal::PLAN_FACET_DISABLED);
                            }
                            entry
                        })
                        .collect();
                    save_page(tx, &work, items).await?;
                    save_cursor(tx, &work.batch_id, cursor).await?;
                } else {
                    finish_plan(tx, &work.batch_id).await?;
                }
                extend(tx, &work.batch_id, now).await
            })
        })
        .await
    }

    async fn observed(&self, work: &PlanWork) -> AppResult<Vec<ObservedFile>> {
        let mut args = vec![text(&work.batch_id)];
        let sql = if let Some(group) = &work.group {
            args.push(text(&group.id));
            format!(
                "SELECT {FILE} FROM ps_intake_plan_items d JOIN ps_intake_items i
                   ON i.batch_id = d.batch_id AND i.sequence = d.sequence
                 WHERE d.batch_id = {{}} AND d.group_id = {{}} AND d.sequence > {{}}
                 ORDER BY d.sequence LIMIT {{}}"
            )
        } else {
            format!(
                "SELECT {FILE} FROM ps_intake_items i WHERE i.batch_id = {{}} AND {INPUT}
                 AND i.sequence > {{}} ORDER BY i.sequence LIMIT {{}}"
            )
        };
        args.extend([SqlArg::I64(work.cursor), SqlArg::I64(BLOCK)]);
        SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &args)
            .await?
            .iter()
            .map(observed_file)
            .collect()
    }

    async fn catalog_targets(&self, targets: &[CatalogTarget]) -> AppResult<Vec<TargetFacts>> {
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let mut args = Vec::with_capacity(targets.len() * 7);
        for target in targets {
            let season = target.season.map(|n| n.to_string());
            args.extend([
                SqlArg::I64(target.sequence),
                text(&target.title_id),
                SqlArg::OptText(season.clone()),
                SqlArg::OptText(season.as_ref().map(|n| format!("0{n}"))),
                SqlArg::OptText(season.map(|n| format!("00{n}"))),
                SqlArg::OptText(target.episode_id.clone()),
                SqlArg::I64(i64::from(target.season.is_none())),
            ]);
        }
        let mut facts = SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            &catalog_sql(targets.len()),
            &args,
        )
        .await?
        .iter()
        .map(|row| {
            Ok(TargetFacts {
                sequence: row.i64("seq")?,
                season_exists: row.i64("season_exists")? != 0,
                episode_still_exists: row.opt_text("episode_found")?.is_some(),
                multiple_files: row.i64("multiple_files")? != 0,
                archive_pairs: None,
                naming: IntakeEpisodeNaming {
                    episode_title: row.opt_text("episode_title")?,
                    season_name: row.opt_text("season_name")?,
                    absolute_episode: row.opt_text("absolute_number")?,
                },
                pair: row
                    .opt_text("file_id")?
                    .map(|id| -> AppResult<_> {
                        Ok(CatalogPair {
                            id,
                            path: row.text("file_path")?,
                            size: row.opt_i64("size_bytes")?,
                        })
                    })
                    .transpose()?,
            })
        })
        .collect::<AppResult<Vec<_>>>()?;
        let target_by_seq: HashMap<_, _> = targets
            .iter()
            .map(|target| (target.sequence, target))
            .collect();
        let mut requested = HashMap::new();
        let mut args = Vec::new();
        for fact in &facts {
            let target = target_by_seq[&fact.sequence];
            let Some(size) = target.size.filter(|size| *size > 0) else {
                continue;
            };
            if !(fact.multiple_files || !target.additional_episode_ids.is_empty())
                || (target.season.is_some() && !fact.episode_still_exists)
            {
                continue;
            }
            let mut episode_ids = target.additional_episode_ids.clone();
            episode_ids.extend(target.episode_id.iter().cloned());
            episode_ids.sort_unstable();
            args.extend([
                SqlArg::I64(target.sequence),
                text(&target.title_id),
                text(target.episode_id.as_deref().unwrap_or("")),
                SqlArg::I64(size),
                serialize(&episode_ids)?,
            ]);
            requested.insert(
                target.sequence,
                CatalogArchivePairs {
                    pairs: Vec::new(),
                    episode_ids,
                },
            );
        }
        if !requested.is_empty() {
            let postgres = matches!(self.datastore, StoreDatastore::Postgres { .. });
            for row in SqlRuntime::fetch_all(
                self.datastore.read_exec(),
                &archive_catalog_sql(postgres, requested.len()),
                &args,
            )
            .await?
            {
                if let Some(archive) = requested.get_mut(&row.i64("seq")?) {
                    archive.pairs.push(ExistingPair {
                        media_file_id: Some(row.text("file_id")?),
                        drive_file_id: None,
                        path: row.text("file_path")?,
                    });
                }
            }
            for fact in &mut facts {
                fact.archive_pairs = requested
                    .remove(&fact.sequence)
                    .filter(|archive| !archive.pairs.is_empty());
            }
        }
        Ok(facts)
    }

    async fn save(&self, work: &PlanWork, items: Vec<PlannedItem>) -> AppResult<()> {
        let work = work.clone();
        SqlRuntime::run_in_transaction(&self.datastore, "save_intake_plan_page", move |tx| {
            let (work, items) = (work.clone(), items.clone());
            Box::pin(async move {
                lock(tx).await?;
                let now = Utc::now();
                if !accepts_page(tx, &work, now).await? {
                    return Ok(());
                }
                if let Some(last) = items.last() {
                    let cursor = last.file.sequence;
                    if work.group.is_some() {
                        stage_correction(tx, &work, items).await?;
                    } else {
                        save_page(tx, &work, items.into_iter()
                            .map(|item| PageItem {
                                position: position(&work, item.file.sequence),
                                item,
                            })
                            .collect()).await?;
                    }
                    save_cursor(tx, &work.batch_id, cursor).await?;
                } else if work.group.is_some() {
                    SqlRuntime::execute(
                        SqlExec::Tx(tx),
                        "UPDATE ps_intake_plans SET phase = 'DISCOVER', cursor = 0 WHERE batch_id = {}",
                        &[text(&work.batch_id)],
                    ).await?;
                } else {
                    finish_plan(tx, &work.batch_id).await?;
                }
                extend(tx, &work.batch_id, now).await?;
                Ok(())
            })
        }).await
    }

    async fn fail(&self, work: &PlanWork, reason: &'static str) -> AppResult<()> {
        let work = work.clone();
        SqlRuntime::run_in_transaction(&self.datastore, "fail_intake_identification", move |tx| {
            let work = work.clone();
            Box::pin(async move {
                lock(tx).await?;
                if accepts_page(tx, &work, Utc::now()).await? {
                    SqlRuntime::execute(
                        SqlExec::Tx(tx),
                        "UPDATE ps_intake_plans SET state = 'FAILED', reason = {} WHERE batch_id = {}",
                        &[text(reason), text(&work.batch_id)],
                    ).await?;
                }
                Ok(())
            })
        }).await
    }

    async fn counts(&self, batch: &str) -> AppResult<Vec<(PlanDecision, i64)>> {
        SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            &format!(
                "SELECT d.decision, COUNT(*) AS total FROM ps_intake_plan_items d
             JOIN ps_intake_plans p ON p.batch_id = d.batch_id
             WHERE d.batch_id = {{}} AND {READY} GROUP BY d.decision ORDER BY d.decision"
            ),
            &[text(batch)],
        )
        .await?
        .iter()
        .map(|row| {
            Ok((
                PlanDecision::parse(&row.text("decision")?)?,
                row.i64("total")?,
            ))
        })
        .collect()
    }

    async fn groups(&self, batch: &str, after: i64, first: u32) -> AppResult<Vec<PlanGroup>> {
        SqlRuntime::fetch_all(self.datastore.read_exec(), &format!(
            "SELECT {GROUP} FROM ps_intake_groups g JOIN ps_intake_plans p ON p.batch_id = g.batch_id
             WHERE g.batch_id = {{}} AND {READY} AND g.sequence > {{}}
             ORDER BY g.sequence LIMIT {{}}"
        ), &[text(batch), SqlArg::I64(after), SqlArg::I64(first.into())])
            .await?.iter().map(plan_group).collect()
    }

    async fn items(
        &self,
        batch: &str,
        group: &str,
        after: i64,
        first: u32,
    ) -> AppResult<Vec<PlannedItem>> {
        SqlRuntime::fetch_all(self.datastore.read_exec(), &format!(
            "SELECT {FILE}, {GROUP}, d.decision, d.reason, d.details
             FROM ps_intake_plan_items d JOIN ps_intake_groups g ON g.batch_id = d.batch_id AND g.id = d.group_id
             JOIN ps_intake_items i ON i.batch_id = d.batch_id AND i.sequence = d.sequence
             JOIN ps_intake_plans p ON p.batch_id = d.batch_id
             WHERE d.batch_id = {{}} AND d.group_id = {{}} AND {READY} AND d.sequence > {{}}
             ORDER BY d.sequence LIMIT {{}}"
        ), &[text(batch), text(group), SqlArg::I64(after), SqlArg::I64(first.into())])
            .await?.iter().map(|row| Ok(PlannedItem {
                file: observed_file(row)?,
                group: plan_group(row)?,
                decision: PlanDecision::parse(&row.text("decision")?)?,
                reason: row.text("reason")?,
                details: deserialize(row, "details")?,
                coverage_key: None,
                alternative: None,
                catalog_pair: None,
            })).collect()
    }
}

fn plan_work(
    row: &SqlRow,
    batch: &str,
    cursor: i64,
    version: i64,
    phase: &str,
    routes: Vec<PlanRoute>,
) -> AppResult<PlanWork> {
    let snapshot: InventorySnapshot = deserialize(row, "snapshot")?;
    Ok(PlanWork {
        batch_id: batch.to_owned(),
        owner_id: row.text("owner_id")?,
        cursor,
        version,
        phase: match phase {
            "CLASSIFY" => PlanPhase::Classify,
            "RESET" => PlanPhase::Reset,
            "DISCOVER" => PlanPhase::Discover,
            "REPLAY" => PlanPhase::Replay,
            _ => return Err(AppError::Repository("invalid intake plan phase".into())),
        },
        source: snapshot.source,
        routes,
        group: row
            .opt_text("group_id")?
            .map(|_| plan_group(row))
            .transpose()?,
        resolution: if row.opt_text("resolution")?.is_some() {
            deserialize(row, "resolution")?
        } else {
            GroupResolution::default()
        },
    })
}

fn merge_resolution(
    mut resolution: GroupResolution,
    previous: GroupResolution,
    observed_title: Option<String>,
) -> GroupResolution {
    if resolution.kind.is_none()
        && (resolution.title_id.is_none() || resolution.title_id == previous.title_id)
    {
        resolution.kind = previous.kind;
    }
    resolution.title_id = resolution.title_id.or(previous.title_id).or(observed_title);
    resolution.season = resolution.season.or(previous.season);
    resolution
}

async fn save_cursor(tx: &mut SqlTx<'_>, batch: &str, cursor: i64) -> AppResult<()> {
    SqlRuntime::execute(
        SqlExec::Tx(tx),
        "UPDATE ps_intake_plans SET cursor = {} WHERE batch_id = {}",
        &[SqlArg::I64(cursor), text(batch)],
    )
    .await?;
    Ok(())
}

async fn finish_plan(tx: &mut SqlTx<'_>, batch: &str) -> AppResult<()> {
    SqlRuntime::execute(
        SqlExec::Tx(tx),
        "UPDATE ps_intake_plans SET state = 'READY', phase = 'CLASSIFY', group_id = NULL
         WHERE batch_id = {}",
        &[text(batch)],
    )
    .await?;
    Ok(())
}

async fn extend(tx: &mut SqlTx<'_>, batch: &str, now: DateTime<Utc>) -> AppResult<()> {
    let expires = tx_time(tx, now + PREVIEW_TTL);
    SqlRuntime::execute(
        SqlExec::Tx(tx),
        "UPDATE ps_intake_batches SET expires_at = {} WHERE id = {}",
        &[expires, text(batch)],
    )
    .await?;
    Ok(())
}

async fn accepts_page(tx: &mut SqlTx<'_>, work: &PlanWork, now: DateTime<Utc>) -> AppResult<bool> {
    let at = tx_time(tx, now);
    let row = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT p.group_id, g.version, p.phase FROM ps_intake_plans p JOIN ps_intake_batches b ON b.id = p.batch_id
         LEFT JOIN ps_intake_groups g ON g.batch_id = p.batch_id AND g.id = p.group_id
         WHERE p.batch_id = {} AND p.state = 'RESOLVING' AND p.version = {} AND p.cursor = {} AND b.expires_at > {}",
        &[text(&work.batch_id), SqlArg::I64(work.version), SqlArg::I64(work.cursor), at],
    ).await?;
    let Some(row) = row else { return Ok(false) };
    let phase = match work.phase {
        PlanPhase::Classify => "CLASSIFY",
        PlanPhase::Reset => "RESET",
        PlanPhase::Discover => "DISCOVER",
        PlanPhase::Replay => "REPLAY",
    };
    Ok(row.text("phase")? == phase
        && row.opt_text("group_id")?.as_deref()
            == work.group.as_ref().map(|group| group.id.as_str())
        && row.opt_i64("version")? == work.group.as_ref().map(|group| group.version))
}

fn catalog_sql(count: usize) -> String {
    let values = vec!["(CAST({} AS BIGINT), CAST({} AS TEXT), CAST({} AS TEXT), CAST({} AS TEXT), CAST({} AS TEXT), CAST({} AS TEXT), CAST({} AS BIGINT))"; count].join(", ");
    format!(
        "WITH wanted(seq, title_id, s1, s2, s3, episode_id, movie) AS (VALUES {values}),
              related AS (
                SELECT w.seq, w.episode_id,
                    CASE WHEN EXISTS (SELECT 1 FROM episodes e WHERE e.title_id = w.title_id
                        AND e.season_number IN (w.s1, w.s2, w.s3)) OR EXISTS (
                        SELECT 1 FROM collections c WHERE c.title_id = w.title_id AND c.collection_type = 'season'
                        AND c.collection_index IN (w.s1, w.s2, w.s3)
                    ) THEN 1 ELSE 0 END AS season_exists,
                    CASE WHEN w.movie = 1 THEN
                        (SELECT m.id FROM media_files m WHERE m.title_id = w.title_id ORDER BY m.file_path LIMIT 1)
                    ELSE
                        (SELECT l.file_id FROM file_episode_map l WHERE l.episode_id = w.episode_id LIMIT 1)
                    END AS first_id,
                    CASE WHEN w.movie = 1 THEN
                        EXISTS (SELECT 1 FROM media_files m WHERE m.title_id = w.title_id LIMIT 1 OFFSET 1)
                    ELSE
                        EXISTS (SELECT 1 FROM file_episode_map l WHERE l.episode_id = w.episode_id LIMIT 1 OFFSET 1)
                    END AS multiple
                FROM wanted w
              )
         SELECT r.seq, CAST(r.season_exists AS BIGINT) AS season_exists,
                CAST(CASE WHEN r.multiple THEN 1 ELSE 0 END AS BIGINT) AS multiple_files,
                f.id AS file_id, f.file_path, f.size_bytes,
                ep.title AS episode_title, ep.absolute_number, c.label AS season_name, ep.id AS episode_found
         FROM related r LEFT JOIN media_files f ON f.id = CASE WHEN r.multiple THEN NULL ELSE r.first_id END
         LEFT JOIN episodes ep ON ep.id = r.episode_id
         LEFT JOIN collections c ON c.id = ep.collection_id"
    )
}

// Both directions use file_episode_map indexes: episode_id for the scope,
// then the (file_id, episode_id) key for exact coverage.
pub(super) fn exact_episode_coverage(postgres: bool, file: &str, expected: &str) -> String {
    let (episodes, correlated) = if postgres {
        (
            format!("jsonb_array_elements_text(CAST({expected} AS JSONB)) AS e(value)"),
            " OFFSET 0",
        )
    } else {
        (format!("json_each({expected}) AS e"), "")
    };
    format!(
        "NOT EXISTS (SELECT 1 FROM file_episode_map l
                     WHERE l.file_id = {file} AND l.episode_id NOT IN (SELECT e.value FROM {episodes}){correlated})
         AND NOT EXISTS (SELECT 1 FROM {episodes}
                         WHERE NOT EXISTS (SELECT 1 FROM file_episode_map l
                                           WHERE l.file_id = {file} AND l.episode_id = e.value{correlated}))"
    )
}

fn archive_catalog_sql(postgres: bool, count: usize) -> String {
    let values = vec!["(CAST({} AS BIGINT), CAST({} AS TEXT), CAST({} AS TEXT), CAST({} AS BIGINT), CAST({} AS TEXT))"; count].join(", ");
    let coverage = exact_episode_coverage(postgres, "f.id", "k.episodes");
    let join = if postgres { "JOIN" } else { "CROSS JOIN" };
    let order = if postgres {
        r#"f.id COLLATE "C""#
    } else {
        "f.id COLLATE BINARY"
    };
    let movie_files = if postgres {
        "JOIN LATERAL (
             SELECT id, file_path, size_bytes FROM media_files WHERE title_id = s.title_id OFFSET 0
         ) f ON TRUE"
    } else {
        "CROSS JOIN media_files f INDEXED BY idx_media_files_title_path_size ON f.title_id = s.title_id"
    };
    let episode_files = if postgres {
        "JOIN LATERAL (
             SELECT f.id, f.file_path, f.size_bytes
             FROM (
                 SELECT file_id FROM file_episode_map WHERE episode_id = s.episode_id OFFSET 0
             ) l JOIN LATERAL (
                 SELECT id, file_path, size_bytes FROM media_files
                 WHERE id = l.file_id AND title_id = s.title_id OFFSET 0
             ) f ON TRUE
         ) f ON TRUE"
    } else {
        "CROSS JOIN file_episode_map l ON l.episode_id = s.episode_id
         CROSS JOIN media_files f ON f.id = l.file_id AND f.title_id = s.title_id"
    };
    // Walk each episode or movie once per page. Rank matches per distinct
    // size and coverage before joining them back to the incoming rows.
    format!(
        "WITH wanted(seq, title_id, episode_id, size_bytes, episodes) AS (VALUES {values}),
              keys AS MATERIALIZED (
                  SELECT DISTINCT title_id, episode_id, size_bytes, episodes FROM wanted
              ),
              scopes AS (
                  SELECT DISTINCT title_id, episode_id FROM keys
              ),
              files AS MATERIALIZED (
                  SELECT s.title_id, s.episode_id, f.id, f.file_path, f.size_bytes
                  FROM scopes s {movie_files}
                  WHERE s.episode_id = ''
                  UNION ALL
                  SELECT s.title_id, s.episode_id, f.id, f.file_path, f.size_bytes
                  FROM scopes s {episode_files}
                  WHERE s.episode_id <> ''
              ),
              ranked AS (
                  SELECT k.title_id, k.episode_id, k.size_bytes, k.episodes, f.id AS file_id, f.file_path,
                         ROW_NUMBER() OVER (
                             PARTITION BY k.title_id, k.episode_id, k.size_bytes, k.episodes
                             ORDER BY {order}
                         ) AS priority
                  FROM files f {join} keys k ON k.title_id = f.title_id
                    AND k.episode_id = f.episode_id AND k.size_bytes = f.size_bytes
                  WHERE {coverage}
              )
         SELECT w.seq, r.file_id, r.file_path
         FROM wanted w JOIN ranked r ON r.title_id = w.title_id AND r.episode_id = w.episode_id
             AND r.size_bytes = w.size_bytes AND r.episodes = w.episodes
         WHERE r.priority <= {MAX_CATALOG_ARCHIVE_PAIRS}
         ORDER BY w.seq, r.priority"
    )
}

fn destination_key(dest: &PlanDestination) -> String {
    use unicode_normalization::UnicodeNormalization as _;
    serde_json::to_string(&(
        &dest.drive_id,
        &dest.drive_folder_id,
        dest.relative_path.nfc().collect::<String>().to_lowercase(),
        dest.name.nfc().collect::<String>().to_lowercase(),
    ))
    .expect("intake destination encodes")
}

fn route<'a>(work: &'a PlanWork, dest: &PlanDestination) -> Option<&'a PlanRoute> {
    work.routes.iter().find(|route| {
        route.selection.library_id == dest.library_id
            && route.selection.root_id == dest.root_id
            && route.selection.drive_id == dest.drive_id
            && route.drive_folder_id == dest.drive_folder_id
    })
}

fn absolute_destination(work: &PlanWork, dest: &PlanDestination) -> Option<String> {
    let route = route(work, dest)?;
    Some(path_to_stored_string(
        stored_path_to_path_buf(&route.root_path)
            .join(&dest.relative_path)
            .join(&dest.name),
    ))
}

fn observed_catalog_path(work: &PlanWork, item: &PlannedItem) -> Option<String> {
    let dest = item.details.destination.as_ref()?;
    let route = route(work, dest)?;
    // The route explicitly binds this Drive folder to the catalog root. Only
    // a scan starting exactly at that folder can attest the catalog path.
    if work.source.drive_id != dest.drive_id || work.source.folder_id != dest.drive_folder_id {
        return None;
    }
    let file = stored_path_to_path_buf(&item.catalog_pair.as_ref()?.path);
    let root = stored_path_to_path_buf(&route.root_path);
    let path: Option<Vec<_>> = file
        .strip_prefix(root)
        .ok()?
        .components()
        .map(|component| match component {
            std::path::Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    Some(path?.join("/"))
}

// Positions in the current version go after positions from earlier versions.
// A group correction uses that range so it cannot displace an established pair.
fn position(work: &PlanWork, sequence: i64) -> i64 {
    work.version * (scryer_application::intake::INVENTORY_LIMIT + 1) + sequence
}

#[derive(serde::Deserialize, serde::Serialize)]
struct Candidate {
    decision: PlanDecision,
    reason: String,
    details: PlanDetails,
    coverage_key: Option<String>,
    alternative: Option<PlanDestination>,
    catalog_pair: Option<CatalogPair>,
}

impl Candidate {
    fn from_item(item: &PlannedItem) -> Self {
        Self {
            decision: item.decision,
            reason: item.reason.clone(),
            details: item.details.clone(),
            coverage_key: item.coverage_key.clone(),
            alternative: item.alternative.clone(),
            catalog_pair: item.catalog_pair.clone(),
        }
    }

    fn into_item(self, file: ObservedFile, group: PlanGroup) -> PlannedItem {
        PlannedItem {
            file,
            group,
            decision: self.decision,
            reason: self.reason,
            details: self.details,
            coverage_key: self.coverage_key,
            alternative: self.alternative,
            catalog_pair: self.catalog_pair,
        }
    }
}

const INSERT_ITEMS: &str = "INSERT INTO ps_intake_plan_items
    (batch_id, sequence, group_id, decision, reason, details, coverage_key, content_md5,
     destination_key, position, candidate, base_coverage, base_destination, replay_version)";

fn candidate_columns(position: i64, item: &PlannedItem) -> AppResult<[SqlArg; 4]> {
    Ok([
        SqlArg::I64(position),
        serialize(&Candidate::from_item(item))?,
        SqlArg::OptText(item.coverage_key.clone()),
        SqlArg::OptText(item.details.destination.as_ref().map(destination_key)),
    ])
}

async fn stage_correction(
    tx: &mut SqlTx<'_>,
    work: &PlanWork,
    items: Vec<PlannedItem>,
) -> AppResult<()> {
    let mut keys = BTreeSet::new();
    let mut args = vec![text(&work.batch_id)];
    args.extend(items.iter().map(|item| SqlArg::I64(item.file.sequence)));
    let old = SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        &format!(
            "SELECT base_coverage, COALESCE(destination_key, base_destination) AS destination
             FROM ps_intake_plan_items WHERE batch_id = {{}} AND sequence IN ({})",
            filter_values(items.len())
        ),
        &args,
    )
    .await?;
    for row in old {
        add_replay_keys(
            &mut keys,
            row.opt_text("base_coverage")?,
            row.opt_text("destination")?,
        );
    }
    let mut rows = Vec::with_capacity(items.len());
    if let (Some(group), Some(item)) = (
        &work.group,
        items.iter().find(|item| item.details.title_id.is_some()),
    ) {
        SqlRuntime::execute(
            SqlExec::Tx(tx),
            "UPDATE ps_intake_groups SET title_id = {}, label = {} WHERE batch_id = {} AND id = {}",
            &[
                SqlArg::OptText(item.details.title_id.clone()),
                text(&item.group.label),
                text(&work.batch_id),
                text(&group.id),
            ],
        )
        .await?;
    }
    for item in items {
        add_replay_keys(
            &mut keys,
            item.coverage_key.clone(),
            item.details.destination.as_ref().map(destination_key),
        );
        let mut row = vec![
            text(&work.batch_id),
            SqlArg::I64(item.file.sequence),
            text(&item.group.id),
            text(item.decision.as_str()),
            text(&item.reason),
            serialize(&item.details)?,
            SqlArg::OptText(None),
            SqlArg::OptText(None),
            SqlArg::OptText(None),
        ];
        row.extend(candidate_columns(
            position(work, item.file.sequence),
            &item,
        )?);
        row.push(SqlArg::I64(work.version));
        rows.push(row);
    }
    SqlRuntime::execute_batch_insert(
        tx,
        INSERT_ITEMS,
        14,
        rows,
        "ON CONFLICT (batch_id, sequence) DO UPDATE SET
            coverage_key = NULL, content_md5 = NULL, destination_key = NULL,
            position = excluded.position, candidate = excluded.candidate,
            base_coverage = excluded.base_coverage, base_destination = excluded.base_destination,
            replay_version = excluded.replay_version",
    )
    .await?;
    let keys = keys
        .into_iter()
        .map(|(kind, key)| replay_key_row(&work.batch_id, kind, key, 0))
        .collect();
    SqlRuntime::execute_batch_insert(
        tx,
        INSERT_REPLAY_KEYS,
        4,
        keys,
        "ON CONFLICT (batch_id, kind, key) DO NOTHING",
    )
    .await?;
    Ok(())
}

const INSERT_REPLAY_KEYS: &str =
    "INSERT INTO ps_intake_replay_keys (batch_id, kind, key, after_position)";

fn add_replay_keys(
    keys: &mut BTreeSet<(i64, String)>,
    coverage: Option<String>,
    destination: Option<String>,
) {
    if let Some(coverage) = coverage {
        keys.insert((0, coverage));
    }
    if let Some(destination) = destination {
        keys.insert((1, destination.clone()));
        keys.insert((2, destination));
    }
}

fn replay_key_row(batch: &str, kind: i64, key: String, after_position: i64) -> Vec<SqlArg> {
    vec![
        text(batch),
        SqlArg::I64(kind),
        text(key),
        SqlArg::I64(after_position),
    ]
}

fn replay_hits_sql(kind: i64, postgres: bool) -> AppResult<String> {
    let column = match kind {
        0 => "base_coverage",
        1 => "base_destination",
        2 => "destination_key",
        _ => {
            return Err(AppError::Repository(
                "invalid intake replay key kind".into(),
            ));
        }
    };
    let aggregate = if postgres {
        "COALESCE(CAST(json_agg(position) AS TEXT), '[]')"
    } else {
        "json_group_array(position)"
    };
    Ok(format!(
        "WITH keys AS (
             SELECT batch_id, key, after_position FROM ps_intake_replay_keys
             WHERE batch_id = {{}} AND kind = {{}} ORDER BY key LIMIT {BLOCK}
         ), budget AS (
             SELECT {BLOCK} / NULLIF(COUNT(*), 0) AS hit_limit FROM keys
         )
         SELECT k.key, budget.hit_limit, (
             SELECT {aggregate} FROM (
                 SELECT d.position FROM ps_intake_plan_items d
                 WHERE d.batch_id = k.batch_id AND d.{column} = k.key
                   AND d.position > k.after_position
                 ORDER BY d.position LIMIT (SELECT hit_limit FROM budget)
             ) AS hits
         ) AS positions
         FROM keys k CROSS JOIN budget"
    ))
}

// The selected keys share one hit budget. Each key keeps its own checkpoint
// because a single key can match thousands of rows.
async fn mark_affected_page(tx: &mut SqlTx<'_>, work: &PlanWork) -> AppResult<bool> {
    // Drain both destination kinds first so each episode is paged only once.
    let Some(first) = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT COALESCE(
             (SELECT kind FROM ps_intake_replay_keys
              WHERE batch_id = {} AND kind > 0 ORDER BY kind, key LIMIT 1),
             (SELECT kind FROM ps_intake_replay_keys
              WHERE batch_id = {} AND kind = 0 LIMIT 1)
         ) AS kind",
        &[text(&work.batch_id), text(&work.batch_id)],
    )
    .await?
    else {
        return Ok(false);
    };
    let Some(kind) = first.opt_i64("kind")? else {
        return Ok(false);
    };
    let sql = replay_hits_sql(kind, matches!(tx, SqlTx::Postgres(_)))?;
    let rows = SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        &sql,
        &[text(&work.batch_id), SqlArg::I64(kind)],
    )
    .await?;
    let mut positions = BTreeSet::new();
    let mut exhausted = Vec::new();
    let mut cursors = Vec::new();
    for row in rows {
        let hits: Vec<i64> = deserialize(&row, "positions")?;
        let key = row.text("key")?;
        if hits.len() < row.i64("hit_limit")? as usize {
            exhausted.push(text(key));
        } else if let Some(last) = hits.iter().max() {
            cursors.push(replay_key_row(&work.batch_id, kind, key, *last));
        }
        positions.extend(hits);
    }
    if !positions.is_empty() {
        let values = filter_values(positions.len());
        let mut args = vec![text(&work.batch_id)];
        args.extend(positions.into_iter().map(SqlArg::I64));
        if kind != 0 {
            // Limit the position probes before filtering coverage so SQLite
            // uses the position index instead of walking the coverage index.
            SqlRuntime::execute(
                SqlExec::Tx(tx),
                &format!(
                    "{INSERT_REPLAY_KEYS}
                     SELECT DISTINCT batch_id, 0, base_coverage, 0 FROM (
                         SELECT batch_id, base_coverage FROM ps_intake_plan_items
                         WHERE batch_id = {{}} AND position IN ({values}) LIMIT {BLOCK}
                     ) AS hits
                     WHERE base_coverage IS NOT NULL
                     ON CONFLICT (batch_id, kind, key) DO NOTHING"
                ),
                &args,
            )
            .await?;
        }
        args.insert(0, SqlArg::I64(work.version));
        args.push(SqlArg::I64(work.version));
        SqlRuntime::execute(
            SqlExec::Tx(tx),
            &format!(
                "UPDATE ps_intake_plan_items SET replay_version = {{}} WHERE batch_id = {{}}
                 AND position IN ({values}) AND replay_version <> {{}}"
            ),
            &args,
        )
        .await?;
    }
    if !exhausted.is_empty() {
        let values = filter_values(exhausted.len());
        let mut args = vec![text(&work.batch_id), SqlArg::I64(kind)];
        args.extend(exhausted);
        SqlRuntime::execute(
            SqlExec::Tx(tx),
            &format!("DELETE FROM ps_intake_replay_keys WHERE batch_id = {{}} AND kind = {{}} AND key IN ({values})"),
            &args,
        )
        .await?;
    }
    SqlRuntime::execute_batch_insert(
        tx,
        INSERT_REPLAY_KEYS,
        4,
        cursors,
        "ON CONFLICT (batch_id, kind, key) DO UPDATE SET after_position = excluded.after_position",
    )
    .await?;
    Ok(true)
}

pub(super) async fn prune_replay_keys(
    tx: &mut SqlTx<'_>,
    batch: &str,
    limit: i64,
) -> AppResult<bool> {
    if SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT kind FROM ps_intake_replay_keys WHERE batch_id = {} LIMIT 1",
        &[text(batch)],
    )
    .await?
    .is_none()
    {
        return Ok(false);
    }
    SqlRuntime::execute(
        SqlExec::Tx(tx),
        "DELETE FROM ps_intake_replay_keys WHERE batch_id = {} AND (kind, key) IN (
           SELECT kind, key FROM ps_intake_replay_keys WHERE batch_id = {}
           ORDER BY kind, key LIMIT {})",
        &[text(batch), text(batch), SqlArg::I64(limit)],
    )
    .await?;
    Ok(true)
}

fn affected_page_sql(postgres: bool) -> String {
    // Hydrate from the bounded page using exact keys. SQLite's CROSS JOIN and
    // Postgres's limited lateral lookups keep the page on the outside.
    let joins = if postgres {
        "JOIN LATERAL (
             SELECT sequence, drive_file_id, name_json, path, size_bytes, md5
             FROM ps_intake_items WHERE batch_id = a.batch_id AND sequence = a.sequence LIMIT 1
         ) i ON TRUE
         JOIN LATERAL (
             SELECT id, sequence, label, title_id, version
             FROM ps_intake_groups WHERE batch_id = a.batch_id AND id = a.group_id LIMIT 1
         ) g ON TRUE"
    } else {
        "CROSS JOIN ps_intake_items i CROSS JOIN ps_intake_groups g
         WHERE i.batch_id = a.batch_id AND i.sequence = a.sequence
           AND g.batch_id = a.batch_id AND g.id = a.group_id"
    };
    format!(
        "WITH affected AS (
             SELECT batch_id, sequence, group_id, position, candidate FROM ps_intake_plan_items
             WHERE batch_id = {{}} AND replay_version = {{}} AND replay_version > 0
               AND position > {{}} ORDER BY position LIMIT {BLOCK}
         )
         SELECT {FILE}, {GROUP}, a.position, a.candidate
         FROM affected a
         {joins}
         ORDER BY a.position"
    )
}

struct PageItem {
    position: i64,
    item: PlannedItem,
}

async fn affected_page(tx: &mut SqlTx<'_>, work: &PlanWork) -> AppResult<Vec<PageItem>> {
    let sql = affected_page_sql(matches!(tx, SqlTx::Postgres(_)));
    SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        &sql,
        &[
            text(&work.batch_id),
            SqlArg::I64(work.version),
            SqlArg::I64(work.cursor),
        ],
    )
    .await?
    .iter()
    .map(|row| {
        let candidate: Candidate = deserialize(row, "candidate")?;
        Ok(PageItem {
            position: row.i64("position")?,
            item: candidate.into_item(observed_file(row)?, plan_group(row)?),
        })
    })
    .collect()
}

async fn save_page(tx: &mut SqlTx<'_>, work: &PlanWork, items: Vec<PageItem>) -> AppResult<()> {
    let first_position = items[0].position;
    let destinations: Vec<_> = items
        .iter()
        .flat_map(|PageItem { item, .. }| {
            item.details
                .destination
                .iter()
                .chain(item.alternative.iter())
        })
        .collect();
    let mut taken = occupied_destinations(tx, work, first_position, &destinations).await?;
    let observations =
        catalog_observations(tx, work, items.iter().map(|entry| &entry.item)).await?;
    // DISCOVER schedules the whole coverage group. Its earlier items have already
    // been replayed, and this page adds matches in position order.
    let mut earlier = earlier_coverage(tx, &work.batch_id, first_position, &items, false).await?;
    let mut earlier_fingerprints =
        earlier_coverage(tx, &work.batch_id, first_position, &items, true).await?;

    let mut groups = Vec::new();
    let mut visited = HashSet::new();
    let mut rows = Vec::with_capacity(items.len());
    for PageItem {
        position: at,
        mut item,
    } in items
    {
        let base = candidate_columns(at, &item)?;
        let fingerprints = coverage_fingerprints(&item.file);
        let (exact, legacy) = item
            .coverage_key
            .as_ref()
            .zip(fingerprints.as_ref())
            .map_or((None, None), |(coverage, (exact, md5))| {
                (
                    earlier_fingerprints.get(&(coverage.clone(), Some(exact.clone()))),
                    earlier_fingerprints.get(&(coverage.clone(), Some(md5.clone()))),
                )
            });
        if item.details.destination.is_some() {
            if let Some(pair) = &item.catalog_pair {
                let proof =
                    observed_catalog_path(work, &item).and_then(|path| observations.get(&path));
                let same_source =
                    proof.is_some_and(|file| file.drive_file_id == item.file.drive_file_id);
                let md5 = proof
                    .filter(|file| file.size == pair.size)
                    .and_then(|file| file.md5.as_deref());
                let existing = ExistingPair {
                    media_file_id: Some(pair.id.clone()),
                    drive_file_id: proof.map(|file| file.drive_file_id.clone()),
                    path: pair.path.clone(),
                };
                let size = pair.size;
                item = item.compare_existing(existing, md5, size, same_source);
            }
            if item.catalog_pair.is_none() || item.decision == PlanDecision::AdditionalVersion {
                let identical =
                    exact.or(legacy.filter(|retained| retained.file.size == item.file.size));
                if let Some(retained) = identical {
                    // The pair names the retained file that proves byte equality.
                    item = item.compare_existing(
                        retained.intake_pair(),
                        retained.file.md5.as_deref(),
                        retained.file.size,
                        false,
                    );
                } else if item.catalog_pair.is_none()
                    && let Some(coverage) = &item.coverage_key
                    && let Some(first) = earlier.get(&(coverage.clone(), None))
                {
                    // A raw MD5 match with a different size is still an evidence
                    // conflict here. Additional versions refer to the principal
                    // or to the catalog pair carried by the replayed first item.
                    let proof = legacy.unwrap_or(first);
                    let pair = first
                        .catalog_pair
                        .clone()
                        .unwrap_or_else(|| first.intake_pair());
                    item = item.compare_existing(
                        pair,
                        proof.file.md5.as_deref(),
                        proof.file.size,
                        false,
                    );
                }
            }
        }

        let key = if let Some(dest) = &item.details.destination {
            reserve_destination(&mut taken, work, dest).or_else(|| {
                if item.decision != PlanDecision::AdditionalVersion {
                    return None;
                }
                let alternative = item.alternative.take()?;
                let key = reserve_destination(&mut taken, work, &alternative)?;
                item.details.destination = Some(alternative);
                Some(key)
            })
        } else {
            None
        };
        if key.is_none() && item.details.destination.is_some() {
            item = item.keep(refusal::PLAN_DESTINATION_CONFLICT);
        }
        let mut fingerprint = None;
        if let Some(coverage) = &item.coverage_key {
            earlier
                .entry((coverage.clone(), None))
                .or_insert_with(|| RetainedFile {
                    file: item.file.clone(),
                    catalog_pair: item
                        .details
                        .pair
                        .as_ref()
                        .filter(|pair| pair.media_file_id.is_some())
                        .cloned(),
                });
            if let Some((exact, md5)) = fingerprints {
                // With a catalog pair the index seeks directly to the size.
                // Without one the raw MD5 also preserves size conflicts.
                let stored = if item.catalog_pair.is_some() {
                    exact
                } else {
                    md5
                };
                earlier_fingerprints
                    .entry((coverage.clone(), Some(stored.clone())))
                    .or_insert_with(|| RetainedFile {
                        file: item.file.clone(),
                        catalog_pair: None,
                    });
                fingerprint = Some(stored);
            }
        }
        if visited.insert(item.group.id.clone()) && work.phase == PlanPhase::Classify {
            groups.push(vec![
                text(&work.batch_id),
                text(&item.group.id),
                SqlArg::I64(item.group.sequence),
                text(&item.group.label),
                SqlArg::OptText(item.group.title_id.clone()),
                SqlArg::I64(work.version),
            ]);
        }
        let mut row = vec![
            text(&work.batch_id),
            SqlArg::I64(item.file.sequence),
            text(item.group.id),
            text(item.decision.as_str()),
            text(item.reason),
            serialize(&item.details)?,
            SqlArg::OptText(item.coverage_key),
            SqlArg::OptText(fingerprint),
            SqlArg::OptText(key),
        ];
        row.extend(base);
        row.push(SqlArg::I64(0));
        rows.push(row);
    }
    if work.phase == PlanPhase::Replay {
        let mut args = vec![
            SqlArg::I64(work.version),
            text(&work.batch_id),
            SqlArg::I64(work.version),
        ];
        let groups = filter_values(visited.len());
        args.extend(visited.into_iter().map(text));
        SqlRuntime::execute(
            SqlExec::Tx(tx),
            &format!("UPDATE ps_intake_groups SET version = {{}} WHERE batch_id = {{}} AND version < {{}}
                      AND id IN ({groups})"),
            &args,
        ).await?;
    }
    SqlRuntime::execute_batch_insert(
        tx,
        "INSERT INTO ps_intake_groups (batch_id, id, sequence, label, title_id, version)",
        6,
        groups,
        "ON CONFLICT (batch_id, id) DO NOTHING",
    )
    .await?;
    SqlRuntime::execute_batch_insert(
        tx,
        INSERT_ITEMS,
        14,
        rows,
        "ON CONFLICT (batch_id, sequence) DO UPDATE SET decision = excluded.decision,
            reason = excluded.reason, details = excluded.details,
            coverage_key = excluded.coverage_key, content_md5 = excluded.content_md5,
            destination_key = excluded.destination_key, position = excluded.position,
            replay_version = excluded.replay_version",
    )
    .await?;
    Ok(())
}

fn reserve_destination(
    taken: &mut HashSet<String>,
    work: &PlanWork,
    dest: &PlanDestination,
) -> Option<String> {
    let key = destination_key(dest);
    let path = absolute_destination(work, dest)?;
    if taken.contains(&key) || taken.contains(&path) {
        return None;
    }
    taken.insert(path);
    taken.insert(key.clone());
    Some(key)
}

fn catalog_paths_sql(count: usize) -> String {
    format!(
        "SELECT file_path FROM media_files WHERE file_path IN ({})",
        filter_values(count)
    )
}

async fn occupied_destinations(
    tx: &mut SqlTx<'_>,
    work: &PlanWork,
    first_position: i64,
    destinations: &[&PlanDestination],
) -> AppResult<HashSet<String>> {
    if destinations.is_empty() {
        return Ok(HashSet::new());
    }
    let paths: BTreeSet<_> = destinations
        .iter()
        .filter_map(|dest| absolute_destination(work, dest))
        .collect();
    let keys: BTreeSet<_> = destinations
        .iter()
        .map(|dest| destination_key(dest))
        .collect();
    let mut args = vec![text(&work.batch_id)];
    args.extend(keys.iter().map(text));
    let mut sql = format!(
        "SELECT d.destination_key FROM ps_intake_plan_items d
         WHERE d.batch_id = {{}} AND d.destination_key IN ({})",
        filter_values(keys.len())
    );
    if work.phase == PlanPhase::Replay {
        sql.push_str(" AND (d.position < {} OR d.replay_version <> {})");
        args.extend([SqlArg::I64(first_position), SqlArg::I64(work.version)]);
    }
    let mut taken: HashSet<_> = SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args)
        .await?
        .iter()
        .map(|row| row.text("destination_key"))
        .collect::<AppResult<_>>()?;
    if !paths.is_empty() {
        taken.extend(
            SqlRuntime::fetch_all(
                SqlExec::Tx(tx),
                &catalog_paths_sql(paths.len()),
                &paths.into_iter().map(text).collect::<Vec<_>>(),
            )
            .await?
            .iter()
            .map(|row| row.text("file_path"))
            .collect::<AppResult<Vec<_>>>()?,
        );
    }
    Ok(taken)
}

type Coverage = (String, Option<String>);
type CoverageMatches = HashMap<Coverage, RetainedFile>;

struct RetainedFile {
    file: ObservedFile,
    catalog_pair: Option<ExistingPair>,
}

impl RetainedFile {
    fn intake_pair(&self) -> ExistingPair {
        ExistingPair {
            media_file_id: None,
            drive_file_id: Some(self.file.drive_file_id.clone()),
            path: self.file.path.clone(),
        }
    }
}

fn coverage_fingerprints(file: &ObservedFile) -> Option<(String, String)> {
    let (md5, size) = file.fingerprint()?;
    Some((
        format!("{}:{size}", md5.to_ascii_lowercase()),
        md5.to_owned(),
    ))
}

/// Reads the inventory file whose sequence `sequence` selects for each
/// `wanted` key. SQLite's CROSS JOIN and Postgres's limited lateral keep the
/// bounded page on the outside, with or without statistics: starting from the
/// batch would read all of it for every page.
fn wanted_files(postgres: bool, sequence: &str) -> String {
    if postgres {
        format!(
            "FROM wanted w JOIN LATERAL (
                 SELECT sequence, drive_file_id, name_json, path, size_bytes, md5
                 FROM ps_intake_items WHERE batch_id = {{}} AND sequence = ({sequence}) LIMIT 1
             ) i ON TRUE
             WHERE TRUE"
        )
    } else {
        format!(
            "FROM wanted w CROSS JOIN ps_intake_items i
             WHERE i.batch_id = {{}} AND i.sequence = ({sequence})"
        )
    }
}

fn earlier_coverage_sql(postgres: bool, keys: usize, by_fingerprint: bool) -> String {
    let values = vec!["(CAST({} AS TEXT), CAST({} AS TEXT))"; keys].join(", ");
    let fingerprint = if by_fingerprint {
        "AND d.content_md5 = w.fingerprint"
    } else {
        ""
    };
    // Only the first coverage reference can supply the catalog pair. Fetch
    // just the pair by primary key after selecting that file from the page.
    let catalog_pair = if by_fingerprint {
        "CAST(NULL AS TEXT)".to_owned()
    } else {
        let pair = if postgres {
            "CAST(d.details AS JSON) ->> 'pair'"
        } else {
            "json_extract(d.details, '$.pair')"
        };
        format!(
            "(SELECT {pair} FROM ps_intake_plan_items d
              WHERE d.batch_id = {{}} AND d.sequence = i.sequence
                AND d.decision = 'ADDITIONAL_VERSION')"
        )
    };
    let files = wanted_files(
        postgres,
        &format!(
            "SELECT d.sequence FROM ps_intake_plan_items d
             WHERE d.batch_id = {{}} AND d.coverage_key = w.key {fingerprint}
               AND d.position < {{}}
             ORDER BY d.position LIMIT 1"
        ),
    );
    format!(
        "WITH wanted(key, fingerprint) AS (VALUES {values})
         SELECT {FILE}, w.key AS coverage_key, w.fingerprint AS wanted_fingerprint,
                {catalog_pair} AS catalog_pair {files}"
    )
}

fn catalog_observations_sql(postgres: bool, paths: usize) -> String {
    let values = vec!["(CAST({} AS TEXT))"; paths].join(", ");
    let files = wanted_files(
        postgres,
        "SELECT candidate.sequence FROM ps_intake_items candidate
         WHERE candidate.batch_id = {} AND candidate.path = w.path
           AND candidate.decision = 'INCLUDED' AND candidate.target = 'FILE' LIMIT 1",
    );
    format!(
        "WITH wanted(path) AS (VALUES {values})
         SELECT {FILE} {files}
           AND NOT EXISTS (
              SELECT 1 FROM ps_intake_items other
              WHERE other.batch_id = {{}} AND other.path = w.path
                AND other.decision = 'INCLUDED' AND other.target = 'FILE'
                AND other.sequence <> i.sequence LIMIT 1 OFFSET 0
           )"
    )
}

async fn earlier_coverage(
    tx: &mut SqlTx<'_>,
    batch: &str,
    first_position: i64,
    items: &[PageItem],
    by_fingerprint: bool,
) -> AppResult<CoverageMatches> {
    let mut keys = BTreeSet::new();
    for entry in items {
        let Some(key) = &entry.item.coverage_key else {
            continue;
        };
        if by_fingerprint {
            // A correction can change which key form the catalog facts imply.
            // Seek both forms in the same bounded page query.
            if let Some((exact, md5)) = coverage_fingerprints(&entry.item.file) {
                keys.insert((key.clone(), Some(exact)));
                keys.insert((key.clone(), Some(md5)));
            }
        } else if entry.item.catalog_pair.is_none() {
            keys.insert((key.clone(), None));
        }
    }
    if keys.is_empty() {
        return Ok(HashMap::new());
    }
    let sql = earlier_coverage_sql(matches!(tx, SqlTx::Postgres(_)), keys.len(), by_fingerprint);
    let mut args: Vec<_> = keys
        .into_iter()
        .flat_map(|(key, fingerprint)| [text(key), SqlArg::OptText(fingerprint)])
        .collect();
    if !by_fingerprint {
        args.push(text(batch));
    }
    args.extend([text(batch), text(batch), SqlArg::I64(first_position)]);
    SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args)
        .await?
        .iter()
        .map(|row| {
            let key = (
                row.text("coverage_key")?,
                row.opt_text("wanted_fingerprint")?,
            );
            let catalog_pair = if row.opt_text("catalog_pair")?.is_some() {
                deserialize(row, "catalog_pair")?
            } else {
                None
            };
            Ok((
                key,
                RetainedFile {
                    file: observed_file(row)?,
                    catalog_pair,
                },
            ))
        })
        .collect()
}

async fn catalog_observations<'a>(
    tx: &mut SqlTx<'_>,
    work: &PlanWork,
    items: impl Iterator<Item = &'a PlannedItem>,
) -> AppResult<HashMap<String, ObservedFile>> {
    let paths: BTreeSet<_> = items
        .filter_map(|item| observed_catalog_path(work, item))
        .collect();
    if paths.is_empty() {
        return Ok(HashMap::new());
    }
    let sql = catalog_observations_sql(matches!(tx, SqlTx::Postgres(_)), paths.len());
    let mut args: Vec<_> = paths.into_iter().map(text).collect();
    args.extend([
        text(&work.batch_id),
        text(&work.batch_id),
        text(&work.batch_id),
    ]);
    SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args)
        .await?
        .iter()
        .map(|row| {
            let file = observed_file(row)?;
            Ok((file.path.clone(), file))
        })
        .collect()
}

#[cfg(test)]
mod tests;
