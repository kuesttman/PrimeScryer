mod application_upgrade;
mod catalog_sources;
mod collections;
mod config;
mod download_service;
mod drive_connections;
mod filesystem;
mod index_sources;
mod interactive_search;
mod library;
mod lifecycle_rules;
mod lists;
mod location;
mod missing_inventory;
mod notifications;
mod overlays;
mod quality_profiles;
mod recycle_bin;
mod request_rules;
mod rules;
mod subtitle;
mod telegram;
mod titles;
mod toast_history;

use scryer_interface_acquisition::{
    DownloadMutations, GrabMutations, JobMutations, MediaRequestMutations, PostProcessingMutations,
    WantedMutations,
};
use scryer_interface_import::ExternalImportMutations;
use scryer_interface_security::UserMutations;
use scryer_interface_system::{BackupMutations, PluginMutations};

use async_graphql::MergedObject;
use scryer_interface_settings::SettingsMutations;

#[derive(MergedObject, Default)]
pub struct MutationRoot(
    scryer_interface_core::agent::AgentMutations,
    application_upgrade::ApplicationUpgradeMutations,
    titles::TitleMutations,
    collections::CollectionMutations,
    DownloadMutations,
    JobMutations,
    config::ConfigMutations,
    SettingsMutations,
    UserMutations,
    library::LibraryMutations,
    location::LocationMutations,
    MediaRequestMutations,
    WantedMutations,
    GrabMutations,
    rules::RulesMutations,
    lifecycle_rules::LifecycleRuleMutations,
    request_rules::RequestRuleMutations,
    PluginMutations,
    notifications::NotificationMutations,
    BackupMutations,
    ExternalImportMutations,
    PostProcessingMutations,
    subtitle::SubtitleMutations,
    recycle_bin::RecycleBinMutations,
    filesystem::FilesystemMutations,
    interactive_search::InteractiveSearchMutations,
    scryer_interface_settings::IndexerClientMutations,
    scryer_interface_settings::TranscodeProfileMutations,
    scryer_interface_settings::TranscodeWorkerMutations,
    scryer_interface_settings::TranscodeJobMutations,
    scryer_interface_settings::TranscodeExecutorMutations,
    lists::ListMutations,
    download_service::DownloadServiceMutations,
    index_sources::IndexSourceMutations,
    catalog_sources::CatalogSourceMutations,
    telegram::TelegramMutations,
    drive_connections::DriveConnectionMutations,
    overlays::OverlayMutations,
    quality_profiles::QualityProfileMutations,
    toast_history::ToastHistoryMutations,
    missing_inventory::MissingInventoryMutations,
    scryer_interface_settings::AcquisitionSourceMutations,
    scryer_interface_settings::LibraryRulesMutations,
);
