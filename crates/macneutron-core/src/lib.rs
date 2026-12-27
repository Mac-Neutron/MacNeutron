//! MacNeutronCore, in Rust. A 1:1 port of the Swift `MacNeutronCore` target: the launcher's backend (Steam
//! integration, prefixes, the compatibility-tool mapping, the VM orchestration), with no Swift left.

pub mod app_info;
pub mod app_installer;
pub mod code_identity;
pub mod compat_context;
pub mod cpio;
pub mod eac;
pub mod file_lock;
pub mod game_drive;
pub mod game_settings;
pub mod graphics_backend;
pub mod image_assembler;
pub mod install_scripts;
pub mod key_values;
pub mod launch_environment;
pub mod launch_options;
pub mod launcher;
pub mod launcher_log;
pub mod mapping_planner;
pub mod micro_vm;
pub mod orphan_prefixes;
pub mod paths;
pub mod payload_decoder;
pub mod pe_image;
pub mod player_data;
pub mod posix;
pub mod prefix_manager;
pub mod preflight;
pub mod process_runner;
pub mod profile_links;
pub mod recipe;
pub mod rpm_reader;
pub mod running_processes;
pub mod runtime_installer;
pub mod shader_precache;
pub mod sleep_assertion;
pub mod steam_bridge;
pub mod steam_location;
pub mod steam_play_mode;
pub mod steam_watcher;
pub mod tar_writer;
pub mod tool_layout;
pub mod uninstalled_drives;
pub mod updater;
pub mod valve_client;
pub mod verb;
pub mod vm_crash;
pub mod vm_downloads;
pub mod vm_setup;
pub mod vm_setup_error;
pub mod vm_setup_manifest;
pub mod vm_tools_installer;

// The fixtures every ported test uses; other crates' tests get them through the `test-support` feature.
#[cfg(any(test, feature = "test-support"))]
pub mod rpm_fixture;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

pub use app_info::{AppInfo, AppInfoError};
pub use app_installer::AppInstallerError;
pub use code_identity::CodeIdentity;
pub use compat_context::{CompatContext, CompatContextError};
pub use cpio::{ByteSource, CPIOReader, CPIOWriter};
pub use eac::{EacKind, EacRuntimeInfo, EacRuntimeStatus, EacVmPlatformStatus};
pub use game_settings::{GameSettings, GameSettingsStore};
pub use graphics_backend::GraphicsBackend;
pub use image_assembler::ImageAssembler;
pub use install_scripts::{InstallScripts, Run};
pub use key_values::{KVNode, KeyValues, KeyValuesError};
pub use launch_environment::LaunchEnvironment;
pub use launch_options::LaunchOptions;
pub use launcher::Launcher;
pub use launcher_log::LauncherLog;
pub use mapping_planner::{MappingPlanner, RunAs, ToolMapping};
pub use micro_vm::{MicroVM, UserShare, UserShareError};
pub use orphan_prefixes::{OrphanPrefix, OrphanPrefixes};
pub use paths::MacNeutronPaths;
pub use payload_decoder::PayloadDecoder;
pub use pe_image as PEImage;
pub use player_data::{Carried, PlayerData};
pub use prefix_manager::{PrefixError, PrefixManager};
pub use preflight::{AppleScriptNotifier, Notifier, Preflight, PreflightError, ToastHandle};
pub use process_runner::{ExitStatus, ProcessRunner, SystemProcessRunner};
pub use profile_links::ProfileLinkReport;
pub use recipe::{Recipe, RecipeEntry};
pub use rpm_reader::{RPMHeader, RPMReader};
pub use running_processes as RunningProcesses;
pub use runtime_installer::{RuntimeInstallError, RuntimeInstallOutcome, RuntimeInstaller};
pub use shader_precache::ShaderPrecache;
pub use steam_bridge::SteamBridge;
pub use steam_location::{SteamControlling, SteamLocation, SteamPlayError, SteamProcess};
pub use steam_play_mode::{SteamPlayMode, SteamPlayStatus};
pub use tool_layout::ToolLayout;
pub use uninstalled_drives::UninstalledDrives;
pub use updater::{Release, UpdateError, UpdateFailure, UpdateOutcome};
pub use valve_client::{
    ValveClient, ValveClientError, ValveInstall, ValveManifest, ValveUpdateOutcome,
};
pub use verb::{LaunchRequest, LaunchRequestError, Verb};
pub use vm_crash::VMCrash;
pub use vm_downloads::{DownloadItem, VMDownloads};
pub use vm_setup::{Children, VMSetup};
pub use vm_setup_error::VMSetupError;
pub use vm_setup_manifest::{Download, FEXRootfs, Koji, Package, VMSetupManifest};
pub use vm_tools_installer::{VMToolsInstallOutcome, VMToolsInstaller};
