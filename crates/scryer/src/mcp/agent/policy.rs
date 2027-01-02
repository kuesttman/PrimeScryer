use super::{Reason, Result, Run, impact::Impact, prompt, refusal, stored};
use crate::mcp::{
    catalog::{CATALOG, Operation, OperationKind, Resolution},
    server::RaiseOnDrop,
    tools,
};
use rmcp::model::CallToolResult;
use scryer_agent::{Call, Tool, ToolResult};
use serde_json::{Value, json};
use std::sync::{Arc, LazyLock, atomic::AtomicBool};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Class {
    Read,
    Reversible,
    Confirm,
    Blocked,
}

/// Match actual roots, including those behind aliases and fragment spreads.
/// A new mutation never inherits automatic execution from its GraphQL name.
pub(super) fn class(op: &Operation) -> Class {
    if op.root_fields.iter().any(|root| match root.as_str() {
        "downloadClientConfigs" => op.name != "DownloadClientStatus",
        "indexers" => !matches!(op.name.as_str(), "IndexerStatus" | "Indexers"),
        _ => false,
    }) || op.root_fields.is_empty()
        || op.root_fields.iter().any(|root| forbidden(root))
    {
        return Class::Blocked;
    }
    match op.kind {
        OperationKind::Query
            if op.root_fields.iter().all(|root| {
                matches!(
                    root.as_str(),
                    "applicationUpgradeStatus"
                        | "delayProfiles"
                        | "downloadClientCategories"
                        | "downloadClientConfigs"
                        | "downloadClientProviderTypes"
                        | "downloadClientRouting"
                        | "downloadQueuePage"
                        | "fileOperations"
                        | "importHistory"
                        | "indexerProviderTypes"
                        | "indexerRouting"
                        | "indexers"
                        | "jobRuns"
                        | "latestJobRuns"
                        | "libraries"
                        | "libraryAddedQualityProfiles"
                        | "libraryScanSession"
                        | "lifecycleActionRuns"
                        | "lifecycleCandidates"
                        | "lifecycleEvaluationRuns"
                        | "lifecycleExclusions"
                        | "lifecycleInstanceGates"
                        | "lifecycleRuleSet"
                        | "lifecycleRuleSets"
                        | "mediaRequests"
                        | "mediaSettings"
                        | "missingOfferIndex"
                        | "notificationProviderTypes"
                        | "notificationEventTypes"
                        | "pendingReleases"
                        | "qualityProfileSettings"
                        | "requestRuleDecision"
                        | "requestRuleDecisions"
                        | "requestRuleSet"
                        | "requestRuleSets"
                        | "ruleLibraries"
                        | "ruleSet"
                        | "ruleSets"
                        | "seedingProfiles"
                        | "setupStatus"
                        | "systemHealth"
                        | "title"
                        | "titleAcquisitionDiagnostics"
                        | "titleHistory"
                        | "titleTagDefinitions"
                        | "titles"
                        | "titlesByExternalIds"
                )
            }) =>
        {
            Class::Read
        }
        OperationKind::Mutation => mutation_class(op).unwrap_or(Class::Blocked),
        _ => Class::Confirm,
    }
}

