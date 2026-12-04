//! Aggregated contribution registry across all loaded extensions (`M2.4`).
//!
//! Exposes every VS Code manifest contribution point with its owning extension ID
//! and resolved root directory so `rustcode-workbench`, `rustcode-platform`, and
//! `rustcode-app` can wire them cleanly without re-parsing `package.json`.

use super::{
    glob_match_path, AuthenticationContribution, BreakpointContribution, ColorContribution,
    ContributedCommand, CustomEditorContribution, DebuggerContribution, ExtensionLoader,
    GrammarContribution, IconThemeContribution, JsonValidationRegistry, KeybindingContribution,
    LanguageContribution, LoadedExtension, LocalizationContribution, MenuContribution,
    NotebookContribution, NotebookPreloadContribution, NotebookRendererContribution,
    ProductIconThemeContribution, ResourceLabelFormatterContribution,
    SemanticTokenModifierContribution, SemanticTokenScopeContribution,
    SemanticTokenTypeContribution, SnippetContribution, SubmenuContribution,
    TaskDefinitionContribution, TerminalProfileContribution, ThemeContribution,
    TypeScriptServerPluginContribution, ViewContainerContribution, ViewContribution,
    ViewWelcomeContribution, WalkthroughContribution,
};
use crate::tasks::{ProblemMatcherContribution, ProblemPattern};
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// A single manifest contribution annotated with its owning extension metadata.
#[derive(Debug, Clone)]
pub struct ContributedItem<T> {
    pub extension_id: String,
    pub extension_root: PathBuf,
    pub contribution: T,
}

impl<T> ContributedItem<T> {
    pub fn new(extension_id: impl Into<String>, extension_root: PathBuf, contribution: T) -> Self {
        Self {
            extension_id: extension_id.into(),
            extension_root,
            contribution,
        }
    }

    /// Resolve a relative asset path declared inside the extension manifest safely against `extension_root`.
    pub fn resolve_asset_path(&self, rel_path: &str) -> Option<PathBuf> {
        resolve_safe_relative_path(&self.extension_root, rel_path)
    }
}

fn resolve_safe_relative_path(root: &Path, rel: &str) -> Option<PathBuf> {
    let trimmed = rel.trim().trim_start_matches("./").trim_start_matches(".\\");
    if trimmed.is_empty() {
        return None;
    }
    let candidate = Path::new(trimmed);
    if candidate.is_absolute()
        || candidate
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    Some(root.join(candidate))
}

