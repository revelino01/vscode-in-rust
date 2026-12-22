//! Provider callback registry for language intelligence and tree views.

pub mod bridge;

pub use bridge::{
    DiagnosticCollectionManager, ExtDeactivationRecord, ExtLanguageConfigurationEntry,
    ExtLanguageStatusItem, ExtStatusBarItem, ExtStatusBarItemMeta, ExtStatusBarManager,
    ExtStatusBarMessage, ExtWorkspaceFolder, LanguageFeatureBridge, OpenDocumentSnapshot,
    RenamePreparation,
    TreeItem, TreeItemCheckbox, TreeItemCollapsibleState, TreeViewRevealRequest,
    TreeViewRuntimeMeta,
};
use crate::manifest::glob_match_path;
use parking_lot::{Mutex, RwLock};
use rustcode_base::event::Emitter;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProviderType {
    Completion,
    Hover,
    Definition,
    Declaration,
    References,
    SignatureHelp,
    Implementation,
    TypeDefinition,
    Rename,
    SemanticTokens,
    DocumentRangeSemanticTokens,
    InlayHints,
    CodeLens,
    DocumentLink,
    CallHierarchy,
    TypeHierarchy,
    DocumentFormatting,
    DocumentRangeFormatting,
    OnTypeFormatting,
    CodeAction,
    DocumentSymbol,
    WorkspaceSymbol,
    DocumentHighlight,
    FoldingRange,
    SelectionRange,
    LinkedEditingRange,
    Color,
    EvaluatableExpression,
    InlineValues,
    DocumentDropEdit,
    DocumentPasteEdit,
    TreeData,
    NotebookSerializer,
    NotebookController,
    NotebookCellStatusBarItemProvider,
    SourceControl,
    DebugConfiguration,
    DebugAdapterFactory,
    DebugAdapterTrackerFactory,
    Task,
    TestController,
    Authentication,
    CustomEditor,
    FileSystem,
    TextDocumentContent,
    WebviewView,
    TreeDragAndDrop,
    CommentController,
    UriHandler,
    TerminalLinkProvider,
    TerminalProfileProvider,
    FileDecorationProvider,
    WebviewPanelSerializer,
}

impl ProviderType {
    pub fn from_str_name(s: &str) -> Option<Self> {
        match s {
            "Completion" => Some(Self::Completion),
            "Hover" => Some(Self::Hover),
            "Definition" => Some(Self::Definition),
            "Declaration" => Some(Self::Declaration),
            "References" => Some(Self::References),
            "SignatureHelp" => Some(Self::SignatureHelp),
            "Implementation" => Some(Self::Implementation),
            "TypeDefinition" => Some(Self::TypeDefinition),
            "Rename" => Some(Self::Rename),
            "SemanticTokens" | "DocumentSemanticTokens" => Some(Self::SemanticTokens),
            "DocumentRangeSemanticTokens" => Some(Self::DocumentRangeSemanticTokens),
            "InlayHints" => Some(Self::InlayHints),
            "CodeLens" => Some(Self::CodeLens),
            "DocumentLink" => Some(Self::DocumentLink),
            "CallHierarchy" => Some(Self::CallHierarchy),
            "TypeHierarchy" => Some(Self::TypeHierarchy),
            "DocumentFormatting" => Some(Self::DocumentFormatting),
            "DocumentRangeFormatting" => Some(Self::DocumentRangeFormatting),
            "OnTypeFormatting" => Some(Self::OnTypeFormatting),
            "CodeAction" => Some(Self::CodeAction),
            "DocumentSymbol" => Some(Self::DocumentSymbol),
            "WorkspaceSymbol" => Some(Self::WorkspaceSymbol),
            "DocumentHighlight" => Some(Self::DocumentHighlight),
            "FoldingRange" => Some(Self::FoldingRange),
            "SelectionRange" => Some(Self::SelectionRange),
            "LinkedEditingRange" => Some(Self::LinkedEditingRange),
            "Color" | "DocumentColor" => Some(Self::Color),
            "EvaluatableExpression" => Some(Self::EvaluatableExpression),
            "InlineValues" => Some(Self::InlineValues),
            "DocumentDropEdit" => Some(Self::DocumentDropEdit),
            "DocumentPasteEdit" => Some(Self::DocumentPasteEdit),
            "TreeData" | "TreeDataProvider" => Some(Self::TreeData),
            "NotebookSerializer" => Some(Self::NotebookSerializer),
            "NotebookController" => Some(Self::NotebookController),
            "NotebookCellStatusBarItemProvider" => Some(Self::NotebookCellStatusBarItemProvider),
            "SourceControl" => Some(Self::SourceControl),
            "DebugConfiguration" => Some(Self::DebugConfiguration),
            "DebugAdapterFactory" => Some(Self::DebugAdapterFactory),
            "DebugAdapterTrackerFactory" => Some(Self::DebugAdapterTrackerFactory),
            "Task" => Some(Self::Task),
            "TestController" => Some(Self::TestController),
            "Authentication" => Some(Self::Authentication),
            "CustomEditor" => Some(Self::CustomEditor),
            "FileSystem" => Some(Self::FileSystem),
            "TextDocumentContent" => Some(Self::TextDocumentContent),
            "WebviewView" => Some(Self::WebviewView),
            "TreeDragAndDrop" => Some(Self::TreeDragAndDrop),
            "CommentController" => Some(Self::CommentController),
            "UriHandler" => Some(Self::UriHandler),
            "TerminalLinkProvider" => Some(Self::TerminalLinkProvider),
            "TerminalProfileProvider" => Some(Self::TerminalProfileProvider),
            "FileDecorationProvider" => Some(Self::FileDecorationProvider),
            "WebviewPanelSerializer" => Some(Self::WebviewPanelSerializer),
            _ => None,
        }
    }
}