// Require both the reviewed document name and its single actual root. Keep
// unsupported bulk operations explicit so catalog changes need a decision.
pub(super) fn mutation_class(op: &Operation) -> Option<Class> {
    let [root] = op.root_fields.as_slice() else {
        return None;
    };
    Some(match (op.name.as_str(), root.as_str()) {
        ("UpdateTitleTags", "updateTitleTags") => Class::Reversible,
        ("AddTitle", "addTitle") => Class::Confirm,
        ("ApproveMediaRequest", "approveMediaRequest") => Class::Confirm,
        ("CompleteSetup", "completeSetup") => Class::Blocked,
        ("CreateDownloadClient", "createDownloadClientConfig") => Class::Blocked,
        ("CreateIndexer", "createIndexerConfig") => Class::Blocked,
        ("CreateLibrary", "createLibrary") => Class::Confirm,
        ("CreateLifecycleRule", "createLifecycleRuleSet") => Class::Confirm,
        ("CreateNotificationChannel", "createNotificationChannel") => Class::Blocked,
        ("CreateNotificationSubscription", "createNotificationSubscription") => Class::Blocked,
        ("CreateRequestRuleSet", "createRequestRuleSet") => Class::Confirm,
        ("CreateRuleSet", "createRuleSet") => Class::Blocked,
        ("CreateTitleTagDefinition", "createTitleTagDefinition") => Class::Confirm,
        ("DismissMediaRequest", "dismissMediaRequest") => Class::Confirm,
        ("ExcludeLifecycleSubject", "excludeLifecycleSubject") => Class::Confirm,
        ("ExternalImportPreviewRoots", "previewExternalImport") => Class::Blocked,
        ("ExternalImportPreviewSources", "previewExternalImport") => Class::Blocked,
        ("ExternalImportPreviewStatus", "previewExternalImport") => Class::Blocked,
        ("ExternalImportSourceStatus", "externalImportSourceStatus") => Class::Blocked,
        ("FinalizeExternalImport", "finalizeExternalImport") => Class::Blocked,
        ("PreviewImportedLifecycleRule", "previewLifecycleRule") => Class::Blocked,
        ("PreviewLifecycleRule", "previewLifecycleRule") => Class::Blocked,
        ("PreviewLifecycleRuleFacts", "previewLifecycleRule") => Class::Blocked,
        ("PreviewRequestRule", "previewRequestRule") => Class::Confirm,
        ("ReorderDownloadClients", "reorderDownloadClientConfigs") => Class::Blocked,
        ("RetryExternalImportSources", "retryExternalImportSources") => Class::Blocked,
        ("RunLifecycleEvaluationNow", "runLifecycleEvaluationNow") => Class::Blocked,
        ("SaveQualityProfileSettings", "saveQualityProfileSettings") => Class::Blocked,
        ("ScanLibrary", "scanLibrary") => Class::Confirm,
        ("SetImportedLifecycleRuleDryRun", "setLifecycleRuleState") => Class::Blocked,
        ("SetIndexerDownloadClientMapping", "setIndexerDownloadClientMapping") => Class::Blocked,
        ("SetLibraryRules", "setLibraryRules") => Class::Blocked,
        ("SetLifecycleRuleState", "setLifecycleRuleState") => Class::Blocked,
        ("SetRequestRuleEnabled", "setRequestRuleEnabled") => Class::Blocked,
        ("SkipExternalImportSource", "skipExternalImportSource") => Class::Blocked,
        ("StartArrSourceWarmup", "startExternalImportArrSourceWarmup") => Class::Blocked,
        ("StartExternalImportSources", "startExternalImportSources") => Class::Blocked,
        ("StartExternalRuleImport", "startExternalRuleImport") => Class::Blocked,
        ("StartMaintainerrRuleImport", "startExternalRuleImport") => Class::Blocked,
        ("StartProwlarrWarmup", "startExternalImportProwlarrWarmup") => Class::Blocked,
        ("TestDownloadClientConnection", "testDownloadClientConnection") => Class::Blocked,
        ("TestIndexerConnection", "testIndexerConnection") => Class::Blocked,
        ("TestRuleSet", "testRuleSet") => Class::Confirm,
        ("TestRuleSetScore", "testRuleSet") => Class::Confirm,
        ("ToggleRuleSet", "toggleRuleSet") => Class::Blocked,
        ("TranslateArrCustomFormats", "translateArrCustomFormats") => Class::Blocked,
        ("TranslateArrCustomFormatsReview", "translateArrCustomFormats") => Class::Blocked,
        ("UpdateDownloadClient", "updateDownloadClientConfig") => Class::Blocked,
        ("UpdateDownloadClientRouting", "updateDownloadClientRouting") => Class::Blocked,
        ("UpdateIndexer", "updateIndexerConfig") => Class::Blocked,
        ("UpdateIndexerRouting", "updateIndexerRouting") => Class::Blocked,
        ("UpdateLibrary", "updateLibrary") => Class::Confirm,
        ("UpdateLifecycleRuleMetadata", "updateLifecycleRuleMetadata") => Class::Blocked,
        ("UpdateLifecycleRuleSource", "updateLifecycleRuleSource") => Class::Blocked,
        ("UpdateMediaSettings", "updateMediaSettings") => Class::Blocked,
        ("UpdateRequestRuleMetadata", "updateRequestRuleMetadata") => Class::Blocked,
        ("UpdateRequestRuleSource", "updateRequestRuleSource") => Class::Blocked,
        ("UpdateRuleSet", "updateRuleSet") => Class::Blocked,
        ("UpsertDelayProfile", "upsertDelayProfile") => Class::Blocked,
        ("ValidateArrConnection", "validateExternalImportConnection") => Class::Blocked,
        ("ValidateLifecycleRule", "validateLifecycleRule") => Class::Confirm,
        ("ValidateRequestRule", "validateRequestRule") => Class::Confirm,
        ("ValidateRuleSet", "validateRuleSet") => Class::Confirm,
        _ => return None,
    })
}

