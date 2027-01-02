//! Resolve confirmation targets with the actor's own permissions. Only the
//! digest and the bounded preview have to survive the wait for a decision.
use super::{Reason, Result, Run, confirm, db, refusal};
use crate::mcp::catalog::{Operation, OperationKind};
use scryer_application::{HashDomain, blake3_identity_bytes};
use scryer_domain::{AppPermission, LibraryPermission};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Default)]
pub(super) struct Impact {
    digest: Option<[u8; 32]>,
    safe_tags: bool,
    pub count: Option<i32>,
    pub names: Option<Vec<String>>,
    pub reason: Option<Reason>,
}

impl Impact {
    // Each target has a stable identity, its scope and its display name.
    pub fn targets(mut rows: Vec<(String, String, String)>) -> Self {
        rows.sort_unstable();
        let digest = blake3_identity_bytes(
            HashDomain::McpConfirmationBinding,
            serde_json::to_string(&rows).expect("string tuples serialize"),
        );
        Self {
            digest: Some(digest),
            safe_tags: false,
            count: Some(rows.len() as i32),
            names: Some(rows.into_iter().take(20).map(|(_, _, name)| name).collect()),
            reason: None,
        }
    }

    pub fn tags(
        rows: Vec<(String, String, String)>,
        risk: std::result::Result<bool, db::StoreError>,
    ) -> Self {
        let mut impact = Self::targets(rows);
        impact.safe_tags = matches!(risk, Ok(false));
        impact.reason = match risk {
            Ok(false) => None,
            Ok(true) => Some(refusal::TAGS_DESTRUCTIVE),
            Err(_) => Some(refusal::TAGS_UNVERIFIED),
        };
        impact
    }

    pub fn automatic(&self) -> bool {
        self.safe_tags
    }

    pub fn needs_confirmation_after(&self, current: &Self) -> bool {
        self.automatic() && current.reason.is_some()
    }

    pub fn binding(&self, op: &Operation, variables: Option<&Value>) -> [u8; 32] {
        match self.digest {
            None => confirm::binding(op, variables),
            Some(hash) => confirm::binding(op, Some(&json!([variables, hash]))),
        }
    }

    pub fn verify(&self, current: &Self) -> Result<()> {
        if self.digest != current.digest {
            return Err(refusal::CONFIRMATION_STALE);
        }
        Ok(())
    }

    pub fn purpose(&self, op: &Operation) -> Option<String> {
        match self.reason {
            Some(refusal::TAGS_DESTRUCTIVE) => Some(
                "Changing these tags can change what enabled lifecycle rules do, and one of the enabled rules deletes media.".into(),
            ),
            Some(refusal::TAGS_UNVERIFIED) => Some(
                "The server could not verify whether changing these tags can trigger media deletion.".into(),
            ),
            _ => op.purpose.clone(),
        }
    }
}

fn string(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|v| !v.trim().is_empty())
        .ok_or(refusal::TOOL_BLOCKED)
}

fn ids(value: &Value) -> Result<HashSet<String>> {
    let values = value.as_array().ok_or(refusal::TOOL_BLOCKED)?;
    values
        .iter()
        .map(|v| string(v).map(str::to_owned))
        .collect()
}

fn rule_libraries(input: &Value, libraries: Vec<(String, String)>) -> Result<Impact> {
    let mut requested = if input["libraryIds"].is_null() {
        HashSet::new()
    } else {
        ids(&input["libraryIds"])?
    };
    let all = requested.is_empty();
    let targets = libraries
        .into_iter()
        .filter(|(id, _)| all || requested.remove(id))
        .map(|(id, name)| (id, String::new(), name))
        .collect();
    if !requested.is_empty() {
        return Err(refusal::TOOL_BLOCKED);
    }
    Ok(Impact::targets(targets))
}

