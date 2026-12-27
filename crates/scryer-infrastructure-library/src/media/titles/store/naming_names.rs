use std::collections::{HashMap, HashSet};

use scryer_application::TitleNamingTarget;

use crate::media::catalog_sources::time_arg;

use super::{
    AppResult, DateTime, SqlArg, SqlExec, SqlRuntime, SqlTx, StoreDatastore, Utc,
    id_list_statements, max_binds, parse_facet, sql_placeholders,
};

pub(super) async fn read(
    datastore: &StoreDatastore,
    ids: &[String],
) -> AppResult<HashMap<String, String>> {
    let bind_limit = max_binds(&datastore.read_exec());
    let (ids, per_statement) = id_list_statements(ids, 1, 0, bind_limit, bind_limit);
    let mut names = HashMap::new();
    for chunk in ids.chunks(per_statement) {
        let sql = format!(
            "SELECT title_id, name FROM ps_title_naming_names WHERE title_id IN ({})",
            sql_placeholders(chunk.len())
        );
        let args = chunk.iter().cloned().map(SqlArg::Text).collect::<Vec<_>>();
        for row in SqlRuntime::fetch_all(datastore.read_exec(), &sql, &args).await? {
            names.insert(row.text("title_id")?, row.text("name")?);
        }
    }
    Ok(names)
}

async fn read_targets(
    exec: SqlExec<'_, '_>,
    ids: &[String],
    lock: &str,
) -> AppResult<Vec<TitleNamingTarget>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT id, library_id, facet, folder_path FROM titles WHERE id IN ({}){lock}",
        sql_placeholders(ids.len())
    );
    let args = ids.iter().cloned().map(SqlArg::Text).collect::<Vec<_>>();
    SqlRuntime::fetch_all(exec, &sql, &args)
        .await?
        .into_iter()
        .map(|row| {
            Ok(TitleNamingTarget {
                id: row.text("id")?,
                library_id: row.text("library_id")?,
                facet: parse_facet(&row.text("facet")?),
                folder_path: row.opt_text("folder_path")?,
            })
        })
        .collect()
}

pub(super) async fn targets(
    datastore: &StoreDatastore,
    ids: &[String],
) -> AppResult<Vec<TitleNamingTarget>> {
    read_targets(datastore.read_exec(), ids, "").await
}

