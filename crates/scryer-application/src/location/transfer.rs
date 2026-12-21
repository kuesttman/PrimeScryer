//! Process-local copy admission, as the application installs it. The disk
//! service owns the turns; this reads the operator's worker limit once and
//! hands it over.

use std::sync::Once;

pub use crate::disk::CopyAdmission as CopyCoordinator;

/// The process's copy admission: one budget shared by import and location
/// work. The worker limit is read from the environment once, before the
/// first copy asks for a turn.
pub fn shared() -> CopyCoordinator {
    install_copy_workers();
    crate::disk::Disk::process().copy_admission()
}

/// Hands the operator's worker limit to the disk service. Run at startup with
/// the roots, and before any policy that copies is built.
pub(crate) fn install_copy_workers() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        let config = crate::ImportWorkerConfig::from_env().expect("validated import worker limits");
        crate::disk::Disk::process().install_copy_workers(config.copy_workers_per_volume);
    });
}