fn roots(input: &Value, library: Option<scryer_domain::Library>) -> Result<Impact> {
    let mut targets = Vec::new();
    let mut existing = HashMap::new();
    if let Some(library) = library {
        for root in library.roots {
            existing.insert(root.id.clone(), (targets.len(), root.path.clone()));
            targets.push((
                root.id,
                json!([library.id, library.name, root.is_default]).to_string(),
                root.path,
            ));
        }
        if input["roots"].is_null() && targets.is_empty() {
            targets.push((library.id, String::new(), library.name));
        }
    }
    if !input["roots"].is_null() {
        for root in input["roots"].as_array().ok_or(refusal::TOOL_BLOCKED)? {
            let path = string(&root["path"])?;
            if root["id"].is_null() {
                targets.push((String::new(), "new".into(), path.into()));
            } else {
                let (index, current) = existing
                    .remove(string(&root["id"])?)
                    .ok_or(refusal::TOOL_BLOCKED)?;
                let next = scryer_domain::trim_library_root_path(path);
                if next != current {
                    let row = &mut targets[index];
                    // Sorts changed roots into the bounded preview.
                    row.0.insert(0, '\0');
                    row.2 = format!("{current} -> {next}");
                }
            }
        }
        if !existing.is_empty() {
            return Err(refusal::TOOL_BLOCKED);
        }
    }
    if targets.is_empty() {
        return Err(refusal::TOOL_BLOCKED);
    }
    Ok(Impact::targets(targets))
}

