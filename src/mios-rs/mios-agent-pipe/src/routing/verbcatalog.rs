// AI-hint: Loads the verb and recipe catalogs from mios.toml and the config database, and turns their rows into planner text and OpenAI tools.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/verbcatalog.py, src/mios-rs/mios-agent-pipe/src/routing/toolsurface.rs
use crate::app::{App, Part};
use serde_json::Value;
use std::sync::Arc;

/// The verb catalog the server started with, and what is derived from it.
pub struct VerbCatalog {
    /// `_VERB_CATALOG`: verb name to its row.
    pub verbs: Value,
    /// `_MODEL_NAME_TO_VERB`: model-facing name or hidden alias to verb name.
    pub model_name_to_verb: Value,
    /// `_VERB_ARG_SYNONYMS`: verb to argument to its list of aliases.
    pub verb_arg_synonyms: Value,
    /// `_VERB_CATALOG_RENDERED`: the planner's text for all verbs.
    pub rendered: String,
    problems: Vec<String>,
}

impl VerbCatalog {
    /// Err when the catalog did not load in fail mode, or names collide in strict mode. Call it once before serving.
    pub fn check(&self) -> Result<(), String> {
        if self.problems.is_empty() {
            return Ok(());
        }
        Err(self.problems.join("\n"))
    }
}

impl Part for VerbCatalog {
    fn build(app: &App) -> Self {
        todo!("port")
    }
}

/// The recipe catalog the server started with.
pub struct RecipeCatalog {
    /// `_RECIPE_CATALOG`: recipe name to its row.
    pub recipes: Value,
    /// `_RECIPE_CATALOG_RENDERED`: the planner's text for all recipes.
    pub rendered: String,
    problems: Vec<String>,
}

impl RecipeCatalog {
    /// Err when the catalog did not load in fail mode. Call it once before serving.
    pub fn check(&self) -> Result<(), String> {
        if self.problems.is_empty() {
            return Ok(());
        }
        Err(self.problems.join("\n"))
    }
}

impl Part for RecipeCatalog {
    fn build(app: &App) -> Self {
        todo!("port")
    }
}

/// Reads the catalog again. It blocks on files and the database: use `spawn_blocking` in async code.
/// Err only in fail mode.
pub fn load_verb_catalog(app: &App) -> Result<Value, String> {
    todo!("port")
}

/// Reads the recipes again from the configuration. Err only in fail mode.
pub fn load_recipe_catalog(app: &App) -> Result<Value, String> {
    todo!("port")
}

/// The planner's text for these verbs, rare ones included.
pub fn render_verb_catalog(cat: &Value) -> String {
    todo!("port")
}

/// The answer to "what are you": empty when there is no capability text.
pub fn identity_answer(app: &Arc<App>) -> String {
    todo!("port")
}

/// The verb behind a model-facing name; any other name comes back unchanged.
pub fn resolve_verb_key(app: &Arc<App>, name: &str) -> String {
    let catalog = app.part::<VerbCatalog>();
    if catalog.verbs.get(name).is_some() {
        return name.to_string();
    }
    let verb = catalog.model_name_to_verb.get(name).and_then(Value::as_str);
    verb.unwrap_or(name).to_string()
}

pub fn recipe_to_openai_tool(name: &str, cfg: &Value) -> Value {
    todo!("port")
}

pub fn verb_to_openai_tool(vname: &str, vcfg: &Value) -> Value {
    todo!("port")
}
