use crate::declarative::{
    merge_recipes, sanitize_locale, validate_recipe, validate_theme, EffectiveRecipe,
    GameMatchContext, GameRecipe, PluginLocale, PluginTheme,
};
use crate::installer::{install_plugin_from_bytes, install_plugin_from_file};
use crate::manifest::{
    validate_manifest, PermissionRisk, PluginKind, PluginManifest, PluginPermission,
};
use crate::registry::validate_registry_url;
use crate::ui_nodes::PluginSlotContribution;
use crate::worker::{BridgePrepareResult, HookResponse, PluginWorker};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginsPersistedState {
    #[serde(default)]
    pub enabled: BTreeMap<String, bool>,
    #[serde(default)]
    pub consented: BTreeSet<String>,
    #[serde(default)]
    pub consented_permissions: BTreeMap<String, BTreeSet<PluginPermission>>,
    #[serde(default)]
    pub registries: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledPluginInfo {
    pub manifest: PluginManifest,
    pub dir: String,
    pub enabled: bool,
    pub consented: bool,
    pub requires_consent: bool,
    pub max_risk: PermissionRisk,
    pub recipes_count: usize,
    pub themes_count: usize,
    pub locales_count: usize,
    pub load_error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LoadedPlugin {
    pub info: InstalledPluginInfo,
    pub dir: PathBuf,
    pub data_dir: PathBuf,
    pub recipes: Vec<GameRecipe>,
    pub themes: Vec<PluginTheme>,
    pub locales: Vec<PluginLocale>,
}

pub struct PluginManager {
    data_root: PathBuf,
    safe_mode: bool,
    state: PluginsPersistedState,
    plugins: Vec<LoadedPlugin>,
}

impl PluginManager {
    pub fn new(data_root: PathBuf, safe_mode: bool) -> Self {
        let state = Self::load_state(&data_root);
        let mut mgr = Self {
            data_root,
            safe_mode,
            state,
            plugins: Vec::new(),
        };
        mgr.reload();
        mgr
    }

    pub fn safe_mode(&self) -> bool {
        self.safe_mode
    }

    fn state_path(data_root: &Path) -> PathBuf {
        data_root.join("plugins-state.json")
    }

    fn load_state(data_root: &Path) -> PluginsPersistedState {
        let p = Self::state_path(data_root);
        fs::read_to_string(p)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    fn save_state(&self) -> Result<(), String> {
        fs::create_dir_all(&self.data_root)
            .map_err(|e| format!("Не удалось создать папку данных: {e}"))?;
        let text = serde_json::to_string_pretty(&self.state)
            .map_err(|e| format!("Ошибка сериализации plugins-state.json: {e}"))?;
        fs::write(Self::state_path(&self.data_root), text)
            .map_err(|e| format!("Ошибка записи plugins-state.json: {e}"))
    }

    pub fn reload(&mut self) {
        self.plugins.clear();
        if self.safe_mode {
            return;
        }
        let plugins_root = self.data_root.join("plugins");
        let Ok(rd) = fs::read_dir(&plugins_root) else {
            return;
        };
        let mut dirs: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    && !p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with('.'))
            })
            .collect();
        dirs.sort();

        for dir in dirs {
            let manifest_path = dir.join("plugin.json");
            let Ok(raw) = fs::read_to_string(&manifest_path) else {
                continue;
            };
            let Ok(manifest) = serde_json::from_str::<PluginManifest>(&raw) else {
                continue;
            };
            let mut load_error = validate_manifest(&manifest).err();
            let requires_consent = manifest.requires_consent();
            let elevated_perms: BTreeSet<PluginPermission> = manifest
                .permissions
                .iter()
                .filter(|perm| {
                    matches!(perm.risk(), PermissionRisk::Elevated | PermissionRisk::High)
                })
                .copied()
                .collect();
            let consented = if !requires_consent {
                true
            } else if let Some(granted) = self.state.consented_permissions.get(&manifest.id) {
                elevated_perms.is_subset(granted)
            } else {
                self.state.consented.contains(&manifest.id)
            };
            let default_enabled = !requires_consent;
            let enabled = self
                .state
                .enabled
                .get(&manifest.id)
                .copied()
                .unwrap_or(default_enabled)
                && (!requires_consent || consented)
                && load_error.is_none();

            let mut recipes = Vec::new();
            let mut themes = Vec::new();
            let mut locales = Vec::new();

            if load_error.is_none() {
                if !manifest.contributions.recipes.is_empty()
                    && !manifest.permissions.contains(&PluginPermission::GameRecipe)
                {
                    load_error = Some("Отсутствует право 'game.recipe' для рецептов".to_string());
                } else {
                    for rel in &manifest.contributions.recipes {
                        let p = dir.join(rel);
                        match fs::read_to_string(&p)
                            .map_err(|e| format!("Рецепт '{rel}': {e}"))
                            .and_then(|s| {
                                serde_json::from_str::<GameRecipe>(&s)
                                    .map_err(|e| format!("Рецепт '{rel}': {e}"))
                            })
                            .and_then(|r| {
                                validate_recipe(&r)?;
                                Ok(r)
                            }) {
                            Ok(r) => recipes.push(r),
                            Err(e) => {
                                load_error = Some(e);
                                break;
                            }
                        }
                    }
                }
                if load_error.is_none() {
                    if !manifest.contributions.themes.is_empty()
                        && !manifest.permissions.contains(&PluginPermission::UiTheme)
                    {
                        load_error = Some("Отсутствует право 'ui.theme' для тем".to_string());
                    } else {
                        for rel in &manifest.contributions.themes {
                            let p = dir.join(rel);
                            match fs::read_to_string(&p)
                                .map_err(|e| format!("Тема '{rel}': {e}"))
                                .and_then(|s| {
                                    serde_json::from_str::<PluginTheme>(&s)
                                        .map_err(|e| format!("Тема '{rel}': {e}"))
                                })
                                .and_then(|mut t| {
                                    validate_theme(&mut t)?;
                                    Ok(t)
                                }) {
                                Ok(t) => themes.push(t),
                                Err(e) => {
                                    load_error = Some(e);
                                    break;
                                }
                            }
                        }
                    }
                }
                if load_error.is_none() {
                    if !manifest.contributions.locales.is_empty()
                        && !manifest.permissions.contains(&PluginPermission::UiLocale)
                    {
                        load_error = Some("Отсутствует право 'ui.locale' для локалей".to_string());
                    } else {
                        for rel in &manifest.contributions.locales {
                            let p = dir.join(rel);
                            match fs::read_to_string(&p)
                                .map_err(|e| format!("Локаль '{rel}': {e}"))
                                .and_then(|s| {
                                    serde_json::from_str::<PluginLocale>(&s)
                                        .map_err(|e| format!("Локаль '{rel}': {e}"))
                                })
                                .and_then(sanitize_locale)
                            {
                                Ok(clean) => locales.push(clean),
                                Err(e) => {
                                    load_error = Some(e);
                                    break;
                                }
                            }
                        }
                    }
                }
            }

            let data_dir = self.data_root.join("plugin-data").join(&manifest.id);
            let max_risk = manifest.max_risk();
            let info = InstalledPluginInfo {
                dir: dir.to_string_lossy().to_string(),
                enabled: enabled && load_error.is_none(),
                consented,
                requires_consent,
                max_risk,
                recipes_count: recipes.len(),
                themes_count: themes.len(),
                locales_count: locales.len(),
                load_error,
                manifest,
            };
            self.plugins.push(LoadedPlugin {
                info,
                dir,
                data_dir,
                recipes,
                themes,
                locales,
            });
        }
    }

    pub fn list_plugins(&self) -> Vec<InstalledPluginInfo> {
        self.plugins.iter().map(|p| p.info.clone()).collect()
    }

    pub fn list_registries(&self) -> Vec<String> {
        self.state.registries.clone()
    }

    pub fn add_registry(&mut self, url: &str) -> Result<Vec<String>, String> {
        let valid = validate_registry_url(url, false)?;
        if !self.state.registries.contains(&valid) {
            self.state.registries.push(valid);
            self.save_state()?;
        }
        Ok(self.state.registries.clone())
    }

    pub fn remove_registry(&mut self, url: &str) -> Result<Vec<String>, String> {
        let trimmed = url.trim();
        self.state.registries.retain(|u| u != trimmed);
        self.save_state()?;
        Ok(self.state.registries.clone())
    }

    pub fn install_package(&mut self, package_path: &Path) -> Result<InstalledPluginInfo, String> {
        if self.safe_mode {
            return Err(
                "Установка плагинов недоступна в безопасном режиме (--safe-mode)".to_string(),
            );
        }
        let (manifest, _) = install_plugin_from_file(&self.data_root, package_path, None, None)?;
        self.finalize_install(&manifest)
    }

    pub fn install_from_registry_bytes(
        &mut self,
        zip_bytes: &[u8],
        expected_sha256: &str,
        signature: Option<(&str, &str)>,
        expected_id: &str,
        expected_version: &str,
    ) -> Result<InstalledPluginInfo, String> {
        if self.safe_mode {
            return Err(
                "Установка плагинов недоступна в безопасном режиме (--safe-mode)".to_string(),
            );
        }
        let (manifest, _) = install_plugin_from_bytes(
            &self.data_root,
            zip_bytes,
            Some(expected_sha256),
            signature,
        )?;
        if manifest.id != expected_id || manifest.version != expected_version {
            let _ = fs::remove_dir_all(self.data_root.join("plugins").join(&manifest.id));
            return Err(format!(
                "Манифест архива ({}@{}) не совпадает с записью каталога ({expected_id}@{expected_version})",
                manifest.id, manifest.version
            ));
        }
        self.finalize_install(&manifest)
    }

    fn finalize_install(
        &mut self,
        manifest: &PluginManifest,
    ) -> Result<InstalledPluginInfo, String> {
        let id = manifest.id.clone();
        if manifest.requires_consent() {
            // Revoke stale consent if new elevated/high permissions were added on upgrade.
            let elevated: BTreeSet<PluginPermission> = manifest
                .permissions
                .iter()
                .filter(|perm| {
                    matches!(perm.risk(), PermissionRisk::Elevated | PermissionRisk::High)
                })
                .copied()
                .collect();
            let still_consented = self
                .state
                .consented_permissions
                .get(&id)
                .is_some_and(|prev| elevated.is_subset(prev));
            if !still_consented {
                self.state.consented.remove(&id);
                self.state.consented_permissions.remove(&id);
                self.state.enabled.insert(id.clone(), false);
            }
        } else {
            self.state.enabled.insert(id.clone(), true);
        }
        self.save_state()?;
        self.reload();
        self.plugins
            .iter()
            .find(|p| p.info.manifest.id == id)
            .map(|p| p.info.clone())
            .ok_or_else(|| "Не удалось загрузить установленный плагин".to_string())
    }

    pub fn set_enabled(
        &mut self,
        plugin_id: &str,
        enabled: bool,
        consent_granted: bool,
    ) -> Result<InstalledPluginInfo, String> {
        let idx = self
            .plugins
            .iter()
            .position(|p| p.info.manifest.id == plugin_id)
            .ok_or_else(|| format!("Плагин '{plugin_id}' не найден"))?;
        if enabled && self.plugins[idx].info.requires_consent {
            let elevated: BTreeSet<PluginPermission> = self.plugins[idx]
                .info
                .manifest
                .permissions
                .iter()
                .filter(|perm| {
                    matches!(perm.risk(), PermissionRisk::Elevated | PermissionRisk::High)
                })
                .copied()
                .collect();
            let already_consented = self
                .state
                .consented_permissions
                .get(plugin_id)
                .is_some_and(|prev| elevated.is_subset(prev))
                || (!self.state.consented_permissions.contains_key(plugin_id)
                    && self.state.consented.contains(plugin_id));
            if !consent_granted && !already_consented {
                return Err(
                    "Этот плагин требует повышенных прав — подтвердите разрешение перед включением"
                        .to_string(),
                );
            }
            self.state.consented.insert(plugin_id.to_string());
            self.state
                .consented_permissions
                .insert(plugin_id.to_string(), elevated);
        }
        self.state.enabled.insert(plugin_id.to_string(), enabled);
        self.save_state()?;
        self.reload();
        self.plugins
            .iter()
            .find(|p| p.info.manifest.id == plugin_id)
            .map(|p| p.info.clone())
            .ok_or_else(|| "Плагин не найден после обновления".to_string())
    }

    pub fn remove_plugin(&mut self, plugin_id: &str) -> Result<(), String> {
        let target = self
            .plugins
            .iter()
            .find(|p| p.info.manifest.id == plugin_id)
            .map(|p| p.dir.clone())
            .ok_or_else(|| format!("Плагин '{plugin_id}' не найден"))?;
        let _ = fs::remove_dir_all(&target);
        self.state.enabled.remove(plugin_id);
        self.state.consented.remove(plugin_id);
        self.state.consented_permissions.remove(plugin_id);
        self.save_state()?;
        self.reload();
        Ok(())
    }

    pub fn effective_recipe_for_game(
        &self,
        builtin: &[GameRecipe],
        player_override: Option<&GameRecipe>,
        ctx: &GameMatchContext<'_>,
    ) -> EffectiveRecipe {
        let plugin_recipes: Vec<GameRecipe> = self
            .plugins
            .iter()
            .filter(|p| p.info.enabled)
            .flat_map(|p| p.recipes.iter().cloned())
            .collect();
        merge_recipes(builtin, &plugin_recipes, player_override, ctx)
    }

    pub fn list_themes(&self) -> Vec<PluginTheme> {
        self.plugins
            .iter()
            .filter(|p| {
                p.info.enabled
                    && p.info
                        .manifest
                        .permissions
                        .contains(&PluginPermission::UiTheme)
            })
            .flat_map(|p| p.themes.iter().cloned())
            .collect()
    }

    pub fn list_locales(&self) -> Vec<PluginLocale> {
        self.plugins
            .iter()
            .filter(|p| {
                p.info.enabled
                    && p.info
                        .manifest
                        .permissions
                        .contains(&PluginPermission::UiLocale)
            })
            .flat_map(|p| p.locales.iter().cloned())
            .collect()
    }

    pub fn list_bridge_providers(&self) -> Vec<InstalledPluginInfo> {
        self.plugins
            .iter()
            .filter(|p| {
                p.info.enabled
                    && p.info.manifest.kinds.contains(&PluginKind::BridgeProvider)
                    && p.info
                        .manifest
                        .permissions
                        .contains(&PluginPermission::BridgeProvider)
            })
            .map(|p| p.info.clone())
            .collect()
    }

    pub fn snapshot_ui_slot_workers(&self, slot: &str) -> Vec<LoadedPlugin> {
        if self.safe_mode || !crate::ui_nodes::is_allowed_ui_slot(slot) {
            return Vec::new();
        }
        self.plugins
            .iter()
            .filter(|p| {
                p.info.enabled
                    && p.info
                        .manifest
                        .permissions
                        .contains(&PluginPermission::UiSlots)
                    && p.info.manifest.entrypoint.is_some()
                    && p.info
                        .manifest
                        .contributions
                        .ui_slots
                        .iter()
                        .any(|s| s == slot)
            })
            .cloned()
            .collect()
    }

    pub fn snapshot_ui_action_worker(&self, plugin_id: &str) -> Result<LoadedPlugin, String> {
        let p = self
            .plugins
            .iter()
            .find(|p| p.info.manifest.id == plugin_id && p.info.enabled)
            .ok_or_else(|| format!("Активный плагин '{plugin_id}' не найден"))?;
        if !p
            .info
            .manifest
            .permissions
            .contains(&PluginPermission::UiSlots)
        {
            return Err("Плагин не имеет права 'ui.slots'".to_string());
        }
        if p.info.manifest.entrypoint.is_none() {
            return Err("Плагин не имеет исполняемого воркера".to_string());
        }
        Ok(p.clone())
    }

    pub fn prepare_bridge_provider(
        &self,
        plugin_id: &str,
        params: serde_json::Value,
        game_dir: &Path,
    ) -> Result<BridgePrepareResult, String> {
        if self.safe_mode {
            return Err("Внешние BridgeProvider отключены в безопасном режиме".to_string());
        }
        let p = self
            .plugins
            .iter()
            .find(|p| p.info.manifest.id == plugin_id && p.info.enabled)
            .ok_or_else(|| format!("Активный BridgeProvider '{plugin_id}' не найден"))?;
        if !p.info.manifest.kinds.contains(&PluginKind::BridgeProvider)
            || !p
                .info
                .manifest
                .permissions
                .contains(&PluginPermission::BridgeProvider)
        {
            return Err(
                "Плагин не объявил вид 'bridge_provider' или право 'bridge.provider'".to_string(),
            );
        }
        let ep = p
            .info
            .manifest
            .entrypoint
            .as_ref()
            .ok_or_else(|| "BridgeProvider не содержит entrypoint".to_string())?;
        let data_dir = p
            .info
            .manifest
            .permissions
            .contains(&PluginPermission::PluginStorage)
            .then_some(p.data_dir.as_path());
        let mut worker = PluginWorker::spawn(&p.dir, &ep.command, &ep.args, data_dir)?;
        worker.init(env!("CARGO_PKG_VERSION"))?;
        let res = worker.bridge_prepare_runtime(params, game_dir);
        worker.shutdown();
        res
    }

    pub fn collect_ui_slot(
        &self,
        slot: &str,
        context: serde_json::Value,
    ) -> Vec<PluginSlotContribution> {
        Self::collect_ui_slot_from_workers(&self.snapshot_ui_slot_workers(slot), slot, context)
    }

    pub fn collect_ui_slot_from_workers(
        workers: &[LoadedPlugin],
        slot: &str,
        context: serde_json::Value,
    ) -> Vec<PluginSlotContribution> {
        let mut out = Vec::new();
        for p in workers {
            let Some(ep) = &p.info.manifest.entrypoint else {
                continue;
            };
            let data_dir = p
                .info
                .manifest
                .permissions
                .contains(&PluginPermission::PluginStorage)
                .then_some(p.data_dir.as_path());
            let Ok(mut worker) = PluginWorker::spawn(&p.dir, &ep.command, &ep.args, data_dir)
            else {
                continue;
            };
            if worker.init(env!("CARGO_PKG_VERSION")).is_err() {
                worker.shutdown();
                continue;
            }
            if let Ok(nodes) = worker.ui_render_slot(slot, context.clone()) {
                if !nodes.is_empty() {
                    out.push(PluginSlotContribution {
                        plugin_id: p.info.manifest.id.clone(),
                        plugin_name: p.info.manifest.name.clone(),
                        slot: slot.to_string(),
                        nodes,
                    });
                }
            }
            worker.shutdown();
        }
        out
    }

    pub fn invoke_ui_action(
        &self,
        plugin_id: &str,
        action_id: &str,
        values: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let p = self.snapshot_ui_action_worker(plugin_id)?;
        Self::invoke_ui_action_on_worker(&p, action_id, values)
    }

    pub fn invoke_ui_action_on_worker(
        p: &LoadedPlugin,
        action_id: &str,
        values: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let ep = p
            .info
            .manifest
            .entrypoint
            .as_ref()
            .ok_or_else(|| "Плагин не имеет исполняемого воркера".to_string())?;
        let data_dir = p
            .info
            .manifest
            .permissions
            .contains(&PluginPermission::PluginStorage)
            .then_some(p.data_dir.as_path());
        let mut worker = PluginWorker::spawn(&p.dir, &ep.command, &ep.args, data_dir)?;
        worker.init(env!("CARGO_PKG_VERSION"))?;
        let res = worker.ui_invoke_action(action_id, values);
        worker.shutdown();
        res
    }

    pub fn run_launch_hooks(
        &self,
        phase: &str,
        ctx: serde_json::Value,
    ) -> Vec<(String, Result<HookResponse, String>)> {
        if self.safe_mode {
            return Vec::new();
        }
        let mut results = Vec::new();
        for p in self.plugins.iter().filter(|p| {
            p.info.enabled
                && p.info.manifest.kinds.contains(&PluginKind::LaunchHook)
                && p.info.manifest.entrypoint.is_some()
        }) {
            let Some(ep) = &p.info.manifest.entrypoint else {
                continue;
            };
            let data_dir = p
                .info
                .manifest
                .permissions
                .contains(&PluginPermission::PluginStorage)
                .then_some(p.data_dir.as_path());
            let res = (|| {
                let mut worker = PluginWorker::spawn(&p.dir, &ep.command, &ep.args, data_dir)?;
                worker.init(env!("CARGO_PKG_VERSION"))?;
                let hook_res = match phase {
                    "before_launch" => worker.hook_before_launch(ctx.clone()),
                    "after_launch" => worker.hook_after_launch(ctx.clone()),
                    "on_game_exit" => worker.hook_on_game_exit(ctx.clone()),
                    other => Err(format!("Неизвестная фаза LaunchHook: '{other}'")),
                };
                worker.shutdown();
                hook_res
            })();
            results.push((p.info.manifest.id.clone(), res));
        }
        results
    }
}