/// Full VS Code `DocumentFilter` (`language`, `scheme`, `pattern`, `notebookType`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DocumentFilter {
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub scheme: Option<String>,
    #[serde(default)]
    pub pattern: Option<String>,
    #[serde(default)]
    pub notebook_type: Option<String>,
}

impl DocumentFilter {
    /// Parse a single filter object or string (or array of filters) from an RPC `documentSelector` payload.
    pub fn parse_selector(val: &Value) -> Vec<Self> {
        match val {
            Value::String(lang) => {
                let t = lang.trim();
                if t.is_empty() {
                    Vec::new()
                } else {
                    vec![Self {
                        language: Some(t.to_string()),
                        ..Default::default()
                    }]
                }
            }
            Value::Array(arr) => arr.iter().flat_map(Self::parse_selector).collect(),
            Value::Object(obj) => {
                let language = obj
                    .get("language")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let scheme = obj
                    .get("scheme")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let pattern = obj.get("pattern").and_then(|p| match p {
                    Value::String(s) => Some(s.clone()),
                    Value::Object(rel) => rel
                        .get("pattern")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    _ => None,
                });
                let notebook_type = obj
                    .get("notebookType")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if language.is_none()
                    && scheme.is_none()
                    && pattern.is_none()
                    && notebook_type.is_none()
                {
                    Vec::new()
                } else {
                    vec![Self {
                        language,
                        scheme,
                        pattern,
                        notebook_type,
                    }]
                }
            }
            _ => Vec::new(),
        }
    }

    /// Score this filter against a document (`0` = no match, higher = more specific, matching VS Code `languages.match`).
    pub fn score(&self, language: &str, uri: &str, notebook_type: Option<&str>) -> u32 {
        let mut score = 0u32;

        if let Some(expected_lang) = self.language.as_deref() {
            if expected_lang == "*" {
                score += 5;
            } else if expected_lang.eq_ignore_ascii_case(language) {
                score += 10;
            } else {
                return 0;
            }
        }

        if let Some(expected_scheme) = self.scheme.as_deref() {
            let actual_scheme_owned = crate::vfs::extract_uri_scheme(uri);
            let actual_scheme = actual_scheme_owned.as_deref().unwrap_or("file");
            if expected_scheme == "*" {
                score += 5;
            } else if expected_scheme.eq_ignore_ascii_case(actual_scheme) {
                score += 10;
            } else {
                return 0;
            }
        }

        if let Some(expected_nb) = self.notebook_type.as_deref() {
            match notebook_type {
                Some(_) if expected_nb == "*" => score += 5,
                Some(actual_nb) if expected_nb.eq_ignore_ascii_case(actual_nb) => score += 10,
                _ => return 0,
            }
        }

        if let Some(pat) = self.pattern.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let path_part = strip_uri_scheme_for_pattern(uri);
            if pat == path_part {
                score += 10;
            } else if glob_match_path(pat, path_part) {
                score += 5;
            } else {
                return 0;
            }
        }

