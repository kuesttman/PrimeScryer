//! Both stores have a text column for the action. Keep writing legacy
//! labels for unconditional actions. Conditional actions carry their own
//! requirements so a later profile edit never changes an existing grab.
use scryer_application::{AppError, AppResult, SeedGoalMetAction, SeedRequirements};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConditionalAction {
    action: SeedGoalMetAction,
    requirements: SeedRequirements,
}

pub fn encode(action: SeedGoalMetAction, requirements: SeedRequirements) -> AppResult<String> {
    if requirements == SeedRequirements::default() {
        return Ok(action.as_str().to_owned());
    }
    serde_json::to_string(&ConditionalAction {
        action,
        requirements,
    })
    .map_err(|err| AppError::Repository(format!("cannot encode seeding policy: {err}")))
}

pub fn decode(raw: &str) -> AppResult<(SeedGoalMetAction, SeedRequirements)> {
    if let Some(action) = SeedGoalMetAction::parse(raw) {
        return Ok((action, SeedRequirements::default()));
    }
    // Unknown policy must hold the torrent, never default to removal.
    let policy: ConditionalAction = serde_json::from_str(raw)
        .map_err(|err| AppError::Repository(format!("invalid seeding policy: {err}")))?;
    Ok((policy.action, policy.requirements))
}
