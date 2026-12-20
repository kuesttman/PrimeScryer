//! What this build trusts and offers from the upstream Scryer project.
//!
//! A distribution of Scryer built from a fork ships its own binary. Offering,
//! downloading or applying an upstream Scryer release would replace that
//! binary with one the distribution did not build, so the build decides
//! whether the upstream update channel is used at all. The decision is a
//! constant of the build ([`DistributionPolicy::BUILD`]), not an operator
//! setting and not a probe.
//!
//! The upstream plugin catalog is a separate decision: its plugins and rule
//! packs run inside the host and never replace the binary, so a distribution
//! may keep it while it drops the update channel. Plugins already installed
//! keep loading either way, and signature verification of anything that is
//! fetched never changes with the policy.

/// Which upstream channels this build uses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DistributionPolicy {
    /// Whether the upstream Scryer update notice is offered and an in-app
    /// upgrade to an upstream release may start.
    pub upstream_updates: bool,
    /// Whether the upstream central plugin catalog, and the community
    /// catalogs it lists, are fetched and offered.
    pub upstream_plugin_catalog: bool,
}

impl DistributionPolicy {
    /// The upstream Scryer build: every upstream channel is used.
    pub const UPSTREAM: Self = Self {
        upstream_updates: true,
        upstream_plugin_catalog: true,
    };

    /// The PrimeScryer fork: it ships its own binary, so the upstream update
    /// channel is off. The upstream plugin catalog stays on.
    pub const FORK: Self = Self {
        upstream_updates: false,
        upstream_plugin_catalog: true,
    };

    /// The policy this build ships with.
    pub const BUILD: Self = Self::FORK;

    /// The reason the upstream update channel is off, or `None` when it is on.
    pub const fn upstream_updates_disabled_reason(self) -> Option<&'static str> {
        if self.upstream_updates {
            None
        } else {
            Some(refusal::UPSTREAM_UPDATES_DISABLED)
        }
    }

    /// The reason the upstream plugin catalog is off, or `None` when it is on.
    pub const fn upstream_plugin_catalog_disabled_reason(self) -> Option<&'static str> {
        if self.upstream_plugin_catalog {
            None
        } else {
            Some(refusal::UPSTREAM_PLUGIN_CATALOG_DISABLED)
        }
    }
}

impl Default for DistributionPolicy {
    fn default() -> Self {
        Self::BUILD
    }
}

/// Stable names for what a distribution switched off.
///
/// Each one travels beside the English sentence as `extensions.reason` on a
/// `VALIDATION_ERROR`, and in the `distributionReason` field of the status it
/// explains. A name states the condition, never the wording, and is API once
/// released.
pub mod refusal {
    /// This distribution does not offer or apply upstream Scryer releases.
    pub const UPSTREAM_UPDATES_DISABLED: &str = "DISTRIBUTION_UPSTREAM_UPDATES_DISABLED";
    /// This distribution does not use the upstream plugin catalog.
    pub const UPSTREAM_PLUGIN_CATALOG_DISABLED: &str =
        "DISTRIBUTION_UPSTREAM_PLUGIN_CATALOG_DISABLED";

    /// Every distribution reason.
    pub const ALL: &[&str] = &[UPSTREAM_UPDATES_DISABLED, UPSTREAM_PLUGIN_CATALOG_DISABLED];
}

impl crate::AppUseCase {
    /// The distribution policy this application runs under.
    pub fn distribution_policy(&self) -> DistributionPolicy {
        self.runtime
            .jobs
            .distribution
            .read()
            .map(|policy| *policy)
            .unwrap_or(DistributionPolicy::BUILD)
    }

    /// Replace the distribution policy.
    ///
    /// The shipped binary never calls this: it runs under
    /// [`DistributionPolicy::BUILD`]. Tests use it to exercise both sides of
    /// each upstream channel.
    pub fn set_distribution_policy(&self, policy: DistributionPolicy) {
        if let Ok(mut current) = self.runtime.jobs.distribution.write() {
            *current = policy;
        }
    }

    /// Refuse when the upstream update channel is off.
    pub fn ensure_upstream_updates_enabled(&self) -> crate::AppResult<()> {
        match self
            .distribution_policy()
            .upstream_updates_disabled_reason()
        {
            None => Ok(()),
            Some(reason) => Err(crate::AppError::validation_refused(
                reason,
                "this distribution does not offer upstream Scryer updates".to_string(),
            )),
        }
    }

    /// Refuse when the upstream plugin catalog is off.
    pub fn ensure_upstream_plugin_catalog_enabled(&self) -> crate::AppResult<()> {
        match self
            .distribution_policy()
            .upstream_plugin_catalog_disabled_reason()
        {
            None => Ok(()),
            Some(reason) => Err(crate::AppError::validation_refused(
                reason,
                "this distribution does not use the upstream plugin catalog".to_string(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fork_build_turns_off_upstream_updates_and_keeps_the_plugin_catalog() {
        assert_eq!(DistributionPolicy::BUILD, DistributionPolicy::FORK);
        assert_eq!(DistributionPolicy::default(), DistributionPolicy::FORK);
        const { assert!(!DistributionPolicy::BUILD.upstream_updates) };
        const { assert!(DistributionPolicy::BUILD.upstream_plugin_catalog) };
        assert_eq!(
            DistributionPolicy::BUILD.upstream_updates_disabled_reason(),
            Some(refusal::UPSTREAM_UPDATES_DISABLED)
        );
        assert_eq!(
            DistributionPolicy::BUILD.upstream_plugin_catalog_disabled_reason(),
            None
        );
    }

    #[test]
    fn the_upstream_policy_reports_no_reason() {
        assert_eq!(
            DistributionPolicy::UPSTREAM.upstream_updates_disabled_reason(),
            None
        );
        assert_eq!(
            DistributionPolicy::UPSTREAM.upstream_plugin_catalog_disabled_reason(),
            None
        );
    }

    #[test]
    fn every_reason_is_distinct_screaming_snake_and_area_prefixed() {
        let distinct = refusal::ALL
            .iter()
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(distinct.len(), refusal::ALL.len());
        for code in refusal::ALL {
            assert!(code.starts_with("DISTRIBUTION_"), "{code}");
            assert!(
                code.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
                "{code}"
            );
            assert!(!code.ends_with('_') && !code.contains("__"), "{code}");
        }
    }
}