        if score == 0
            && self.language.is_none()
            && self.scheme.is_none()
            && self.pattern.is_none()
            && self.notebook_type.is_none()
        {
            return 1;
        }
        score
    }
}

fn strip_uri_scheme_for_pattern(uri: &str) -> &str {
    if let Some(rest) = uri.strip_prefix("file:///") {
        if rest.as_bytes().get(1) == Some(&b':') {
            rest
        } else {
            &uri["file://".len()..]
        }
    } else if let Some(idx) = uri.find("://") {
        &uri[idx + 3..]
    } else {
        uri
    }
}

/// Score a slice of `DocumentFilter`s against a document, returning the maximum score (`0` = no match).
pub fn score_document_filters(
    filters: &[DocumentFilter],
    language: &str,
    uri: &str,
    notebook_type: Option<&str>,
) -> u32 {
    filters
        .iter()
        .map(|f| f.score(language, uri, notebook_type))
        .max()
        .unwrap_or(0)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TreeViewOptionsMeta {
    pub view_id: String,
    #[serde(default)]
    pub show_collapse_all: bool,
    #[serde(default)]
    pub can_select_many: bool,
    #[serde(default)]
    pub drag_mime_types: Vec<String>,
    #[serde(default)]
    pub drop_mime_types: Vec<String>,
    #[serde(default)]
    pub manage_checkbox_state_manually: bool,
}

#[derive(Debug, Clone)]
pub struct ProviderRegistration {
    pub id: String,
    pub provider_type: ProviderType,
    pub language_selector: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeRefreshEvent {
    pub provider_id: String,
    pub element_ids: Vec<String>,
}

pub struct ProviderRegistry {
    providers: Arc<RwLock<HashMap<ProviderType, Vec<ProviderRegistration>>>>,
    filters_by_id: Arc<RwLock<HashMap<String, Vec<DocumentFilter>>>>,
    trigger_chars_by_id: Arc<RwLock<HashMap<String, Vec<String>>>>,
    metadata_by_id: Arc<RwLock<HashMap<String, Value>>>,
    tree_refresh_revision: Arc<AtomicU64>,
    pending_tree_refreshes: Arc<Mutex<Vec<TreeRefreshEvent>>>,
    pub on_tree_data_changed: Emitter<TreeRefreshEvent>,
}

impl Default for ProviderRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ProviderRegistry {
    pub fn new() -> Self {
        Self {
            providers: Arc::new(RwLock::new(HashMap::new())),
            filters_by_id: Arc::new(RwLock::new(HashMap::new())),
            trigger_chars_by_id: Arc::new(RwLock::new(HashMap::new())),
            metadata_by_id: Arc::new(RwLock::new(HashMap::new())),
            tree_refresh_revision: Arc::new(AtomicU64::new(0)),
            pending_tree_refreshes: Arc::new(Mutex::new(Vec::new())),
            on_tree_data_changed: Emitter::new(),
        }
    }

    pub fn notify_tree_data_changed(
        &self,
        provider_id: impl Into<String>,
        element_ids: Vec<String>,
    ) {
        let ev = TreeRefreshEvent {
            provider_id: provider_id.into(),
            element_ids,
        };
        self.tree_refresh_revision.fetch_add(1, Ordering::SeqCst);
        self.pending_tree_refreshes.lock().push(ev.clone());
        self.on_tree_data_changed.fire(ev);
    }

    pub fn tree_refresh_revision(&self) -> u64 {
        self.tree_refresh_revision.load(Ordering::SeqCst)
    }

    pub fn take_pending_tree_refreshes(&self) -> Vec<TreeRefreshEvent> {
        std::mem::take(&mut *self.pending_tree_refreshes.lock())
    }

    pub fn register(&self, registration: ProviderRegistration) {
        let mut guard = self.providers.write();
        let list = guard.entry(registration.provider_type).or_default();
        list.retain(|p| p.id != registration.id);
        list.push(registration);
    }

    pub fn register_with_filters(
        &self,
        registration: ProviderRegistration,
        filters: Vec<DocumentFilter>,
        trigger_characters: Vec<String>,
        metadata: Option<Value>,
    ) {
        let id = registration.id.clone();
        self.register(registration);
        if filters.is_empty() {
            self.filters_by_id.write().remove(&id);
        } else {
            self.filters_by_id.write().insert(id.clone(), filters);
        }
        if trigger_characters.is_empty() {
            self.trigger_chars_by_id.write().remove(&id);
        } else {
            self.trigger_chars_by_id
                .write()
                .insert(id.clone(), trigger_characters);
        }
        if let Some(meta) = metadata {
            self.metadata_by_id.write().insert(id, meta);
        } else {
            self.metadata_by_id.write().remove(&id);
        }
    }

    pub fn document_filters(&self, id: &str) -> Vec<DocumentFilter> {
        self.filters_by_id
            .read()
            .get(id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn trigger_characters(&self, id: &str) -> Vec<String> {
        self.trigger_chars_by_id
            .read()
            .get(id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn provider_metadata(&self, id: &str) -> Option<Value> {
        self.metadata_by_id.read().get(id).cloned()
    }

    pub fn get_providers(&self, provider_type: ProviderType) -> Vec<ProviderRegistration> {
        let guard = self.providers.read();
        guard.get(&provider_type).cloned().unwrap_or_default()
    }

    pub fn has_provider(&self, provider_type: ProviderType) -> bool {
        let guard = self.providers.read();
        guard
            .get(&provider_type)
            .is_some_and(|list| !list.is_empty())
    }

    pub fn has_provider_with_id(&self, provider_type: ProviderType, id: &str) -> bool {
        let guard = self.providers.read();
        guard
            .get(&provider_type)
            .is_some_and(|list| list.iter().any(|p| p.id == id))
    }

    pub fn get_providers_for_language(&self, provider_type: ProviderType, lang: &str) -> Vec<ProviderRegistration> {
        let guard = self.providers.read();
        let filters = self.filters_by_id.read();
        if let Some(list) = guard.get(&provider_type) {
            list.iter()
                .filter(|p| {
                    if let Some(doc_filters) = filters.get(&p.id) {
                        return doc_filters.iter().any(|f| {
                            f.language
                                .as_deref()
                                .is_none_or(|l| l == "*" || l.eq_ignore_ascii_case(lang))
                        });
                    }
                    p.language_selector
                        .as_deref()
                        .is_none_or(|sel| sel == lang || sel == "*")
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        }
    }

    /// Match providers against full document metadata (`language`, `uri` scheme & glob pattern,
    /// optional `notebook_type`), ordered by highest VS Code `DocumentFilter` score first.
    pub fn get_providers_for_document(
        &self,
        provider_type: ProviderType,
        language: &str,
        uri: &str,
        notebook_type: Option<&str>,
    ) -> Vec<ProviderRegistration> {
        let guard = self.providers.read();
        let filters = self.filters_by_id.read();
        let Some(list) = guard.get(&provider_type) else {
            return Vec::new();
        };
        let mut scored: Vec<(u32, usize, ProviderRegistration)> = list
            .iter()
            .enumerate()
            .filter_map(|(idx, p)| {
                let score = if let Some(doc_filters) = filters.get(&p.id) {
                    score_document_filters(doc_filters, language, uri, notebook_type)
                } else {
                    match p.language_selector.as_deref() {
                        None => 1,
                        Some("*") => 5,
                        Some(sel) if sel.eq_ignore_ascii_case(language) => 10,
                        _ => 0,
                    }
                };
                (score > 0).then(|| (score, idx, p.clone()))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, _, p)| p).collect()
    }

    pub fn unregister(&self, id: &str) {
        let mut guard = self.providers.write();
        for list in guard.values_mut() {
            list.retain(|p| p.id != id);
        }
        self.filters_by_id.write().remove(id);
        self.trigger_chars_by_id.write().remove(id);
        self.metadata_by_id.write().remove(id);
    }

    pub fn clear(&self) {
        self.providers.write().clear();
        self.filters_by_id.write().clear();
        self.trigger_chars_by_id.write().clear();
        self.metadata_by_id.write().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_provider_registry() {
        let registry = ProviderRegistry::new();

        registry.register(ProviderRegistration {
            id: "rust-analyzer-completion".to_string(),
            provider_type: ProviderType::Completion,
            language_selector: Some("rust".to_string()),
        });

        registry.register(ProviderRegistration {
            id: "any-hover".to_string(),
            provider_type: ProviderType::Hover,
            language_selector: Some("*".to_string()),
        });

        let rust_completions = registry.get_providers_for_language(ProviderType::Completion, "rust");
        assert_eq!(rust_completions.len(), 1);
        assert_eq!(rust_completions[0].id, "rust-analyzer-completion");

        let py_completions = registry.get_providers_for_language(ProviderType::Completion, "python");
        assert!(py_completions.is_empty());

        let py_hover = registry.get_providers_for_language(ProviderType::Hover, "python");
        assert_eq!(py_hover.len(), 1);

        registry.unregister("rust-analyzer-completion");
        let remaining = registry.get_providers_for_language(ProviderType::Completion, "rust");
        assert!(remaining.is_empty());

        assert_eq!(
            ProviderType::from_str_name("NotebookSerializer"),
            Some(ProviderType::NotebookSerializer)
        );
        assert_eq!(
            ProviderType::from_str_name("NotebookController"),
            Some(ProviderType::NotebookController)
        );
        assert_eq!(
            ProviderType::from_str_name("SourceControl"),
            Some(ProviderType::SourceControl)
        );
        assert_eq!(
            ProviderType::from_str_name("DebugConfiguration"),
            Some(ProviderType::DebugConfiguration)
        );
        assert_eq!(
            ProviderType::from_str_name("DebugAdapterFactory"),
            Some(ProviderType::DebugAdapterFactory)
        );
        assert_eq!(
            ProviderType::from_str_name("Task"),
            Some(ProviderType::Task)
        );
        assert_eq!(
            ProviderType::from_str_name("TestController"),
            Some(ProviderType::TestController)
        );
        assert_eq!(
            ProviderType::from_str_name("Authentication"),
            Some(ProviderType::Authentication)
        );
        assert_eq!(
            ProviderType::from_str_name("CustomEditor"),
            Some(ProviderType::CustomEditor)
        );
        assert_eq!(ProviderType::from_str_name("UnknownProvider"), None);

        registry.register(ProviderRegistration {
            id: "git-scm".to_string(),
            provider_type: ProviderType::SourceControl,
            language_selector: Some("git".to_string()),
        });
        assert_eq!(
            registry.get_providers_for_language(ProviderType::SourceControl, "git").len(),
            1
        );
        registry.unregister("git-scm");
        assert!(registry
            .get_providers_for_language(ProviderType::SourceControl, "git")
            .is_empty());

        // TreeData & TreeDataProvider alias + deduplication + listing helpers
        assert_eq!(
            ProviderType::from_str_name("TreeData"),
            Some(ProviderType::TreeData)
        );
        assert_eq!(
            ProviderType::from_str_name("TreeDataProvider"),
            Some(ProviderType::TreeData)
        );
        assert!(!registry.has_provider(ProviderType::TreeData));

        registry.register(ProviderRegistration {
            id: "my.treeView".to_string(),
            provider_type: ProviderType::TreeData,
            language_selector: Some("*".to_string()),
        });
        registry.register(ProviderRegistration {
            id: "my.treeView".to_string(),
            provider_type: ProviderType::TreeData,
            language_selector: None,
        });

        assert!(registry.has_provider(ProviderType::TreeData));
        assert!(registry.has_provider_with_id(ProviderType::TreeData, "my.treeView"));
        assert!(!registry.has_provider_with_id(ProviderType::TreeData, "other.treeView"));
        let trees = registry.get_providers(ProviderType::TreeData);
        assert_eq!(trees.len(), 1);
        assert!(trees[0].language_selector.is_none());

        assert_eq!(registry.tree_refresh_revision(), 0);
        let events = Arc::new(Mutex::new(Vec::new()));
        let events_clone = Arc::clone(&events);
        let _sub = registry.on_tree_data_changed.event().attach(move |ev| {
            events_clone.lock().push(ev.clone());
        });
        registry.notify_tree_data_changed("my.treeView", vec!["node1".to_string()]);
        assert_eq!(registry.tree_refresh_revision(), 1);
        assert_eq!(events.lock().len(), 1);
        let pending = registry.take_pending_tree_refreshes();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].provider_id, "my.treeView");
        assert_eq!(pending[0].element_ids, vec!["node1".to_string()]);
        assert!(registry.take_pending_tree_refreshes().is_empty());
    }
}
