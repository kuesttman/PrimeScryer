//! The temporary Windows upgrade helper.
//!
//! The helper logic lives in the shared `application-updater` crate; this
//! binding supplies Scryer's product identity and its per-user startup
//! registration, which an MSI major upgrade can drop and the helper restores.

use std::ffi::OsStr;
use std::path::Path;

use application_updater::helper::TrayStartup;
use scryer_application::application_upgrade::SCRYER_PRODUCT;
use scryer_application::distribution::DistributionPolicy;

/// The first argument that starts the upgrade helper.
const UPGRADE_HELPER_ARG: &str = "--upgrade-helper";

/// Why a build without upstream updates refuses the helper. The plan is
/// never read.
const UPGRADE_HELPER_REFUSED: &str = "This distribution does not apply official Scryer releases. The upgrade helper did not read the plan or change anything.";

/// Scryer's per-user "start at login" registration.
struct ScryerTrayStartup;

impl TrayStartup for ScryerTrayStartup {
    fn startup_enabled(&self) -> Result<bool, String> {
        #[cfg(windows)]
        {
            crate::windows_startup::startup_enabled()
        }
        #[cfg(not(windows))]
        {
            Ok(false)
        }
    }

    fn register_startup(&self, tray_path: &Path) -> Result<(), String> {
        #[cfg(windows)]
        {
            crate::windows_startup::register_startup(tray_path)
        }
        #[cfg(not(windows))]
        {
            let _ = tray_path;
            Ok(())
        }
    }
}

/// Refuse the upgrade helper mode before its plan is read or validated when
/// this build does not take official releases. Other arguments pass.
fn refuse_upstream_helper(
    first_arg: Option<&OsStr>,
    policy: DistributionPolicy,
) -> Result<(), String> {
    if !policy.upstream_updates && first_arg == Some(OsStr::new(UPGRADE_HELPER_ARG)) {
        return Err(UPGRADE_HELPER_REFUSED.to_string());
    }
    Ok(())
}

pub fn maybe_run_upgrade_helper() -> Result<bool, String> {
    refuse_upstream_helper(
        std::env::args_os().nth(1).as_deref(),
        DistributionPolicy::BUILD,
    )?;
    application_updater::helper::maybe_run_upgrade_helper(&SCRYER_PRODUCT, &ScryerTrayStartup)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fork_build_refuses_the_upgrade_helper_before_reading_a_plan() {
        assert_eq!(
            refuse_upstream_helper(
                Some(OsStr::new("--upgrade-helper")),
                DistributionPolicy::FORK
            ),
            Err(UPGRADE_HELPER_REFUSED.to_string())
        );
        assert_eq!(
            refuse_upstream_helper(
                Some(OsStr::new("--upgrade-helper")),
                DistributionPolicy::BUILD
            ),
            Err(UPGRADE_HELPER_REFUSED.to_string())
        );
    }

    #[test]
    fn other_startup_arguments_are_not_refused() {
        for policy in [DistributionPolicy::FORK, DistributionPolicy::UPSTREAM] {
            assert_eq!(refuse_upstream_helper(None, policy), Ok(()));
            assert_eq!(
                refuse_upstream_helper(Some(OsStr::new("init")), policy),
                Ok(())
            );
        }
    }

    #[test]
    fn the_upstream_build_hands_the_helper_to_the_updater() {
        assert_eq!(
            refuse_upstream_helper(
                Some(OsStr::new("--upgrade-helper")),
                DistributionPolicy::UPSTREAM
            ),
            Ok(())
        );
    }
}
