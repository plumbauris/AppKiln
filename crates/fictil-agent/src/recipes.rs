use crate::error::AgentError;
use crate::importer::validate_git_url;
use fictil_core::manifest::MANIFEST_SCHEMA_URL;
use fictil_core::{is_protected_manifest_env_key, validate_app_id, AppKind, FictilManifest};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

const CURATED_CATALOG_JSON: &str = include_str!("../../../recipes/curated/catalog.json");

const ALLOWED_LICENSES: &[&str] = &["MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "ISC"];
const ALLOWED_CATEGORIES: &[&str] = &["frontend_tool", "local_fullstack", "ai_web", "python_gui"];
const TRUSTED_CMD_STEMS: &[&str] = &["pnpm", "npm", "node", "uv", "python"];

const EMBEDDED_RECIPE_MANIFESTS: &[(&str, &str)] = &[
    (
        "omni-tools",
        include_str!("../../../recipes/curated/omni-tools/fictil.manifest.json"),
    ),
    (
        "mermaid-live-editor",
        include_str!("../../../recipes/curated/mermaid-live-editor/fictil.manifest.json"),
    ),
    (
        "excalidraw",
        include_str!("../../../recipes/curated/excalidraw/fictil.manifest.json"),
    ),
    (
        "regex-vis",
        include_str!("../../../recipes/curated/regex-vis/fictil.manifest.json"),
    ),
    (
        "svgomg",
        include_str!("../../../recipes/curated/svgomg/fictil.manifest.json"),
    ),
    (
        "icones",
        include_str!("../../../recipes/curated/icones/fictil.manifest.json"),
    ),
    (
        "flatnotes",
        include_str!("../../../recipes/curated/flatnotes/fictil.manifest.json"),
    ),
    (
        "datasette",
        include_str!("../../../recipes/curated/datasette/fictil.manifest.json"),
    ),
    (
        "sqlite-web",
        include_str!("../../../recipes/curated/sqlite-web/fictil.manifest.json"),
    ),
    (
        "nextchat",
        include_str!("../../../recipes/curated/nextchat/fictil.manifest.json"),
    ),
    (
        "streamlit-llm-examples",
        include_str!("../../../recipes/curated/streamlit-llm-examples/fictil.manifest.json"),
    ),
    (
        "customtkinter-showcase",
        include_str!("../../../recipes/curated/customtkinter-showcase/fictil.manifest.json"),
    ),
    (
        "ttkbootstrap-showcase",
        include_str!("../../../recipes/curated/ttkbootstrap-showcase/fictil.manifest.json"),
    ),
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CuratedRecipeInfo {
    pub id: String,
    pub name_zh: String,
    pub name_en: String,
    pub description_zh: String,
    pub description_en: String,
    pub category: String,
    pub kind: AppKind,
    pub stack: Vec<String>,
    pub license: String,
    pub repo_url: String,
    pub requires_secrets: bool,
    pub supports_byok_proxy: bool,
    pub supports_static_build: bool,
}

/// Parses and validates a curated recipe catalog JSON payload, stripping an
/// optional leading UTF-8 BOM (`\u{feff}`).
pub fn parse_catalog_json(raw: &str) -> Result<Vec<CuratedRecipeInfo>, AgentError> {
    let stripped = raw.trim_start_matches('\u{feff}');
    let recipes: Vec<CuratedRecipeInfo> = serde_json::from_str(stripped)
        .map_err(|e| AgentError::InvalidConfig(format!("invalid recipe catalog JSON: {e}")))?;

    let mut seen_ids = HashSet::with_capacity(recipes.len());
    for recipe in &recipes {
        validate_app_id(&recipe.id).map_err(|e| {
            AgentError::InvalidConfig(format!("invalid recipe id '{}': {e}", recipe.id))
        })?;
        if !seen_ids.insert(recipe.id.as_str()) {
            return Err(AgentError::InvalidConfig(format!(
                "duplicate recipe id in catalog: '{}'",
                recipe.id
            )));
        }
        if recipe.name_zh.trim().is_empty()
            || recipe.name_en.trim().is_empty()
            || recipe.description_zh.trim().is_empty()
            || recipe.description_en.trim().is_empty()
        {
            return Err(AgentError::InvalidConfig(format!(
                "recipe '{}' must provide non-empty bilingual names and descriptions",
                recipe.id
            )));
        }
        if recipe.stack.is_empty() || recipe.stack.iter().any(|s| s.trim().is_empty()) {
            return Err(AgentError::InvalidConfig(format!(
                "recipe '{}' must declare a non-empty stack list",
                recipe.id
            )));
        }
        if !ALLOWED_CATEGORIES.contains(&recipe.category.as_str()) {
            return Err(AgentError::InvalidConfig(format!(
                "recipe '{}' uses unsupported category '{}'",
                recipe.id, recipe.category
            )));
        }
        if !ALLOWED_LICENSES.contains(&recipe.license.as_str()) {
            return Err(AgentError::InvalidConfig(format!(
                "recipe '{}' uses disallowed license '{}'; permitted SPDX licenses: {}",
                recipe.id,
                recipe.license,
                ALLOWED_LICENSES.join(", ")
            )));
        }
        if !recipe.repo_url.starts_with("https://github.com/") {
            return Err(AgentError::InvalidConfig(format!(
                "recipe '{}' repo_url must start with 'https://github.com/': {}",
                recipe.id, recipe.repo_url
            )));
        }
        validate_git_url(&recipe.repo_url)?;
    }

    Ok(recipes)
}

pub fn list_curated_recipes() -> Vec<CuratedRecipeInfo> {
    parse_catalog_json(CURATED_CATALOG_JSON)
        .expect("embedded curated recipe catalog must be valid")
}

pub fn find_curated_recipe(recipe_id: &str) -> Result<(CuratedRecipeInfo, FictilManifest), AgentError> {
    let id = recipe_id.trim();
    if id.is_empty() {
        return Err(AgentError::InvalidConfig(
            "recipe_id must not be empty".into(),
        ));
    }
    let catalog = parse_catalog_json(CURATED_CATALOG_JSON)?;
    let info = catalog
        .into_iter()
        .find(|r| r.id == id)
        .ok_or_else(|| AgentError::InvalidConfig(format!("unknown curated recipe: {id}")))?;
    let (_, manifest_raw) = EMBEDDED_RECIPE_MANIFESTS
        .iter()
        .find(|(embedded_id, _)| *embedded_id == id)
        .ok_or_else(|| {
            AgentError::InvalidConfig(format!("missing embedded manifest for curated recipe: {id}"))
        })?;
    let manifest = parse_and_validate_recipe_manifest(&info, manifest_raw)?;
    Ok((info, manifest))
}

fn parse_and_validate_recipe_manifest(
    recipe: &CuratedRecipeInfo,
    raw: &str,
) -> Result<FictilManifest, AgentError> {
    let manifest: FictilManifest = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .map_err(|e| {
            AgentError::ToolExecution(format!(
                "embedded manifest for recipe '{}' is invalid JSON: {e}",
                recipe.id
            ))
        })?;
    manifest.validate().map_err(|e| {
        AgentError::ToolExecution(format!(
            "embedded manifest for recipe '{}' failed validation: {e}",
            recipe.id
        ))
    })?;
    if manifest.schema != MANIFEST_SCHEMA_URL {
        return Err(AgentError::ToolExecution(format!(
            "embedded manifest for recipe '{}' uses unexpected $schema '{}'",
            recipe.id, manifest.schema
        )));
    }
    for (idx, step) in manifest.setup.iter().enumerate() {
        validate_trusted_cmd(&recipe.id, &format!("setup[{idx}]"), &step.cmd)?;
        validate_safe_env(&recipe.id, &format!("setup[{idx}].env"), &step.env)?;
    }
    validate_trusted_cmd(&recipe.id, "start", &manifest.start.cmd)?;
    validate_safe_env(&recipe.id, "start.env", &manifest.start.env)?;
    if let Some(build) = &manifest.build {
        validate_trusted_cmd(&recipe.id, "build", &build.cmd)?;
    }
    Ok(manifest)
}

fn validate_trusted_cmd(recipe_id: &str, label: &str, cmd: &str) -> Result<(), AgentError> {
    let stem = cmd.trim().to_ascii_lowercase();
    if !TRUSTED_CMD_STEMS.contains(&stem.as_str()) {
        return Err(AgentError::PolicyDenied(format!(
            "recipe '{recipe_id}' {label} uses untrusted command '{cmd}'"
        )));
    }
    Ok(())
}

fn validate_safe_env(
    recipe_id: &str,
    label: &str,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<(), AgentError> {
    for key in env.keys() {
        if is_protected_manifest_env_key(key) {
            return Err(AgentError::PolicyDenied(format!(
                "recipe '{recipe_id}' {label} must not set protected env key '{key}'"
            )));
        }
    }
    Ok(())
}
