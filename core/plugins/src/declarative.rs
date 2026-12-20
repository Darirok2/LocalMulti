use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

pub const RECIPE_SCHEMA_VERSION: u32 = 1;
pub const THEME_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RecipeMatch {
    pub steam_app_ids: Vec<String>,
    pub exe_names: Vec<String>,
    pub engines: Vec<String>,
    pub files_present: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RecipeLaunch {
    pub extra_args: Vec<String>,
    pub extra_env: BTreeMap<String, String>,
    pub disable_overlay: Option<bool>,
    pub skip_iat_modules: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RecipeBridge {
    pub preferred_provider: Option<String>,
    pub abi_aliases: BTreeMap<String, String>,
    pub extra_settings: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RecipeSaves {
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RecipeMods {
    pub loader: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GameRecipe {
    pub schema_version: u32,
    pub id: String,
    #[serde(rename = "match", default)]
    pub matcher: RecipeMatch,
    #[serde(default)]
    pub launch: RecipeLaunch,
    #[serde(default)]
    pub bridge: RecipeBridge,
    #[serde(default)]
    pub saves: RecipeSaves,
    #[serde(default)]
    pub mods: RecipeMods,
    #[serde(default)]
    pub notes: String,
}

#[derive(Debug, Clone)]
pub struct GameMatchContext<'a> {
    pub steam_app_id: Option<&'a str>,
    pub exe_name: &'a str,
    pub engine: &'a str,
    pub game_dir: &'a Path,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffectiveRecipe {
    pub extra_args: Vec<String>,
    pub extra_env: BTreeMap<String, String>,
    pub disable_overlay: Option<bool>,
    pub skip_iat_modules: Vec<String>,
    pub preferred_provider: Option<String>,
    pub abi_aliases: BTreeMap<String, String>,
    pub extra_settings: BTreeMap<String, serde_json::Value>,
    pub save_paths: Vec<String>,
    pub mod_loader: Option<String>,
    pub matched_ids: Vec<String>,
}

pub fn is_blocked_plugin_env_key(key: &str) -> bool {
    let up = key.to_ascii_uppercase();
    if up.starts_with("LOCALMULTI_") {
        return true;
    }
    matches!(
        up.as_str(),
        "PATH"
            | "PATHEXT"
            | "COMSPEC"
            | "SYSTEMROOT"
            | "WINDIR"
            | "COR_PROFILER"
            | "COR_ENABLE_PROFILING"
            | "CORECLR_PROFILER"
            | "CORECLR_ENABLE_PROFILING"
            | "DOTNET_STARTUP_HOOKS"
            | "LD_PRELOAD"
            | "PYTHONSTARTUP"
            | "NODE_OPTIONS"
            | "JAVA_TOOL_OPTIONS"
            | "DOORSTOP_ENABLE"
            | "DOORSTOP_INVOKE_DLL_PATH"
            | "DOORSTOP_TARGET_ASSEMBLY"
    )
}

pub fn validate_recipe(recipe: &GameRecipe) -> Result<(), String> {
    if recipe.schema_version != RECIPE_SCHEMA_VERSION {
        return Err(format!(
            "Неподдерживаемая schema_version рецепта: {}",
            recipe.schema_version
        ));
    }
    if recipe.id.trim().is_empty() || recipe.id.len() > 80 {
        return Err("Поле id рецепта должно содержать 1..80 символов".to_string());
    }
    for rel in &recipe.matcher.files_present {
        if !crate::manifest::is_safe_relative_asset_path(rel) {
            return Err(format!("Небезопасный путь в match.files_present: '{rel}'"));
        }
    }
    for save in &recipe.saves.paths {
        if save.contains("..") || save.chars().any(char::is_control) {
            return Err(format!("Небезопасный путь в saves.paths: '{save}'"));
        }
    }
    for key in recipe.launch.extra_env.keys() {
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(format!("Некорректное имя переменной окружения: '{key}'"));
        }
        if is_blocked_plugin_env_key(key) {
            return Err(format!(
                "Запрещённая переменная окружения в рецепте плагина: '{key}'"
            ));
        }
    }
    for (k, v) in &recipe.bridge.abi_aliases {
        if k.is_empty()
            || v.is_empty()
            || k.contains([';', '='])
            || v.contains([';', '='])
            || k.chars().any(char::is_control)
            || v.chars().any(char::is_control)
        {
            return Err(format!("Некорректный abi_alias: '{k}' -> '{v}'"));
        }
    }
    for module in &recipe.launch.skip_iat_modules {
        if module.is_empty() || module.contains(['/', '\\', ':']) || module.contains("..") {
            return Err(format!(
                "В skip_iat_modules допускается только имя DLL без пути: '{module}'"
            ));
        }
    }
    Ok(())
}

pub fn recipe_matches_game(recipe: &GameRecipe, ctx: &GameMatchContext<'_>) -> bool {
    let m = &recipe.matcher;
    let has_any_rule = !m.steam_app_ids.is_empty()
        || !m.exe_names.is_empty()
        || !m.engines.is_empty()
        || !m.files_present.is_empty();
    if !has_any_rule {
        return false;
    }
    if !m.steam_app_ids.is_empty() {
        let Some(app_id) = ctx.steam_app_id else {
            return false;
        };
        if !m.steam_app_ids.iter().any(|id| id == app_id) {
            return false;
        }
    }
    if !m.exe_names.is_empty()
        && !m
            .exe_names
            .iter()
            .any(|name| name.eq_ignore_ascii_case(ctx.exe_name))
    {
        return false;
    }
    if !m.engines.is_empty() {
        let engine_low = ctx.engine.to_ascii_lowercase();
        if !m
            .engines
            .iter()
            .any(|e| engine_low.contains(&e.to_ascii_lowercase()))
        {
            return false;
        }
    }
    for rel in &m.files_present {
        if !ctx.game_dir.join(rel).exists() {
            return false;
        }
    }
    true
}

/// Merges matched recipes in priority order: built-in < plugin recipes < player override.
pub fn merge_recipes(
    builtin: &[GameRecipe],
    plugin_recipes: &[GameRecipe],
    player_override: Option<&GameRecipe>,
    ctx: &GameMatchContext<'_>,
) -> EffectiveRecipe {
    let mut out = EffectiveRecipe::default();
    let mut apply = |r: &GameRecipe| {
        out.matched_ids.push(r.id.clone());
        for arg in &r.launch.extra_args {
            if !arg.is_empty() && !out.extra_args.contains(arg) {
                out.extra_args.push(arg.clone());
            }
        }
        for (k, v) in &r.launch.extra_env {
            out.extra_env.insert(k.clone(), v.clone());
        }
        if let Some(ov) = r.launch.disable_overlay {
            out.disable_overlay = Some(ov);
        }
        for m in &r.launch.skip_iat_modules {
            if !out
                .skip_iat_modules
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(m))
            {
                out.skip_iat_modules.push(m.clone());
            }
        }
        if let Some(p) = &r.bridge.preferred_provider {
            out.preferred_provider = Some(p.clone());
        }
        for (k, v) in &r.bridge.abi_aliases {
            out.abi_aliases.insert(k.clone(), v.clone());
        }
        for (k, v) in &r.bridge.extra_settings {
            out.extra_settings.insert(k.clone(), v.clone());
        }
        for sp in &r.saves.paths {
            if !out.save_paths.contains(sp) {
                out.save_paths.push(sp.clone());
            }
        }
        if let Some(l) = &r.mods.loader {
            out.mod_loader = Some(l.clone());
        }
    };
    for r in builtin {
        if recipe_matches_game(r, ctx) {
            apply(r);
        }
    }
    for r in plugin_recipes {
        if recipe_matches_game(r, ctx) {
            apply(r);
        }
    }
    if let Some(ov) = player_override {
        apply(ov);
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginTheme {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub tokens: BTreeMap<String, String>,
}

pub fn validate_hex_color(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.len() != 7 || !s.starts_with('#') || !s[1..].bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("Некорректный HEX-цвет '{raw}' (ожидается #RRGGBB)"));
    }
    Ok(s.to_ascii_uppercase())
}

pub fn validate_theme(theme: &mut PluginTheme) -> Result<(), String> {
    if theme.schema_version != THEME_SCHEMA_VERSION {
        return Err(format!(
            "Неподдерживаемая schema_version темы: {}",
            theme.schema_version
        ));
    }
    if theme.id.trim().is_empty() || theme.id.len() > 64 {
        return Err("Поле id темы должно содержать 1..64 символов".to_string());
    }
    if theme.name.trim().is_empty() || theme.name.chars().count() > 64 {
        return Err("Поле name темы должно содержать 1..64 символов".to_string());
    }
    let required = ["bg", "surface", "border", "text", "accent", "ok"];
    for req in required {
        if !theme.tokens.contains_key(req) {
            return Err(format!("В теме отсутствует обязательный токен '{req}'"));
        }
    }
    let mut normalized = BTreeMap::new();
    for (k, v) in &theme.tokens {
        if !k
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            return Err(format!("Некорректное имя токена темы: '{k}'"));
        }
        normalized.insert(k.clone(), validate_hex_color(v)?);
    }
    theme.tokens = normalized;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginLocale {
    pub locale: String,
    pub strings: BTreeMap<String, String>,
}

pub fn sanitize_locale(mut loc: PluginLocale) -> Result<PluginLocale, String> {
    let code = loc.locale.trim().to_ascii_lowercase();
    if code.len() < 2
        || code.len() > 16
        || !code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(format!("Некорректный код локали: '{}'", loc.locale));
    }
    loc.locale = code;
    loc.strings = loc
        .strings
        .into_iter()
        .take(512)
        .map(|(k, v)| {
            let clean_v: String = v.chars().filter(|c| !c.is_control()).take(256).collect();
            (k, clean_v)
        })
        .collect();
    Ok(loc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_recipes_with_priority_order() {
        let dir = std::env::temp_dir().join(format!("lm_plug_rec_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("D3D12")).unwrap();
        std::fs::write(dir.join("D3D12").join("D3D12Core.dll"), b"stub").unwrap();

        let builtin = vec![GameRecipe {
            schema_version: 1,
            id: "builtin".to_string(),
            matcher: RecipeMatch {
                steam_app_ids: vec!["5520870".to_string()],
                ..Default::default()
            },
            launch: RecipeLaunch {
                disable_overlay: Some(false),
                skip_iat_modules: vec!["D3D12Core.dll".to_string()],
                ..Default::default()
            },
            ..Default::default()
        }];
        let plugin = vec![GameRecipe {
            schema_version: 1,
            id: "plugin".to_string(),
            matcher: RecipeMatch {
                files_present: vec!["D3D12/D3D12Core.dll".to_string()],
                ..Default::default()
            },
            launch: RecipeLaunch {
                disable_overlay: Some(true),
                skip_iat_modules: vec!["DSTORAGE.dll".to_string()],
                ..Default::default()
            },
            bridge: RecipeBridge {
                abi_aliases: BTreeMap::from([(
                    "ISteamNetworkingSockets013".to_string(),
                    "ISteamNetworkingSockets012".to_string(),
                )]),
                ..Default::default()
            },
            ..Default::default()
        }];
        let player = GameRecipe {
            schema_version: 1,
            id: "player".to_string(),
            matcher: RecipeMatch::default(),
            launch: RecipeLaunch {
                extra_args: vec!["-force-d3d11".to_string()],
                ..Default::default()
            },
            ..Default::default()
        };

        let ctx = GameMatchContext {
            steam_app_id: Some("5520870"),
            exe_name: "Game.exe",
            engine: "Unity (IL2CPP)",
            game_dir: &dir,
        };
        let eff = merge_recipes(&builtin, &plugin, Some(&player), &ctx);
        assert_eq!(eff.disable_overlay, Some(true));
        assert_eq!(eff.extra_args, vec!["-force-d3d11".to_string()]);
        assert_eq!(eff.skip_iat_modules.len(), 2);
        assert_eq!(
            eff.abi_aliases
                .get("ISteamNetworkingSockets013")
                .map(String::as_str),
            Some("ISteamNetworkingSockets012")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validates_theme_hex_tokens() {
        let mut theme = PluginTheme {
            schema_version: 1,
            id: "nord".to_string(),
            name: "Nord".to_string(),
            tokens: BTreeMap::from([
                ("bg".to_string(), "#151922".to_string()),
                ("surface".to_string(), "#1c222e".to_string()),
                ("border".to_string(), "#303a4f".to_string()),
                ("text".to_string(), "#e6edf7".to_string()),
                ("accent".to_string(), "#5e9eff".to_string()),
                ("ok".to_string(), "#3fd18b".to_string()),
            ]),
        };
        assert!(validate_theme(&mut theme).is_ok());
        assert_eq!(theme.tokens["bg"], "#151922");

        theme.tokens.insert("accent".to_string(), "red".to_string());
        assert!(validate_theme(&mut theme).is_err());
    }
}