fn forbidden(root: &str) -> bool {
    let lower = root.to_ascii_lowercase();
    matches!(
        root,
        "me" | "browsePath"
            | "proxyConfigs"
            | "pluginConfigFields"
            | "completeSetup"
            | "testIndexerConnection"
            | "testDownloadClientConnection"
            | "createNotificationChannel"
            | "startExternalRuleImport"
            | "externalRuleImportStatus"
            | "indexerErrors"
    ) || [
        "agent",
        "user",
        "account",
        "permission",
        "password",
        "credential",
        "secret",
        "security",
        "token",
        "apikey",
        "auth",
        "sessionkey",
        "externalimport",
        "createdownloadclientconfig",
        "updatedownloadclientconfig",
        "deletedownloadclientconfig",
        "indexerconfig",
        "acquisitionsource",
        "notificationchannel",
        "proxyconfig",
        "connection",
        "providerconfig",
        "pluginconfig",
        "settingsvalue",
        "passkey",
        "mfa",
        "totp",
        "webhook",
        "backup",
        "restore",
    ]
    .iter()
    .any(|part| lower.contains(part))
}

fn exposed(name: &str) -> bool {
    matches!(
        name,
        "list_operations"
            | "describe_operation"
            | "run_query"
            | "run_mutation"
            | "read_diagnostics_section"
            | "search_service_logs"
    )
}

// Restrict both the advertised schema and direct calls. In particular the
// full diagnostics bundle also contains users, auth and environment settings.
fn diagnostic_section(name: &str) -> bool {
    matches!(
        name,
        "quality_profiles"
            | "libraries"
            | "rule_sets"
            | "delay_profiles"
            | "seeding_profiles"
            | "health_checks"
            | "job_runs"
            | "titles"
            | "download_queue"
            | "release_decisions"
            | "transcode_workers"
            | "build"
            | "installation"
            | "os"
            | "time_and_locale"
            | "metrics"
    )
}

pub(super) static TOOLS: LazyLock<Vec<Tool>> = LazyLock::new(|| {
    tools::TOOLS
        .iter()
        .filter(|e| exposed(&e.tool.name))
        .map(|entry| {
            let tool = &entry.tool;
            let mut schema = Value::Object((*tool.input_schema).clone());
            if tool.name == "read_diagnostics_section"
                && let Some(names) = schema["properties"]["section"]["enum"].as_array_mut()
            {
                names.retain(|name| name.as_str().is_some_and(diagnostic_section));
            }
            let description = if tool.name == "run_mutation" {
                schema["properties"]
                    .as_object_mut()
                    .unwrap()
                    .remove("confirm_token");
                prompt::MUTATE
            } else {
                tool.description.as_deref().unwrap_or_default()
            };
            Tool {
                name: tool.name.to_string(),
                description: description.to_owned(),
                schema,
            }
        })
        .collect()
});

fn sensitive(name: &str) -> bool {
    let key = name.to_ascii_lowercase().replace(['_', '-'], "");
    matches!(
        key.as_str(),
        "key" | "auth" | "users" | "user" | "filechmod" | "folderchmod" | "chowngroup"
    ) || key.ends_with("userid")
        || [
            "permission",
            "username",
            "apikey",
            "token",
            "password",
            "passphrase",
            "secret",
            "credential",
            "authorization",
            "cookie",
            "privatekey",
            "accesskey",
            "bearer",
            "authheader",
            "headers",
            "webhook",
            "sessionid",
        ]
        .iter()
        .any(|p| key.contains(p))
}

fn contains_secret(value: &Value) -> bool {
    match value {
        Value::Object(map) => map
            .iter()
            .any(|(key, v)| sensitive(key) || contains_secret(v)),
        Value::Array(items) => items.iter().any(contains_secret),
        _ => false,
    }
}

// Suppress opaque blobs, source URLs and third-party error text. The diagnostics
// tools additionally apply their own credential harvest and log sanitizer.
pub(super) fn clean(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|name, _| {
                let lower = name.to_ascii_lowercase();
                !sensitive(name)
                    && !lower.ends_with("url")
                    && !lower.ends_with("json")
                    && !lower.contains("error")
                    && !matches!(
                        lower.as_str(),
                        "config"
                            | "message"
                            | "outcomefacts"
                            | "summarytext"
                            | "permissions"
                            | "username"
                            | "apppermissions"
                    )
            });
            for item in fields.values_mut() {
                clean(item)
            }
        }
        Value::Array(items) => items.iter_mut().for_each(clean),
        _ => {}
    }
}