/// Complete registry aggregating all parsed `contributes.*` sections across loaded extensions.
#[derive(Debug, Clone, Default)]
pub struct ExtensionContributionRegistry {
    commands: Vec<ContributedItem<ContributedCommand>>,
    languages: Vec<ContributedItem<LanguageContribution>>,
    grammars: Vec<ContributedItem<GrammarContribution>>,
    themes: Vec<ContributedItem<ThemeContribution>>,
    icon_themes: Vec<ContributedItem<IconThemeContribution>>,
    product_icon_themes: Vec<ContributedItem<ProductIconThemeContribution>>,
    keybindings: Vec<ContributedItem<KeybindingContribution>>,
    configuration_schemas: Vec<ContributedItem<Value>>,
    configuration_property_defaults: HashMap<String, Value>,
    configuration_defaults: Vec<ContributedItem<Value>>,
    views: HashMap<String, Vec<ContributedItem<ViewContribution>>>,
    views_containers: HashMap<String, Vec<ContributedItem<ViewContainerContribution>>>,
    views_welcome: Vec<ContributedItem<ViewWelcomeContribution>>,
    debuggers: Vec<ContributedItem<DebuggerContribution>>,
    task_definitions: Vec<ContributedItem<TaskDefinitionContribution>>,
    authentication: Vec<ContributedItem<AuthenticationContribution>>,
    custom_editors: Vec<ContributedItem<CustomEditorContribution>>,
    snippets: Vec<ContributedItem<SnippetContribution>>,
    menus: HashMap<String, Vec<ContributedItem<MenuContribution>>>,
    submenus: Vec<ContributedItem<SubmenuContribution>>,
    json_validation: JsonValidationRegistry,
    problem_matchers: Vec<ContributedItem<ProblemMatcherContribution>>,
    problem_patterns: Vec<ContributedItem<ProblemPattern>>,
    colors: Vec<ContributedItem<ColorContribution>>,
    breakpoints: Vec<ContributedItem<BreakpointContribution>>,
    notebooks: Vec<ContributedItem<NotebookContribution>>,
    notebook_renderers: Vec<ContributedItem<NotebookRendererContribution>>,
    notebook_preloads: Vec<ContributedItem<NotebookPreloadContribution>>,
    semantic_token_types: Vec<ContributedItem<SemanticTokenTypeContribution>>,
    semantic_token_modifiers: Vec<ContributedItem<SemanticTokenModifierContribution>>,
    semantic_token_scopes: Vec<ContributedItem<SemanticTokenScopeContribution>>,
    typescript_server_plugins: Vec<ContributedItem<TypeScriptServerPluginContribution>>,
    markdown_it_plugin_extensions: Vec<String>,
    markdown_preview_styles: Vec<ContributedItem<PathBuf>>,
    markdown_preview_scripts: Vec<ContributedItem<PathBuf>>,
    terminal_profiles: Vec<ContributedItem<TerminalProfileContribution>>,
    walkthroughs: Vec<ContributedItem<WalkthroughContribution>>,
    resource_label_formatters: Vec<ContributedItem<ResourceLabelFormatterContribution>>,
    html_custom_data: Vec<ContributedItem<PathBuf>>,
    css_custom_data: Vec<ContributedItem<PathBuf>>,
    localizations: Vec<ContributedItem<LocalizationContribution>>,
    l10n_dirs: HashMap<String, PathBuf>,
}