pub(super) async fn write(
    datastore: &StoreDatastore,
    choices: &[(TitleNamingTarget, Option<String>)],
    actor_id: &str,
    chosen_at: DateTime<Utc>,
    check_folder: bool,
) -> AppResult<HashSet<String>> {
    if choices.is_empty() {
        return Ok(HashSet::new());
    }
    let choices = choices.to_vec();
    let actor_id = actor_id.to_owned();
    let chosen_at = time_arg(
        matches!(datastore, StoreDatastore::Postgres { .. }),
        chosen_at,
    );
    SqlRuntime::run_in_transaction(datastore, "write_title_naming_names", move |tx| {
        let choices = choices.clone();
        let actor_id = actor_id.clone();
        let chosen_at = chosen_at.clone();
        Box::pin(async move {
            let ids = choices
                .iter()
                .map(|(title, _)| title.id.clone())
                .collect::<Vec<_>>();
            let lock = match tx {
                SqlTx::Sqlite(_) => "",
                SqlTx::Postgres(_) => " ORDER BY id COLLATE \"C\" FOR UPDATE",
            };
            let mut current = read_targets(SqlExec::Tx(tx), &ids, lock)
                .await?
                .into_iter()
                .map(|title| (title.id.clone(), title))
                .collect::<HashMap<String, TitleNamingTarget>>();
            let mut upserts = Vec::new();
            let mut clears = Vec::new();
            let mut written = HashSet::new();
            for (target, name) in choices {
                let Some(title) = current.remove(&target.id) else {
                    continue;
                };
                if title.library_id != target.library_id
                    || title.facet != target.facet
                    || (check_folder && title.folder_path != target.folder_path)
                {
                    continue;
                }
                written.insert(target.id.clone());
                if let Some(name) = name {
                    upserts.push(vec![
                        SqlArg::Text(target.id),
                        SqlArg::Text(name),
                        chosen_at.clone(),
                        SqlArg::Text(actor_id.clone()),
                    ]);
                } else {
                    clears.push(SqlArg::Text(target.id));
                }
            }
            SqlRuntime::execute_batch_insert(
                tx,
                "INSERT INTO ps_title_naming_names (title_id, name, chosen_at, chosen_by_user_id)",
                4,
                upserts,
                "ON CONFLICT (title_id) DO UPDATE SET name = excluded.name,
                   chosen_at = excluded.chosen_at, chosen_by_user_id = excluded.chosen_by_user_id",
            )
            .await?;
            if !clears.is_empty() {
                let sql = format!(
                    "DELETE FROM ps_title_naming_names WHERE title_id IN ({})",
                    sql_placeholders(clears.len())
                );
                SqlRuntime::execute(SqlExec::Tx(tx), &sql, &clears).await?;
            }
            Ok(written)
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{
        catalog_sources::tests::Harness, id_list_statements::lower_max_binds_for_tests,
    };
    use scryer_application::TitleRepository;
    use scryer_domain::MediaFacet;

    use super::super::{TitleStore, catalog_order_tests::fixture_title};

    async fn assert_persistence(harness: Harness) {
        let store = TitleStore::new(harness.datastore.clone());
        let library = scryer_domain::default_library_id_for_facet(&MediaFacet::Movie);
        let root = super::super::release_day_tests::root_for(&harness.datastore, &library).await;
        let ids = ["first".to_owned(), "second".to_owned()];
        for id in &ids {
            let mut title = fixture_title(id, "Catalog Name", Some(2024));
            title.root_folder_id = root.clone();
            store.create(title).await.unwrap();
        }
        let instant = DateTime::parse_from_rfc3339("2026-01-02T03:04:05.678901Z")
            .unwrap()
            .with_timezone(&Utc);
        let expected_time = DateTime::parse_from_rfc3339("2026-01-02T03:04:05.678Z")
            .unwrap()
            .with_timezone(&Utc);
        let choices = store
            .title_naming_targets(&ids)
            .await
            .unwrap()
            .into_iter()
            .map(|title| {
                let name = format!("Chosen {}", title.id);
                (title, Some(name))
            })
            .collect::<Vec<_>>();
        assert_eq!(
            store
                .write_title_naming_names(&choices, "operator-fixture", instant, true)
                .await
                .unwrap()
                .len(),
            2
        );
        let reopened = TitleStore::new(harness.datastore.clone());
        {
            let _limit = lower_max_binds_for_tests(1);
            let names = reopened.title_naming_names(&ids).await.unwrap();
            assert_eq!(names.get("first").map(String::as_str), Some("Chosen first"));
            assert_eq!(
                names.get("second").map(String::as_str),
                Some("Chosen second")
            );
        }

        let row = SqlRuntime::fetch_optional(
            harness.datastore.read_exec(),
            "SELECT chosen_at, chosen_by_user_id FROM ps_title_naming_names WHERE title_id = {}",
            &[SqlArg::Text(ids[0].clone())],
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(row.timestamp("chosen_at").unwrap(), expected_time);
        assert_eq!(row.text("chosen_by_user_id").unwrap(), "operator-fixture");
        if matches!(&harness.datastore, StoreDatastore::Sqlite { .. }) {
            assert_eq!(row.text("chosen_at").unwrap(), "2026-01-02T03:04:05.678Z");
        }

        reopened
            .update_metadata("first", Some("New Catalog Name".into()), None, None, None)
            .await
            .unwrap();
        assert_eq!(
            reopened.get_by_id("first").await.unwrap().unwrap().name,
            "New Catalog Name"
        );
        assert_eq!(
            reopened
                .title_naming_names(&ids)
                .await
                .unwrap()
                .get("first")
                .map(String::as_str),
            Some("Chosen first")
        );

        // A bulk choice must be derived from the folder still recorded at save.
        let mut stale = choices
            .iter()
            .find(|(title, _)| title.id == "first")
            .unwrap()
            .0
            .clone();
        stale.folder_path = Some("/library/stale".into());
        assert!(
            reopened
                .write_title_naming_names(
                    &[(stale, Some("Stale".into()))],
                    "operator-fixture",
                    instant,
                    true
                )
                .await
                .unwrap()
                .is_empty()
        );

        let first = reopened
            .title_naming_targets(&ids[..1])
            .await
            .unwrap()
            .remove(0);
        assert!(
            reopened
                .write_title_naming_names(&[(first, None)], "operator-fixture", instant, false)
                .await
                .unwrap()
                .contains("first")
        );
        assert!(
            !reopened
                .title_naming_names(&ids)
                .await
                .unwrap()
                .contains_key("first")
        );
        reopened.delete("second").await.unwrap();
        assert!(reopened.title_naming_names(&ids).await.unwrap().is_empty());
        harness.finish().await;
    }

    #[tokio::test]
    async fn title_naming_names_persist_on_sqlite() {
        assert_persistence(Harness::sqlite_with_catalog().await).await;
    }

    #[tokio::test]
    async fn title_naming_names_persist_on_postgres() {
        if let Some(harness) =
            Harness::postgres_with_catalog("title_naming_names_persist_on_postgres").await
        {
            assert_persistence(harness).await;
        }
    }
}
