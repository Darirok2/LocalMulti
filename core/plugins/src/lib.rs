pub mod declarative;
pub mod installer;
pub mod manager;
pub mod manifest;
pub mod registry;
pub mod ui_nodes;
pub mod worker;

pub use declarative::{
    is_blocked_plugin_env_key, merge_recipes, recipe_matches_game, sanitize_locale,
    validate_hex_color, validate_recipe, validate_theme, EffectiveRecipe, GameMatchContext,
    GameRecipe, PluginLocale, PluginTheme,
};
pub use installer::{
    assert_path_outside_game_dir, build_stored_zip, install_plugin_from_bytes,
    install_plugin_from_file, read_zip_entries_safe, sha256_hex, verify_ed25519_signature,
};
pub use manager::{InstalledPluginInfo, PluginManager, PluginsPersistedState};
pub use manifest::{
    is_safe_relative_asset_path, is_valid_plugin_id, is_valid_semver, validate_manifest,
    PermissionRisk, PluginContributions, PluginEntrypoint, PluginKind, PluginManifest,
    PluginPermission, PLUGIN_API_VERSION,
};
pub use registry::{
    parse_and_validate_registry, validate_registry_url, PluginRegistry, RegistryPackage,
};
pub use ui_nodes::{
    is_allowed_ui_slot, sanitize_ui_nodes, PluginSlotContribution, UiKvItem, UiNode, UiOption,
    ALLOWED_UI_SLOTS,
};
pub use worker::{BridgePrepareResult, HookResponse, PluginWorker};

#[cfg(test)]
mod example_validation_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn validates_all_repository_example_plugins() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("examples")
            .join("plugins");
        if !root.is_dir() {
            return;
        }
        let mut count = 0usize;
        for entry in std::fs::read_dir(&root).unwrap().flatten() {
            let pdir = entry.path();
            if !pdir.is_dir() {
                continue;
            }
            let manifest_raw = std::fs::read_to_string(pdir.join("plugin.json")).unwrap();
            let manifest: PluginManifest = serde_json::from_str(&manifest_raw).unwrap();
            validate_manifest(&manifest).unwrap();
            for rel in &manifest.contributions.recipes {
                let raw = std::fs::read_to_string(pdir.join(rel)).unwrap();
                let r: GameRecipe = serde_json::from_str(&raw).unwrap();
                validate_recipe(&r).unwrap();
            }
            for rel in &manifest.contributions.themes {
                let raw = std::fs::read_to_string(pdir.join(rel)).unwrap();
                let mut t: PluginTheme = serde_json::from_str(&raw).unwrap();
                validate_theme(&mut t).unwrap();
            }
            for rel in &manifest.contributions.locales {
                let raw = std::fs::read_to_string(pdir.join(rel)).unwrap();
                let l: PluginLocale = serde_json::from_str(&raw).unwrap();
                sanitize_locale(l).unwrap();
            }
            count += 1;
        }
        assert!(count >= 3, "expected at least 3 example plugins");
    }
}