impl ExtensionContributionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_loader(loader: &ExtensionLoader) -> Self {
        let mut reg = Self::new();
        for ext in loader.loaded_extensions() {
            reg.register_extension(ext);
        }
        reg
    }

    /// Register all manifest contributions from `ext`.
    pub fn register_extension(&mut self, ext: &LoadedExtension) {
        let ext_id = ext.id();
        let root = ext.root_dir.clone();

        if let Some(l10n_rel) = ext.manifest.l10n.as_deref() {
            if let Some(resolved) = resolve_safe_relative_path(&root, l10n_rel) {
                self.l10n_dirs.insert(ext_id.to_ascii_lowercase(), resolved);
            }
        }

        let Some(c) = ext.manifest.contributes.as_ref() else {
            return;
        };

        if let Some(cmds) = c.commands.as_ref() {
            for cmd in cmds {
                self.commands
                    .push(ContributedItem::new(&ext_id, root.clone(), cmd.clone()));
            }
        }
        if let Some(langs) = c.languages.as_ref() {
            for lang in langs {
                self.languages
                    .push(ContributedItem::new(&ext_id, root.clone(), lang.clone()));
            }
        }
        if let Some(grammars) = c.grammars.as_ref() {
            for g in grammars {
                self.grammars
                    .push(ContributedItem::new(&ext_id, root.clone(), g.clone()));
            }
        }
        if let Some(themes) = c.themes.as_ref() {
            for t in themes {
                self.themes
                    .push(ContributedItem::new(&ext_id, root.clone(), t.clone()));
            }
        }
        if let Some(icons) = c.icon_themes.as_ref() {
            for i in icons {
                self.icon_themes
                    .push(ContributedItem::new(&ext_id, root.clone(), i.clone()));
            }
        }
        if let Some(picons) = c.product_icon_themes.as_ref() {
            for i in picons {
                self.product_icon_themes
                    .push(ContributedItem::new(&ext_id, root.clone(), i.clone()));
            }
        }
        if let Some(kbs) = c.keybindings.as_ref() {
            for kb in kbs {
                self.keybindings
                    .push(ContributedItem::new(&ext_id, root.clone(), kb.clone()));
            }
        }
        if let Some(cfg) = c.configuration.as_ref() {
            self.configuration_schemas
                .push(ContributedItem::new(&ext_id, root.clone(), cfg.clone()));
            extract_configuration_property_defaults(cfg, &mut self.configuration_property_defaults);
        }
        if let Some(cfg_defaults) = c.configuration_defaults.as_ref() {
            self.configuration_defaults.push(ContributedItem::new(
                &ext_id,
                root.clone(),
                cfg_defaults.clone(),
            ));
        }
        if let Some(views_map) = c.views.as_ref() {
            for (container, list) in views_map {
                let entry = self.views.entry(container.clone()).or_default();
                for v in list {
                    entry.push(ContributedItem::new(&ext_id, root.clone(), v.clone()));
                }
            }
        }
        if let Some(vc_map) = c.views_containers.as_ref() {
            for (location, list) in vc_map {
                let entry = self.views_containers.entry(location.clone()).or_default();
                for vc in list {
                    entry.push(ContributedItem::new(&ext_id, root.clone(), vc.clone()));
                }
            }
        }
        if let Some(welcomes) = c.views_welcome.as_ref() {
            for w in welcomes {
                self.views_welcome
                    .push(ContributedItem::new(&ext_id, root.clone(), w.clone()));
            }
        }
        if let Some(debuggers) = c.debuggers.as_ref() {
            for d in debuggers {
                self.debuggers
                    .push(ContributedItem::new(&ext_id, root.clone(), d.clone()));
            }
        }
        if let Some(tasks) = c.task_definitions.as_ref() {
            for t in tasks {
                self.task_definitions
                    .push(ContributedItem::new(&ext_id, root.clone(), t.clone()));
            }
        }
        if let Some(auths) = c.authentication.as_ref() {
            for a in auths {
                self.authentication
                    .push(ContributedItem::new(&ext_id, root.clone(), a.clone()));
            }
        }
        for ce in &c.custom_editors {
            self.custom_editors
                .push(ContributedItem::new(&ext_id, root.clone(), ce.clone()));
        }
        if let Some(snippets) = c.snippets.as_ref() {
            for s in snippets {
                self.snippets
                    .push(ContributedItem::new(&ext_id, root.clone(), s.clone()));
            }
        }
        if let Some(menus_map) = c.menus.as_ref() {
            for (loc, list) in menus_map {
                let entry = self.menus.entry(loc.clone()).or_default();
                for m in list {
                    entry.push(ContributedItem::new(&ext_id, root.clone(), m.clone()));
                }
            }
        }
        if let Some(submenus) = c.submenus.as_ref() {
            for s in submenus {
                self.submenus
                    .push(ContributedItem::new(&ext_id, root.clone(), s.clone()));
            }
        }
        if let Some(jvs) = c.json_validation.as_ref() {
            for jv in jvs {
                let _ = self.json_validation.register(&ext_id, &root, jv);
            }
        }
        if let Some(pms) = c.problem_matchers.as_ref() {
            for pm in pms {
                self.problem_matchers
                    .push(ContributedItem::new(&ext_id, root.clone(), pm.clone()));
            }
        }
        if let Some(pps) = c.problem_patterns.as_ref() {
            for pp in pps {
                self.problem_patterns
                    .push(ContributedItem::new(&ext_id, root.clone(), pp.clone()));
            }
        }
        if let Some(colors) = c.colors.as_ref() {
            for col in colors {
                self.colors
                    .push(ContributedItem::new(&ext_id, root.clone(), col.clone()));
            }
        }
        if let Some(bps) = c.breakpoints.as_ref() {
            for bp in bps {
                self.breakpoints
                    .push(ContributedItem::new(&ext_id, root.clone(), bp.clone()));
            }
        }
        if let Some(nbs) = c.notebooks.as_ref() {
            for nb in nbs {
                self.notebooks
                    .push(ContributedItem::new(&ext_id, root.clone(), nb.clone()));
            }
        }
        if let Some(renderers) = c.notebook_renderer.as_ref() {
            for r in renderers {
                self.notebook_renderers
                    .push(ContributedItem::new(&ext_id, root.clone(), r.clone()));
            }
        }
        if let Some(preloads) = c.notebook_preload.as_ref() {
            for p in preloads {
                self.notebook_preloads
                    .push(ContributedItem::new(&ext_id, root.clone(), p.clone()));
            }
        }
        if let Some(stt) = c.semantic_token_types.as_ref() {
            for item in stt {
                self.semantic_token_types
                    .push(ContributedItem::new(&ext_id, root.clone(), item.clone()));
            }
        }
        if let Some(stm) = c.semantic_token_modifiers.as_ref() {
            for item in stm {
                self.semantic_token_modifiers
                    .push(ContributedItem::new(&ext_id, root.clone(), item.clone()));
            }
        }
        if let Some(sts) = c.semantic_token_scopes.as_ref() {
            for item in sts {
                self.semantic_token_scopes
                    .push(ContributedItem::new(&ext_id, root.clone(), item.clone()));
            }
        }
        if let Some(plugins) = c.typescript_server_plugins.as_ref() {
            for p in plugins {
                self.typescript_server_plugins
                    .push(ContributedItem::new(&ext_id, root.clone(), p.clone()));
            }
        }
        if c.markdown_it_plugins == Some(true)
            && !self
                .markdown_it_plugin_extensions
                .iter()
                .any(|id| id.eq_ignore_ascii_case(&ext_id))
        {
            self.markdown_it_plugin_extensions.push(ext_id.clone());
        }
        if let Some(styles) = c.markdown_preview_styles.as_ref() {
            for rel in styles {
                if let Some(p) = resolve_safe_relative_path(&root, rel) {
                    self.markdown_preview_styles
                        .push(ContributedItem::new(&ext_id, root.clone(), p));
                }
            }
        }
        if let Some(scripts) = c.markdown_preview_scripts.as_ref() {
            for rel in scripts {
                if let Some(p) = resolve_safe_relative_path(&root, rel) {
                    self.markdown_preview_scripts
                        .push(ContributedItem::new(&ext_id, root.clone(), p));
                }
            }
        }
        if let Some(term) = c.terminal.as_ref() {
            for profile in &term.profiles {
                self.terminal_profiles
                    .push(ContributedItem::new(&ext_id, root.clone(), profile.clone()));
            }
        }
        if let Some(wts) = c.walkthroughs.as_ref() {
            for wt in wts {
                self.walkthroughs
                    .push(ContributedItem::new(&ext_id, root.clone(), wt.clone()));
            }
        }
        if let Some(rlfs) = c.resource_label_formatters.as_ref() {
            for rlf in rlfs {
                self.resource_label_formatters
                    .push(ContributedItem::new(&ext_id, root.clone(), rlf.clone()));
            }
        }
        if let Some(hcd) = c.html_custom_data.as_ref() {
            for rel in hcd {
                if let Some(p) = resolve_safe_relative_path(&root, rel) {
                    self.html_custom_data
                        .push(ContributedItem::new(&ext_id, root.clone(), p));
                }
            }
        }
        if let Some(ccd) = c.css_custom_data.as_ref() {
            for rel in ccd {
                if let Some(p) = resolve_safe_relative_path(&root, rel) {
                    self.css_custom_data
                        .push(ContributedItem::new(&ext_id, root.clone(), p));
                }
            }
        }
        if let Some(locs) = c.localizations.as_ref() {
            for l in locs {
                self.localizations
                    .push(ContributedItem::new(&ext_id, root.clone(), l.clone()));
            }
        }
    }

    /// Remove all contributions owned by `extension_id`.
    pub fn remove_extension(&mut self, extension_id: &str) {
        let keep = |id: &str| !id.eq_ignore_ascii_case(extension_id);
        self.commands.retain(|i| keep(&i.extension_id));
        self.languages.retain(|i| keep(&i.extension_id));
        self.grammars.retain(|i| keep(&i.extension_id));
        self.themes.retain(|i| keep(&i.extension_id));
        self.icon_themes.retain(|i| keep(&i.extension_id));
        self.product_icon_themes.retain(|i| keep(&i.extension_id));
        self.keybindings.retain(|i| keep(&i.extension_id));
        self.configuration_schemas.retain(|i| keep(&i.extension_id));
        self.configuration_property_defaults.clear();
        for schema in &self.configuration_schemas {
            extract_configuration_property_defaults(
                &schema.contribution,
                &mut self.configuration_property_defaults,
            );
        }
        self.configuration_defaults.retain(|i| keep(&i.extension_id));
        for list in self.views.values_mut() {
            list.retain(|i| keep(&i.extension_id));
        }
        for list in self.views_containers.values_mut() {
            list.retain(|i| keep(&i.extension_id));
        }
        self.views_welcome.retain(|i| keep(&i.extension_id));
        self.debuggers.retain(|i| keep(&i.extension_id));
        self.task_definitions.retain(|i| keep(&i.extension_id));
        self.authentication.retain(|i| keep(&i.extension_id));
        self.custom_editors.retain(|i| keep(&i.extension_id));
        self.snippets.retain(|i| keep(&i.extension_id));
        for list in self.menus.values_mut() {
            list.retain(|i| keep(&i.extension_id));
        }
        self.submenus.retain(|i| keep(&i.extension_id));
        self.json_validation.remove_extension(extension_id);
        self.problem_matchers.retain(|i| keep(&i.extension_id));
        self.problem_patterns.retain(|i| keep(&i.extension_id));
        self.colors.retain(|i| keep(&i.extension_id));
        self.breakpoints.retain(|i| keep(&i.extension_id));
        self.notebooks.retain(|i| keep(&i.extension_id));
        self.notebook_renderers.retain(|i| keep(&i.extension_id));
        self.notebook_preloads.retain(|i| keep(&i.extension_id));
        self.semantic_token_types.retain(|i| keep(&i.extension_id));
        self.semantic_token_modifiers
            .retain(|i| keep(&i.extension_id));
        self.semantic_token_scopes.retain(|i| keep(&i.extension_id));
        self.typescript_server_plugins
            .retain(|i| keep(&i.extension_id));
        self.markdown_it_plugin_extensions.retain(|id| keep(id));
        self.markdown_preview_styles
            .retain(|i| keep(&i.extension_id));
        self.markdown_preview_scripts
            .retain(|i| keep(&i.extension_id));
        self.terminal_profiles.retain(|i| keep(&i.extension_id));
        self.walkthroughs.retain(|i| keep(&i.extension_id));
        self.resource_label_formatters
            .retain(|i| keep(&i.extension_id));
        self.html_custom_data.retain(|i| keep(&i.extension_id));
        self.css_custom_data.retain(|i| keep(&i.extension_id));
        self.localizations.retain(|i| keep(&i.extension_id));
        self.l10n_dirs.remove(&extension_id.to_ascii_lowercase());
    }

    // -------------------------------------------------------------------------
    // Typed Accessors for Wave 2 Workbench / Platform / App Wiring
    // -------------------------------------------------------------------------

    pub fn commands(&self) -> &[ContributedItem<ContributedCommand>] {
        &self.commands
    }

    pub fn command(&self, command_id: &str) -> Option<&ContributedItem<ContributedCommand>> {
        self.commands
            .iter()
            .find(|c| c.contribution.command == command_id)
    }

    pub fn extension_for_command(&self, command_id: &str) -> Option<&str> {
        self.command(command_id).map(|c| c.extension_id.as_str())
    }

    pub fn languages(&self) -> &[ContributedItem<LanguageContribution>] {
        &self.languages
    }

    pub fn all_language_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        for item in &self.languages {
            let id = item.contribution.id.trim();
            if !id.is_empty() && !ids.iter().any(|existing: &String| existing == id) {
                ids.push(id.to_string());
            }
        }
        ids
    }

    /// Detect the contributed language ID for a file path/name and optional first line.
    /// Precedence matches VS Code: exact `filenames`, then `filenamePatterns`, then `extensions`,
    /// then `firstLine` regex.
    pub fn language_for_file(&self, path_or_name: &str, first_line: Option<&str>) -> Option<&str> {
        let normalized = path_or_name.replace('\\', "/");
        let file_name = normalized.rsplit('/').next().unwrap_or(&normalized);

        // 1. Exact filename match
        for item in &self.languages {
            if item
                .contribution
                .filenames
                .iter()
                .any(|f| f == file_name || f.eq_ignore_ascii_case(file_name))
            {
                return Some(item.contribution.id.as_str());
            }
        }
        // 2. Filename pattern match
        for item in &self.languages {
            if item
                .contribution
                .filename_patterns
                .iter()
                .any(|pat| glob_match_path(pat, &normalized))
            {
                return Some(item.contribution.id.as_str());
            }
        }
        // 3. Extension match (longest suffix match wins)
        let mut best_ext: Option<(usize, &str)> = None;
        let lower_name = file_name.to_ascii_lowercase();
        for item in &self.languages {
            for ext in &item.contribution.extensions {
                let norm_ext = if ext.starts_with('.') {
                    ext.to_ascii_lowercase()
                } else {
                    format!(".{}", ext.to_ascii_lowercase())
                };
                if lower_name.ends_with(&norm_ext) {
                    let len = norm_ext.len();
                    if best_ext.is_none_or(|(best_len, _)| len > best_len) {
                        best_ext = Some((len, item.contribution.id.as_str()));
                    }
                }
            }
        }
        if let Some((_, lang)) = best_ext {
            return Some(lang);
        }
        // 4. firstLine regex match
        if let Some(line) = first_line {
            for item in &self.languages {
                if let Some(pattern) = item.contribution.first_line.as_deref() {
                    if let Ok(re) = Regex::new(pattern) {
                        if re.is_match(line) {
                            return Some(item.contribution.id.as_str());
                        }
                    }
                }
            }
        }
        None
    }

    pub fn grammars(&self) -> &[ContributedItem<GrammarContribution>] {
        &self.grammars
    }

    pub fn grammar_for_language(&self, lang: &str) -> Option<&ContributedItem<GrammarContribution>> {
        self.grammars
            .iter()
            .find(|g| g.contribution.language.eq_ignore_ascii_case(lang))
    }

    pub fn grammar_for_scope(&self, scope: &str) -> Option<&ContributedItem<GrammarContribution>> {
        self.grammars
            .iter()
            .find(|g| g.contribution.scope_name.as_deref() == Some(scope))
    }

    pub fn themes(&self) -> &[ContributedItem<ThemeContribution>] {
        &self.themes
    }

    pub fn icon_themes(&self) -> &[ContributedItem<IconThemeContribution>] {
        &self.icon_themes
    }

    pub fn product_icon_themes(&self) -> &[ContributedItem<ProductIconThemeContribution>] {
        &self.product_icon_themes
    }

    pub fn keybindings(&self) -> &[ContributedItem<KeybindingContribution>] {
        &self.keybindings
    }

    pub fn keybindings_for_command(
        &self,
        command_id: &str,
    ) -> Vec<&ContributedItem<KeybindingContribution>> {
        self.keybindings
            .iter()
            .filter(|kb| kb.contribution.command == command_id)
            .collect()
    }

    pub fn configuration_schemas(&self) -> &[ContributedItem<Value>] {
        &self.configuration_schemas
    }

    /// Flat map of `<settingKey> -> <defaultValue>` extracted from all `contributes.configuration` schemas.
    pub fn configuration_property_defaults(&self) -> &HashMap<String, Value> {
        &self.configuration_property_defaults
    }

    /// Raw `contributes.configurationDefaults` objects contributed by extensions.
    pub fn configuration_defaults(&self) -> &[ContributedItem<Value>] {
        &self.configuration_defaults
    }

    /// Merged `contributes.configurationDefaults` map (shallow-merging nested language blocks `[lang]`).
    pub fn merged_configuration_defaults(&self) -> Map<String, Value> {
        let mut merged = Map::new();
        for item in &self.configuration_defaults {
            if let Some(obj) = item.contribution.as_object() {
                for (k, v) in obj {
                    if let (Some(Value::Object(existing)), Value::Object(incoming)) =
                        (merged.get_mut(k), v)
                    {
                        for (ik, iv) in incoming {
                            existing.insert(ik.clone(), iv.clone());
                        }
                    } else {
                        merged.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        merged
    }

    pub fn views(&self) -> &HashMap<String, Vec<ContributedItem<ViewContribution>>> {
        &self.views
    }

    pub fn views_for_container(
        &self,
        container_id: &str,
    ) -> &[ContributedItem<ViewContribution>] {
        self.views
            .get(container_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn views_containers(
        &self,
    ) -> &HashMap<String, Vec<ContributedItem<ViewContainerContribution>>> {
        &self.views_containers
    }

    pub fn views_welcome(&self) -> &[ContributedItem<ViewWelcomeContribution>] {
        &self.views_welcome
    }

    pub fn debuggers(&self) -> &[ContributedItem<DebuggerContribution>] {
        &self.debuggers
    }

    pub fn debugger_by_type(
        &self,
        debugger_type: &str,
    ) -> Option<&ContributedItem<DebuggerContribution>> {
        self.debuggers
            .iter()
            .find(|d| d.contribution.debugger_type == debugger_type)
    }

    pub fn task_definitions(&self) -> &[ContributedItem<TaskDefinitionContribution>] {
        &self.task_definitions
    }

    pub fn authentication(&self) -> &[ContributedItem<AuthenticationContribution>] {
        &self.authentication
    }

    pub fn custom_editors(&self) -> &[ContributedItem<CustomEditorContribution>] {
        &self.custom_editors
    }

    pub fn custom_editors_for_uri(
        &self,
        uri_or_path: &str,
    ) -> Vec<&ContributedItem<CustomEditorContribution>> {
        self.custom_editors
            .iter()
            .filter(|ce| ce.contribution.matches_uri(uri_or_path))
            .collect()
    }

    pub fn snippets(&self) -> &[ContributedItem<SnippetContribution>] {
        &self.snippets
    }

    pub fn snippets_for_language(&self, lang: &str) -> Vec<&ContributedItem<SnippetContribution>> {
        self.snippets
            .iter()
            .filter(|s| s.contribution.language.eq_ignore_ascii_case(lang))
            .collect()
    }

    pub fn menus(&self) -> &HashMap<String, Vec<ContributedItem<MenuContribution>>> {
        &self.menus
    }

    pub fn menus_for_location(&self, location: &str) -> &[ContributedItem<MenuContribution>] {
        self.menus
            .get(location)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn submenus(&self) -> &[ContributedItem<SubmenuContribution>] {
        &self.submenus
    }

    pub fn json_validation(&self) -> &JsonValidationRegistry {
        &self.json_validation
    }

    pub fn problem_matchers(&self) -> &[ContributedItem<ProblemMatcherContribution>] {
        &self.problem_matchers
    }

    pub fn problem_patterns(&self) -> &[ContributedItem<ProblemPattern>] {
        &self.problem_patterns
    }

    pub fn colors(&self) -> &[ContributedItem<ColorContribution>] {
        &self.colors
    }

    pub fn breakpoints(&self) -> &[ContributedItem<BreakpointContribution>] {
        &self.breakpoints
    }

    pub fn supports_breakpoints_for_language(&self, language_id: &str) -> bool {
        self.breakpoints
            .iter()
            .any(|bp| bp.contribution.language.eq_ignore_ascii_case(language_id))
    }

    pub fn notebooks(&self) -> &[ContributedItem<NotebookContribution>] {
        &self.notebooks
    }

    pub fn notebooks_for_path(
        &self,
        path: &str,
    ) -> Vec<&ContributedItem<NotebookContribution>> {
        self.notebooks
            .iter()
            .filter(|nb| nb.contribution.matches_path(path))
            .collect()
    }

    pub fn notebook_renderers(&self) -> &[ContributedItem<NotebookRendererContribution>] {
        &self.notebook_renderers
    }

    pub fn notebook_renderers_for_mime(
        &self,
        mime: &str,
    ) -> Vec<&ContributedItem<NotebookRendererContribution>> {
        self.notebook_renderers
            .iter()
            .filter(|r| {
                r.contribution
                    .mime_types
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case(mime))
            })
            .collect()
    }

    pub fn notebook_preloads(&self) -> &[ContributedItem<NotebookPreloadContribution>] {
        &self.notebook_preloads
    }

    pub fn semantic_token_types(&self) -> &[ContributedItem<SemanticTokenTypeContribution>] {
        &self.semantic_token_types
    }

    pub fn semantic_token_modifiers(&self) -> &[ContributedItem<SemanticTokenModifierContribution>] {
        &self.semantic_token_modifiers
    }

    pub fn semantic_token_scopes(&self) -> &[ContributedItem<SemanticTokenScopeContribution>] {
        &self.semantic_token_scopes
    }

    pub fn typescript_server_plugins(
        &self,
    ) -> &[ContributedItem<TypeScriptServerPluginContribution>] {
        &self.typescript_server_plugins
    }

    pub fn markdown_it_plugin_extensions(&self) -> &[String] {
        &self.markdown_it_plugin_extensions
    }

    pub fn markdown_preview_styles(&self) -> &[ContributedItem<PathBuf>] {
        &self.markdown_preview_styles
    }

    pub fn markdown_preview_scripts(&self) -> &[ContributedItem<PathBuf>] {
        &self.markdown_preview_scripts
    }

    pub fn terminal_profiles(&self) -> &[ContributedItem<TerminalProfileContribution>] {
        &self.terminal_profiles
    }

    pub fn walkthroughs(&self) -> &[ContributedItem<WalkthroughContribution>] {
        &self.walkthroughs
    }

    pub fn resource_label_formatters(
        &self,
    ) -> &[ContributedItem<ResourceLabelFormatterContribution>] {
        &self.resource_label_formatters
    }

    pub fn html_custom_data(&self) -> &[ContributedItem<PathBuf>] {
        &self.html_custom_data
    }

    pub fn css_custom_data(&self) -> &[ContributedItem<PathBuf>] {
        &self.css_custom_data
    }

    pub fn localizations(&self) -> &[ContributedItem<LocalizationContribution>] {
        &self.localizations
    }

    /// Resolve the best matching `bundle.l10n[.<locale>].json` file for `extension_id` and `locale`.
    pub fn l10n_bundle_path(&self, extension_id: &str, locale: &str) -> Option<PathBuf> {
        let dir = self.l10n_dirs.get(&extension_id.to_ascii_lowercase())?;
        if !dir.is_dir() {
            return None;
        }
        for loc in rustcode_platform::i18n::locale_fallback_chain(locale) {
            let candidate = dir.join(format!("bundle.l10n.{loc}.json"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        let default_bundle = dir.join("bundle.l10n.json");
        if default_bundle.is_file() {
            return Some(default_bundle);
        }
        None
    }
}

fn extract_configuration_property_defaults(cfg: &Value, out: &mut HashMap<String, Value>) {
    let schemas: Vec<&Value> = match cfg {
        Value::Array(arr) => arr.iter().collect(),
        obj @ Value::Object(_) => vec![obj],
        _ => Vec::new(),
    };
    for schema in schemas {
        if let Some(props) = schema.get("properties").and_then(Value::as_object) {
            for (key, def) in props {
                if let Some(default_val) = def.get("default") {
                    out.insert(key.clone(), default_val.clone());
                }
            }
        }
    }
}