impl Run {
    pub(super) async fn impact(
        &self,
        op: Option<&Operation>,
        variables: Option<&Value>,
    ) -> Result<Impact> {
        let Some(op) = op.filter(|op| op.kind == OperationKind::Mutation) else {
            return Ok(Impact::default());
        };
        let input = variables
            .and_then(|v| v.get("input"))
            .unwrap_or(&Value::Null);
        let actor = self.panel.caller.user();
        let app = &self.panel.auth.app;
        let store = &self.agent.store;
        let blocked = |_| refusal::TOOL_BLOCKED;
        match op.name.as_str() {
            "ScanLibrary" | "UpdateLibrary" => {
                let library = app
                    .library_for_management(actor, string(&input["libraryId"])?)
                    .await
                    .map_err(blocked)?;
                if op.name == "ScanLibrary" {
                    if library.roots.is_empty() {
                        return Err(refusal::TOOL_BLOCKED);
                    }
                    return roots(&Value::Null, Some(library));
                }
                roots(input, Some(library))
            }
            "CreateLibrary" => roots(input, None),
            "CreateLifecycleRule" | "CreateRequestRuleSet" => {
                let permission = if op.name == "CreateLifecycleRule" {
                    AppPermission::ManageSystemSettings
                } else {
                    AppPermission::ManageCatalogSettings
                };
                app.require_app_permission(actor, permission)
                    .await
                    .map_err(blocked)?;
                rule_libraries(
                    input,
                    store
                        .library_targets()
                        .await
                        .map_err(|_| refusal::TOOL_BLOCKED)?,
                )
            }
            "ApproveMediaRequest" | "DismissMediaRequest" => {
                let id = if op.name == "ApproveMediaRequest" {
                    &input["requestId"]
                } else {
                    variables.map_or(&Value::Null, |v| &v["requestId"])
                };
                let allowed = app
                    .authorized_library_ids(actor, None, LibraryPermission::ManageTitles)
                    .await
                    .map_err(blocked)?;
                let row = store
                    .request_target(string(id)?)
                    .await
                    .map_err(|_| refusal::TOOL_BLOCKED)?
                    .filter(|(_, library, _)| allowed.contains(library))
                    .ok_or(refusal::MISSING)?;
                Ok(Impact::targets(vec![row]))
            }
            "ExcludeLifecycleSubject" => {
                app.require_app_permission(actor, AppPermission::ManageSystemSettings)
                    .await
                    .map_err(blocked)?;
                let title_id = string(&input["titleId"])?;
                let (_, library, mut name) = store
                    .title_targets(&[title_id.to_owned()])
                    .await
                    .map_err(|_| refusal::TOOL_BLOCKED)?
                    .pop()
                    .ok_or(refusal::MISSING)?;
                let kind = match &input["subjectKind"] {
                    Value::Null => "TITLE",
                    kind => string(kind)?,
                };
                let subject = match (&input["subjectId"], kind) {
                    (Value::Null, "TITLE") => title_id,
                    (subject, _) => string(subject)?,
                };
                let label = match kind {
                    "TITLE" if subject == title_id => None,
                    "SEASON" => Some(store.season_label(title_id, subject).await),
                    "EPISODE" => Some(store.episode_label(title_id, subject).await),
                    _ => return Err(refusal::MISSING),
                };
                if let Some(label) = label {
                    let label = label
                        .map_err(|_| refusal::TOOL_BLOCKED)?
                        .ok_or(refusal::MISSING)?;
                    name = format!("{name} · {label}");
                }
                let scope = json!([library, title_id, kind]).to_string();
                Ok(Impact::targets(vec![(subject.to_owned(), scope, name)]))
            }
            "UpdateTitleTags" => {
                let ids: Vec<_> = ids(&input["titleIds"])?.into_iter().collect();
                let allowed: HashSet<_> = app
                    .authorized_library_ids(actor, None, LibraryPermission::ManageTitles)
                    .await
                    .map_err(blocked)?
                    .into_iter()
                    .collect();
                let rows = store
                    .title_targets(&ids)
                    .await
                    .map_err(|_| refusal::TOOL_BLOCKED)?;
                if rows.len() != ids.len()
                    || rows
                        .iter()
                        .any(|(_, library, _)| !allowed.contains(library))
                {
                    return Err(refusal::TOOL_BLOCKED);
                }
                Ok(Impact::tags(rows, store.destructive_tag_rules().await))
            }
            _ => Ok(Impact::default()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_scope_resolves_names_and_detects_library_changes() {
        let libraries = vec![("a".into(), "First".into()), ("b".into(), "Second".into())];
        let all = rule_libraries(&json!({}), libraries.clone()).unwrap();
        let subset = rule_libraries(&json!({"libraryIds":["b","b"]}), libraries.clone()).unwrap();
        assert_eq!(subset.count, Some(1));
        assert_eq!(subset.names.unwrap(), ["Second"]);
        assert!(matches!(
            rule_libraries(&json!({"libraryIds":["missing"]}), libraries),
            Err(refusal::TOOL_BLOCKED)
        ));
        let current = rule_libraries(&json!({}), vec![("a".into(), "First".into())]).unwrap();
        assert_eq!(all.verify(&current), Err(refusal::CONFIRMATION_STALE));
    }

    #[test]
    fn stored_roots_cannot_be_omitted_or_replaced_under_the_same_path() {
        let mut library = scryer_domain::Library {
            id: "library".into(),
            name: "Fixture".into(),
            slug: "fixture".into(),
            facet: scryer_domain::MediaFacet::Movie,
            is_default: true,
            created_at: Default::default(),
            updated_at: Default::default(),
            roots: vec![scryer_domain::LibraryRoot {
                id: "root".into(),
                library_id: "library".into(),
                path: "/fixture".into(),
                is_default: true,
                created_at: Default::default(),
                updated_at: Default::default(),
            }],
        };
        assert!(matches!(
            roots(&json!({"roots":[]}), Some(library.clone())),
            Err(refusal::TOOL_BLOCKED)
        ));
        let moved = json!({"roots":[{"id":"root","path":"/moved/"}]});
        let moved = roots(&moved, Some(library.clone())).unwrap();
        assert_eq!(moved.names.unwrap(), ["/fixture -> /moved"]);
        let edit = json!({"roots":[{"id":"root","path":"/fixture"},{"path":"/added"}]});
        let extended = roots(&edit, Some(library.clone())).unwrap();
        assert_eq!(extended.count, Some(2));
        let scan = roots(&json!({}), Some(library.clone())).unwrap();
        library.roots[0].id = "other".into();
        let current = roots(&json!({}), Some(library)).unwrap();
        assert_eq!(scan.names, current.names);
        assert_eq!(scan.verify(&current), Err(refusal::CONFIRMATION_STALE));
    }
}