fn sanitize_text(value: &mut Value, sanitizer: &scryer_application::diagnostics::Sanitizer) {
    match value {
        Value::String(text) => *text = sanitizer.text(text),
        Value::Array(items) => items.iter_mut().for_each(|v| sanitize_text(v, sanitizer)),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|v| sanitize_text(v, sanitizer)),
        _ => {}
    }
}

pub(super) struct Plan {
    entry: &'static tools::ToolEntry,
    args: tools::Arguments,
    operation: Option<&'static Operation>,
    variables: Option<Value>,
    pub(super) class: Class,
    pub(super) impact: Impact,
}

impl Plan {
    pub(super) async fn approve(
        &self,
        registry: &super::Registry,
        user: &str,
        id: &str,
        feed: &super::Feed,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<bool> {
        match self.class {
            Class::Read => Ok(true),
            Class::Reversible if self.impact.automatic() => Ok(true),
            Class::Reversible if self.impact.reason.is_none() => Err(refusal::TOOL_BLOCKED),
            Class::Blocked => Err(refusal::TOOL_BLOCKED),
            Class::Confirm | Class::Reversible => {
                registry
                    .ask(
                        user,
                        id,
                        feed,
                        cancel,
                        (
                            self.operation.ok_or(refusal::TOOL_INVALID)?,
                            self.variables.as_ref(),
                        ),
                        &self.impact,
                    )
                    .await
            }
        }
    }
}

pub(super) fn plan(call: &Call) -> Result<Plan> {
    if !exposed(&call.name) {
        return Err(refusal::TOOL_BLOCKED);
    }
    let entry = tools::find(&call.name).ok_or(refusal::TOOL_BLOCKED)?;
    let args = call.input.as_object().ok_or(refusal::TOOL_INVALID)?;
    if contains_secret(&call.input) || call.input.to_string().len() > tools::RESULT_MAX_BYTES {
        return Err(refusal::TOOL_BLOCKED);
    }
    let arguments = tools::Arguments::new(Some(args.clone()), entry.accepts)
        .map_err(|_| refusal::TOOL_INVALID)?;
    if call.name == "read_diagnostics_section"
        && !arguments
            .str("section", 100)
            .map_err(|_| refusal::TOOL_INVALID)?
            .is_some_and(diagnostic_section)
    {
        return Err(refusal::TOOL_BLOCKED);
    }
    let mut class = Class::Read;
    let mut operation = None;
    let variables = args.get("variables").filter(|v| !v.is_null()).cloned();
    if variables.as_ref().is_some_and(|v| !v.is_object()) {
        return Err(refusal::TOOL_INVALID);
    }
    if matches!(
        call.name.as_str(),
        "describe_operation" | "run_query" | "run_mutation"
    ) {
        let name = arguments
            .required_str("name", 100)
            .map_err(|_| refusal::TOOL_INVALID)?;
        let skill = arguments
            .str("skill", 100)
            .map_err(|_| refusal::TOOL_INVALID)?;
        let Resolution::Found(op) = CATALOG.resolve(name, skill) else {
            return Err(refusal::TOOL_BLOCKED);
        };
        let gate = self::class(op);
        if gate == Class::Blocked {
            return Err(refusal::TOOL_BLOCKED);
        }
        if call.name != "describe_operation" {
            if op.kind.tool() != call.name {
                return Err(refusal::TOOL_INVALID);
            }
            let input = variables.as_ref().and_then(|v| v.get("input"));
            if (op.name == "UpdateLibrary" && input.and_then(|v| v.get("removedRootIds")).is_some())
                || (op.name == "ScanLibrary"
                    && input
                        .and_then(|v| v.get("importWarmupSessionId"))
                        .is_some_and(|v| !v.is_null()))
            {
                return Err(refusal::TOOL_BLOCKED);
            }
            class = gate;
            operation = Some(op);
        }
    }
    Ok(Plan {
        entry,
        args: arguments,
        operation,
        variables,
        class,
        impact: Impact::default(),
    })
}

pub(super) fn filtered(call: &Call, result: CallToolResult) -> Result<ToolResult> {
    let failed = result.is_error.unwrap_or(false);
    let text = &result
        .content
        .first()
        .and_then(|b| b.as_text())
        .ok_or(refusal::TOOL_INVALID)?
        .text;
    if text.len() > tools::RESULT_MAX_BYTES {
        return Err(refusal::TOOL_INVALID);
    }
    let mut value: Value = serde_json::from_str(text).map_err(|_| refusal::TOOL_INVALID)?;
    if failed {
        let err = &value["errors"][0];
        value = json!({"code":err["code"],"reason":err["reason"],"applied":err["applied"]});
    } else if call.name == "list_operations" {
        if let Some(groups) = value.as_object_mut() {
            groups.retain(|skill,rows|{
                let Some(rows)=rows.as_array_mut() else{return false};
                rows.retain(|row|matches!(CATALOG.resolve(row[0].as_str().unwrap_or_default(),Some(skill)),Resolution::Found(op) if class(op)!=Class::Blocked));
                !rows.is_empty()
            });
        }
    } else {
        clean(&mut value);
        if matches!(call.name.as_str(), "run_query" | "run_mutation") {
            sanitize_text(
                &mut value,
                &scryer_application::diagnostics::Sanitizer::patterns_only(),
            );
        }
        if call.name == "describe_operation"
            && let Resolution::Found(op) = CATALOG.resolve(
                call.input["name"].as_str().unwrap_or_default(),
                call.input["skill"].as_str(),
            )
        {
            value["confirm"] = json!(matches!(class(op), Class::Confirm | Class::Reversible));
        }
    }
    Ok(ToolResult {
        id: call.id.clone(),
        content: value.to_string(),
        is_error: failed,
    })
}

pub(super) fn denied(call: &Call, reason: Reason) -> ToolResult {
    ToolResult {
        id: call.id.clone(),
        content: json!({"reason":reason}).to_string(),
        is_error: true,
    }
}

impl Run {
    pub(super) async fn invoke(
        &self,
        call: &Call,
        engines: &mut super::execution::Engines,
    ) -> Result<ToolResult> {
        self.live().await?;
        let mut plan = match plan(call) {
            Ok(p) => p,
            Err(e) => return Ok(denied(call, e)),
        };
        let op = plan.operation;
        let name = op.map_or(call.name.as_str(), |o| o.name.as_str());
        let context = tools::ToolContext {
            caller: self.panel.caller.clone(),
            auth: self.panel.auth.clone(),
            diagnostics: self.agent.host.get().cloned().ok_or(refusal::UNAVAILABLE)?,
            cancelled: Arc::new(AtomicBool::new(false)),
            result_max_bytes: tools::RESULT_MAX_BYTES,
            confirmations: Default::default(),
        };
        if let Some(error) = tools::charge_call(&context, plan.entry, &plan.args) {
            return filtered(call, error);
        }
        plan.impact = match self.impact(op, plan.variables.as_ref()).await {
            Ok(impact) => impact,
            Err(reason) => return Ok(denied(call, reason)),
        };
        loop {
            if !plan
                .approve(
                    &self.agent.registry,
                    self.user(),
                    &self.id,
                    &self.feed,
                    &self.cancel,
                )
                .await?
            {
                return Ok(denied(call, refusal::DENIED));
            }
            self.live().await?;
            if plan.impact.count.is_none() {
                break;
            }
            let current = self
                .impact(op, plan.variables.as_ref())
                .await
                .map_err(|_| refusal::CONFIRMATION_STALE)?;
            plan.impact.verify(&current)?;
            // A newly enabled rule can turn an automatic call into a prompt.
            // After that decision the targets are checked once more.
            if !plan.impact.needs_confirmation_after(&current) {
                break;
            }
            plan.impact = current;
        }
        let store = &self.agent.store;
        let action = store
            .begin_action(self.user(), &self.id, name)
            .await
            .map_err(stored)?;
        engines.before_dispatch();
        let mut event = self.event("TOOL_STARTED");
        event.operation = Some(name.to_owned());
        self.emit(event);
        let _flag = RaiseOnDrop(context.cancelled.clone());
        let exec = async {
            let result = if let Some(op) = op {
                tools::run_operation::execute_operation(&context, op, plan.variables).await
            } else {
                (plan.entry.run)(context, plan.args)
                    .await
                    .map_err(|_| refusal::TOOL_INVALID)?
            };
            filtered(call, result)
        };
        let result = tokio::select! {
            biased;
            ()=self.cancel.cancelled()=>Err(refusal::STOPPED),
            result=exec=>Ok(result.unwrap_or_else(|reason|denied(call,reason))),
        };
        let state = match &result {
            Err(_) => "INTERRUPTED",
            Ok(r) if r.is_error => "FAILED",
            Ok(_) => "COMPLETED",
        };
        store
            .end_action(self.user(), &self.id, &action, state)
            .await
            .map_err(stored)?;
        let mut event = self.event("TOOL_FINISHED");
        event.operation = Some(name.to_owned());
        event.state = Some(state.into());
        self.emit(event);
        result
    }
}
