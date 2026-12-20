use crate::http_client;
use localmulti_plugins::{
    parse_and_validate_registry, EffectiveRecipe, GameMatchContext, InstalledPluginInfo,
    PluginLocale, PluginManager, PluginRegistry, PluginSlotContribution, PluginTheme,
};
use serde::Serialize;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_ACF_FILE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginsStateDto {
    pub safe_mode: bool,
    pub plugins: Vec<InstalledPluginInfo>,
    pub registries: Vec<String>,
    pub themes: Vec<PluginTheme>,
    pub locales: Vec<PluginLocale>,
    pub bridge_providers: Vec<InstalledPluginInfo>,
}

pub struct AppPlugins {
    inner: Mutex<PluginManager>,
}

impl AppPlugins {
    pub fn new(data_root: PathBuf, safe_mode: bool) -> Self {
        Self {
            inner: Mutex::new(PluginManager::new(data_root, safe_mode)),
        }
    }

    fn snapshot_from(mgr: &PluginManager) -> PluginsStateDto {
        PluginsStateDto {
            safe_mode: mgr.safe_mode(),
            plugins: mgr.list_plugins(),
            registries: mgr.list_registries(),
            themes: mgr.list_themes(),
            locales: mgr.list_locales(),
            bridge_providers: mgr.list_bridge_providers(),
        }
    }

    pub fn snapshot(&self) -> PluginsStateDto {
        let mgr = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::snapshot_from(&mgr)
    }

    pub fn install_package(&self, path: &Path) -> Result<PluginsStateDto, String> {
        let mut mgr = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        mgr.install_package(path)?;
        Ok(Self::snapshot_from(&mgr))
    }

    pub fn set_enabled(
        &self,
        plugin_id: &str,
        enabled: bool,
        consent_granted: bool,
    ) -> Result<PluginsStateDto, String> {
        let mut mgr = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        mgr.set_enabled(plugin_id, enabled, consent_granted)?;
        Ok(Self::snapshot_from(&mgr))
    }

    pub fn remove_plugin(&self, plugin_id: &str) -> Result<PluginsStateDto, String> {
        let mut mgr = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        mgr.remove_plugin(plugin_id)?;
        Ok(Self::snapshot_from(&mgr))
    }

    pub fn add_registry(&self, url: &str) -> Result<PluginsStateDto, String> {
        let mut mgr = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        mgr.add_registry(url)?;
        Ok(Self::snapshot_from(&mgr))
    }

    pub fn remove_registry(&self, url: &str) -> Result<PluginsStateDto, String> {
        let mut mgr = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        mgr.remove_registry(url)?;
        Ok(Self::snapshot_from(&mgr))
    }

    pub fn fetch_registry(&self, url: &str) -> Result<PluginRegistry, String> {
        let trimmed = url.trim();
        if !trimmed.starts_with("https://") {
            return Err("URL каталога плагинов должен использовать HTTPS".to_string());
        }
        let bytes =
            http_client::https_get_bytes(trimmed, 2 * 1024 * 1024, Some("application/json"))?;
        let body = String::from_utf8(bytes)
            .map_err(|_| "Файл registry.json должен быть в кодировке UTF-8".to_string())?;
        parse_and_validate_registry(&body, false)
    }

    pub fn collect_ui_slot(
        &self,
        slot: &str,
        context: serde_json::Value,
    ) -> Vec<PluginSlotContribution> {
        let workers = {
            let mgr = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            mgr.snapshot_ui_slot_workers(slot)
        };
        PluginManager::collect_ui_slot_from_workers(&workers, slot, context)
    }

    pub fn invoke_ui_action(
        &self,
        plugin_id: &str,
        action_id: &str,
        values: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let worker = {
            let mgr = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            mgr.snapshot_ui_action_worker(plugin_id)?
        };
        PluginManager::invoke_ui_action_on_worker(&worker, action_id, values)
    }

    pub fn prepare_bridge_provider(
        &self,
        plugin_id: &str,
        params: serde_json::Value,
        game_dir: &Path,
    ) -> Result<localmulti_plugins::BridgePrepareResult, String> {
        let mgr = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        mgr.prepare_bridge_provider(plugin_id, params, game_dir)
    }

    pub fn effective_recipe_for_game(
        &self,
        builtin: &[localmulti_plugins::GameRecipe],
        player_override: Option<&localmulti_plugins::GameRecipe>,
        ctx: &GameMatchContext<'_>,
    ) -> EffectiveRecipe {
        let mgr = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        mgr.effective_recipe_for_game(builtin, player_override, ctx)
    }

    pub fn run_launch_hooks(
        &self,
        phase: &str,
        ctx: serde_json::Value,
    ) -> Vec<localmulti_plugins::HookResponse> {
        let mgr = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        mgr.run_launch_hooks(phase, ctx)
            .into_iter()
            .filter_map(|(_, res)| res.ok())
            .collect()
    }
}

/// Locates a bundled clean-room shim DLL (`lm_sw_shim64.dll` or `lm_eos_shim64.dll`)
/// next to the running launcher executable or in Cargo's target directory.
pub fn find_builtin_shim_dll(file_name: &str) -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join(file_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        for profile in ["release", "debug"] {
            let candidate = cwd.join("target").join(profile).join(file_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Reads genuinely installed local Steam DLC AppIDs (`"dlcappid"`) from
/// `<steamapps>/appmanifest_<appId>.acf` (strictly read-only, Zero-Overwrite, Zero-Telemetry).
/// Falls back to Depot IDs only when a depot block contains no `"dlcappid"` entry.
pub fn read_local_steam_depot_ids(game_dir: &Path, app_id: &str) -> Vec<u32> {
    if app_id.is_empty() || !app_id.bytes().all(|b| b.is_ascii_digit()) {
        return Vec::new();
    }
    for anc in game_dir.ancestors() {
        if anc
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("steamapps"))
        {
            let acf = anc.join(format!("appmanifest_{app_id}.acf"));
            let Ok(meta) = fs::symlink_metadata(&acf) else {
                continue;
            };
            if !meta.file_type().is_file() || meta.len() > MAX_ACF_FILE_BYTES {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&acf) {
                return parse_acf_installed_dlc_ids(&raw);
            }
        }
    }
    Vec::new()
}

fn parse_acf_installed_dlc_ids(raw: &str) -> Vec<u32> {
    let mut dlc_ids = BTreeSet::new();
    let mut depot_ids = BTreeSet::new();
    let mut in_section = false;
    let mut depth = 0usize;
    let mut target_depth = 0usize;
    for line in raw.lines() {
        let t = line.trim();
        if t == "{" {
            depth += 1;
            continue;
        }
        if t == "}" {
            if in_section && depth == target_depth {
                in_section = false;
            }
            depth = depth.saturating_sub(1);
            continue;
        }
        let mut parts = t.split('"').filter(|s| !s.trim().is_empty());
        let Some(key) = parts.next() else {
            continue;
        };
        if !in_section && key.eq_ignore_ascii_case("InstalledDepots") {
            in_section = true;
            target_depth = depth + 1;
        } else if in_section && depth == target_depth {
            if let Ok(id) = key.parse::<u32>() {
                if id > 0 {
                    depot_ids.insert(id);
                }
            }
        } else if in_section && depth == target_depth + 1 && key.eq_ignore_ascii_case("dlcappid") {
            if let Some(val) = parts.next() {
                if let Ok(id) = val.parse::<u32>() {
                    if id > 0 {
                        dlc_ids.insert(id);
                    }
                }
            }
        }
    }
    if !dlc_ids.is_empty() {
        dlc_ids.into_iter().collect()
    } else {
        depot_ids.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_local_steam_depots_from_acf_read_only() {
        let root = std::env::temp_dir().join(format!("lm_app_acf_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let game_dir = root.join("steamapps").join("common").join("SampleGame");
        fs::create_dir_all(&game_dir).unwrap();
        fs::write(
            root.join("steamapps").join("appmanifest_123456.acf"),
            "\"AppState\"\n{\n\"InstalledDepots\"\n{\n\"123457\"\n{\n\"manifest\" \"1\"\n}\n}\n}\n",
        )
        .unwrap();
        let ids = read_local_steam_depot_ids(&game_dir, "123456");
        assert_eq!(ids, vec![123457]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn app_plugins_safe_mode_and_registry_persistence() {
        let root = std::env::temp_dir().join(format!("lm_app_plug_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mgr = AppPlugins::new(root.clone(), true);
        let snap = mgr.snapshot();
        assert!(snap.safe_mode);
        assert!(snap.plugins.is_empty());
        let added = mgr
            .add_registry("https://example.org/localmulti/registry.json")
            .unwrap();
        assert_eq!(added.registries.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }
}
