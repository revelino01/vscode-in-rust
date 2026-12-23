//! LSP Client Manager orchestrating multiple language server processes.

use super::builtin_languages::{
    default_language_server_configs, discover_standard_servers, resolve_server_binary,
    BuiltinLanguageService, DiscoveredServerStatus,
};
use super::client::{LspClient, LspError};
use super::types::*;
use parking_lot::RwLock;
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

/// Callback invoked when any managed LSP server emits a `stderr` line `(language_id, line)`.
pub type ManagerStderrListener = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// Future returned by [`LspServerLauncher::launch`].
pub type LspLaunchFuture = Pin<Box<dyn Future<Output = Result<LspClient, LspError>> + Send>>;

/// Starts language server processes. The default launches a local child process;
/// remote windows install a launcher that runs the server on the remote host.
pub trait LspServerLauncher: Send + Sync {
    fn launch(&self, config: &LspServerConfig, cwd: Option<PathBuf>) -> LspLaunchFuture;
}

#[derive(Debug, Clone)]
pub struct LspServerConfig {
    pub language_id: String,
    pub command: String,
    pub args: Vec<String>,
    pub trigger_characters: Vec<char>,
}

impl LspServerConfig {
    pub fn new(
        language_id: impl Into<String>,
        command: impl Into<String>,
        args: Vec<String>,
        trigger_characters: Vec<char>,
    ) -> Self {
        Self {
            language_id: language_id.into(),
            command: command.into(),
            args,
            trigger_characters,
        }
    }
}

pub struct LspClientManager {
    configs: RwLock<HashMap<String, LspServerConfig>>,
    clients: RwLock<HashMap<String, Arc<LspClient>>>,
    failed_languages: RwLock<HashMap<String, String>>,
    start_lock: tokio::sync::Mutex<()>,
    launcher: RwLock<Option<Arc<dyn LspServerLauncher>>>,
    managed_server_dirs: RwLock<Vec<PathBuf>>,
    stderr_listeners: RwLock<Vec<ManagerStderrListener>>,
    builtin: Arc<BuiltinLanguageService>,
    document_texts: RwLock<HashMap<String, String>>,
}

impl Default for LspClientManager {
    fn default() -> Self {
        Self::new()
    }
}

impl LspClientManager {
    pub fn new() -> Self {
        let mut configs = HashMap::new();
        for cfg in default_language_server_configs() {
            configs.insert(cfg.language_id.clone(), cfg);
        }

        Self {
            configs: RwLock::new(configs),
            clients: RwLock::new(HashMap::new()),
            failed_languages: RwLock::new(HashMap::new()),
            start_lock: tokio::sync::Mutex::new(()),
            launcher: RwLock::new(None),
            managed_server_dirs: RwLock::new(Vec::new()),
            stderr_listeners: RwLock::new(Vec::new()),
            builtin: Arc::new(BuiltinLanguageService::new()),
            document_texts: RwLock::new(HashMap::new()),
        }
    }

    /// Returns a reference to the built-in offline core language intelligence service
    /// (TS/JS, HTML, CSS, JSON, Markdown, Emmet).
    pub fn builtin_service(&self) -> &Arc<BuiltinLanguageService> {
        &self.builtin
    }

    /// Registers an additional managed search directory for language server auto-discovery.
    pub fn add_managed_server_dir(&self, dir: PathBuf) {
        self.managed_server_dirs.write().push(dir);
    }

    /// Discovers availability of all standard language servers for `workspace_root`.
    pub fn discover_servers(&self, workspace_root: Option<&Path>) -> Vec<DiscoveredServerStatus> {
        let dirs = self.managed_server_dirs.read().clone();
        discover_standard_servers(workspace_root, &dirs)
    }

    /// Subscribes an Output channel callback to `stderr` lines from all managed LSP servers.
    pub fn on_server_stderr<F>(&self, listener: F)
    where
        F: Fn(&str, &str) + Send + Sync + 'static,
    {
        self.stderr_listeners.write().push(Arc::new(listener));
    }

    /// Install (or clear) the launcher used for new language servers. Running servers are
    /// stopped tracking and failure caches are cleared so the next open re-launches.
    pub fn set_launcher(&self, launcher: Option<Arc<dyn LspServerLauncher>>) {
        *self.launcher.write() = launcher;
        self.clients.write().clear();
        self.failed_languages.write().clear();
    }

    pub fn has_custom_launcher(&self) -> bool {
        self.launcher.read().is_some()
    }

    pub fn register_config(&self, config: LspServerConfig) {
        self.failed_languages.write().remove(&config.language_id);
        self.configs.write().insert(config.language_id.clone(), config);
    }

    pub fn get_config(&self, language_id: &str) -> Option<LspServerConfig> {
        self.configs.read().get(language_id).cloned()
    }

    pub fn get_trigger_characters(&self, language_id: &str) -> Vec<char> {
        self.configs
            .read()
            .get(language_id)
            .map(|c| c.trigger_characters.clone())
            .unwrap_or_else(|| vec!['.', ':'])
    }

    pub fn attach_client(&self, language_id: &str, client: Arc<LspClient>) {
        self.failed_languages.write().remove(language_id);
        self.clients.write().insert(language_id.to_string(), client);
    }

    pub fn get_client(&self, language_id: &str) -> Option<Arc<LspClient>> {
        self.clients.read().get(language_id).cloned()
    }

    pub fn remove_client(&self, language_id: &str) -> Option<Arc<LspClient>> {
        self.clients.write().remove(language_id)
    }

    pub fn is_language_failed(&self, language_id: &str) -> bool {
        self.failed_languages.read().contains_key(language_id)
    }

    pub fn get_failure_reason(&self, language_id: &str) -> Option<String> {
        self.failed_languages.read().get(language_id).cloned()
    }

    pub fn clear_failure(&self, language_id: &str) {
        self.failed_languages.write().remove(language_id);
    }

    /// Remembers that `language_id`'s server can't start, so later opens don't try again.
    pub fn record_failure(&self, language_id: &str, reason: impl Into<String>) {
        self.failed_languages
            .write()
            .insert(language_id.to_string(), reason.into());
    }

    /// True when `language_id`'s server is a program name found nowhere on this machine (the
    /// workspace's node_modules, the managed server folders, PATH or the usual toolchain
    /// folders). False with a custom launcher or a configured path, which aren't looked up.
    pub fn server_binary_missing(&self, language_id: &str, workspace_root: &Path) -> bool {
        if self.has_custom_launcher() {
            return false;
        }
        let Some(config) = self.get_config(language_id) else {
            return false;
        };
        let command = config.command.as_str();
        if command.is_empty() || command.contains('/') || command.contains('\\') {
            return false;
        }
        let dirs = self.managed_server_dirs.read().clone();
        resolve_server_binary(command, Some(workspace_root), &dirs).is_none()
    }

    /// Ensures a language server is running for `lang_id` in `workspace_root`,
    /// spawning and handshaking on first open if configured.
    ///
    /// Missing binaries or startup failures are cached non-fatally (`Ok(None)`)
    /// so repeated document opens/edits never crash or spam-spawn processes.
    pub async fn ensure_server_for_language(
        &self,
        lang_id: &str,
        workspace_root: &Path,
    ) -> Result<Option<Arc<LspClient>>, LspError> {
        if let Some(existing) = self.get_client(lang_id) {
            if existing.is_running() {
                return Ok(Some(existing));
            }
            self.remove_client(lang_id);
        }

        if self.failed_languages.read().contains_key(lang_id) {
            return Ok(None);
        }

        if self.get_config(lang_id).is_none() {
            return Ok(None);
        }

        let _guard = self.start_lock.lock().await;

        if let Some(existing) = self.get_client(lang_id) {
            if existing.is_running() {
                return Ok(Some(existing));
            }
            self.remove_client(lang_id);
        }

        if self.failed_languages.read().contains_key(lang_id) {
            return Ok(None);
        }

        let root_uri = Some(path_to_file_uri(workspace_root));
        match self
            .start_server_inner(lang_id, root_uri, Some(workspace_root.to_path_buf()))
            .await
        {
            Ok(client) => Ok(Some(client)),
            Err(err) => {
                self.failed_languages
                    .write()
                    .insert(lang_id.to_string(), err.to_string());
                Ok(None)
            }
        }
    }

    pub async fn start_server(
        &self,
        language_id: &str,
        root_uri: Option<String>,
        cwd: Option<PathBuf>,
    ) -> Result<Arc<LspClient>, LspError> {
        if let Some(existing) = self.get_client(language_id) {
            if existing.is_running() {
                return Ok(existing);
            }
            self.remove_client(language_id);
        }

        let _guard = self.start_lock.lock().await;
        if let Some(existing) = self.get_client(language_id) {
            if existing.is_running() {
                return Ok(existing);
            }
            self.remove_client(language_id);
        }

        self.start_server_inner(language_id, root_uri, cwd).await
    }

    async fn start_server_inner(
        &self,
        language_id: &str,
        root_uri: Option<String>,
        cwd: Option<PathBuf>,
    ) -> Result<Arc<LspClient>, LspError> {
        let config = self
            .get_config(language_id)
            .ok_or_else(|| LspError::ServerError {
                code: -1,
                message: format!("No LSP configuration registered for language: {}", language_id),
            })?;

        let launcher = self.launcher.read().clone();
        let client = match launcher {
            Some(launcher) => launcher.launch(&config, cwd).await?,
            None => {
                let managed_dirs = self.managed_server_dirs.read().clone();
                let resolved_cmd =
                    resolve_server_binary(&config.command, cwd.as_deref(), &managed_dirs)
                        .map(|r| r.path.to_string_lossy().into_owned())
                        .unwrap_or_else(|| config.command.clone());
                let args_refs: Vec<&str> = config.args.iter().map(|s| s.as_str()).collect();
                LspClient::spawn_process(&resolved_cmd, &args_refs, cwd)?
            }
        };
        let arc_client = Arc::new(client);

        // Forward server stderr into manager Output-channel listeners
        let lang_for_stderr = language_id.to_string();
        let listeners_snapshot = self.stderr_listeners.read().clone();
        if !listeners_snapshot.is_empty() {
            arc_client.on_stderr(move |line| {
                for listener in &listeners_snapshot {
                    listener(&lang_for_stderr, line);
                }
            });
        }

        let init_params = InitializeParams {
            process_id: Some(std::process::id()),
            root_uri,
            capabilities: ClientCapabilities::default_lsp_3_17(),
            ..Default::default()
        };
        let handshake = match arc_client.initialize(init_params).await {
            Ok(_) => arc_client.initialized().await,
            Err(err) => Err(err),
        };
        if let Err(err) = handshake {
            // "LSP client not running" says nothing; report what the program itself said.
            return Err(match arc_client.startup_failure_detail().await {
                Some(detail) => LspError::StartFailed(detail),
                None => err,
            });
        }

        self.attach_client(language_id, arc_client.clone());
        Ok(arc_client)
    }

    // --- High-Level Document Synchronization Routing ---

    pub async fn did_open_document(
        &self,
        uri: &str,
        language_id: &str,
        version: i32,
        text: &str,
    ) -> Result<(), LspError> {
        self.document_texts
            .write()
            .insert(uri.to_string(), text.to_string());
        if BuiltinLanguageService::supports_language(language_id) {
            self.builtin.open_document(uri, language_id, text);
        }
        if let Some(client) = self.get_client(language_id) {
            client.did_open(uri, language_id, version, text).await?;
        }
        Ok(())
    }

    pub async fn did_change_document(
        &self,
        uri: &str,
        language_id: &str,
        version: i32,
        text: &str,
    ) -> Result<(), LspError> {
        let prev = self
            .document_texts
            .write()
            .insert(uri.to_string(), text.to_string());
        if BuiltinLanguageService::supports_language(language_id) {
            self.builtin.update_document(uri, text);
        }
        if let Some(client) = self.get_client(language_id) {
            let sync_kind = client
                .server_capabilities()
                .map(|c| c.text_document_sync_kind())
                .unwrap_or(TextDocumentSyncKind::Full);
            if sync_kind == TextDocumentSyncKind::Incremental {
                if let Some(old_text) = prev {
                    if let Some(delta) = compute_incremental_change(&old_text, text) {
                        client
                            .did_change_incremental_batch(uri, version, vec![delta])
                            .await?;
                        return Ok(());
                    }
                    return Ok(());
                }
            }
            if sync_kind != TextDocumentSyncKind::None {
                client.did_change_full(uri, version, text).await?;
            }
        }
        Ok(())
    }

    /// Sends explicit incremental deltas when the server supports `TextDocumentSyncKind::Incremental`,
    /// falling back to `full_text` if the server only supports full sync.
    pub async fn did_change_document_incremental(
        &self,
        uri: &str,
        language_id: &str,
        version: i32,
        changes: Vec<TextDocumentContentChangeEvent>,
        full_text: &str,
    ) -> Result<(), LspError> {
        self.document_texts
            .write()
            .insert(uri.to_string(), full_text.to_string());
        if BuiltinLanguageService::supports_language(language_id) {
            self.builtin.update_document(uri, full_text);
        }
        if let Some(client) = self.get_client(language_id) {
            client
                .did_change_smart(uri, version, changes, full_text)
                .await?;
        }
        Ok(())
    }

    pub async fn did_save_document(
        &self,
        uri: &str,
        language_id: &str,
        text: Option<&str>,
    ) -> Result<(), LspError> {
        if let Some(t) = text {
            self.document_texts
                .write()
                .insert(uri.to_string(), t.to_string());
            if BuiltinLanguageService::supports_language(language_id) {
                self.builtin.update_document(uri, t);
            }
        }
        if let Some(client) = self.get_client(language_id) {
            client.did_save(uri, text).await?;
        }
        Ok(())
    }

    pub async fn did_close_document(
        &self,
        uri: &str,
        language_id: &str,
    ) -> Result<(), LspError> {
        self.document_texts.write().remove(uri);
        self.builtin.close_document(uri);
        if let Some(client) = self.get_client(language_id) {
            client.did_close(uri).await?;
        }
        Ok(())
    }

    // --- High-Level Request Routing (External Server + Built-in Core Fallback) ---

    pub async fn request_completions(
        &self,
        uri: &str,
        language_id: &str,
        position: LspPosition,
        context: Option<CompletionContext>,
    ) -> Result<Vec<LspCompletionItem>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.completion(uri, position, context).await
        } else if BuiltinLanguageService::supports_language(language_id)
            && self.builtin.get_document_text(uri).is_some()
        {
            Ok(self.builtin.completions(uri, language_id, position))
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_hover(
        &self,
        uri: &str,
        language_id: &str,
        position: LspPosition,
    ) -> Result<Option<Hover>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.hover(uri, position).await
        } else if BuiltinLanguageService::supports_language(language_id) {
            Ok(self.builtin.hover(uri, language_id, position))
        } else {
            Ok(None)
        }
    }

    pub async fn request_definition(
        &self,
        uri: &str,
        language_id: &str,
        position: LspPosition,
    ) -> Result<Vec<LspLocation>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.definition(uri, position).await
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_formatting(
        &self,
        uri: &str,
        language_id: &str,
        options: FormattingOptions,
    ) -> Result<Vec<LspTextEdit>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.formatting(uri, options).await
        } else if BuiltinLanguageService::supports_language(language_id) {
            Ok(self.builtin.formatting(uri, language_id, &options))
        } else {
            Ok(Vec::new())
        }
    }

    /// Whether any document formatter (a running server that advertises formatting,
    /// or the built-in service) can format `language_id` documents. A server whose
    /// capabilities are not known yet counts as a formatter.
    pub fn has_document_formatter(&self, language_id: &str) -> bool {
        if let Some(client) = self.get_client(language_id) {
            let advertised = client.server_capabilities().map(|caps| {
                caps.document_formatting_provider
                    .as_ref()
                    .is_some_and(|v| !matches!(v, Value::Bool(false)))
            });
            if advertised.unwrap_or(true) {
                return true;
            }
        }
        BuiltinLanguageService::supports_formatting(language_id)
    }

    pub async fn request_range_formatting(
        &self,
        uri: &str,
        language_id: &str,
        range: LspRange,
        options: FormattingOptions,
    ) -> Result<Vec<LspTextEdit>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.range_formatting(uri, range, options).await
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_on_type_formatting(
        &self,
        uri: &str,
        language_id: &str,
        position: LspPosition,
        ch: &str,
        options: FormattingOptions,
    ) -> Result<Vec<LspTextEdit>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.on_type_formatting(uri, position, ch, options).await
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_code_actions(
        &self,
        uri: &str,
        language_id: &str,
        range: LspRange,
        context: CodeActionContext,
    ) -> Result<Vec<CodeAction>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.code_action(uri, range, context).await
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_workspace_symbols(
        &self,
        query: &str,
    ) -> Result<Vec<SymbolInformation>, LspError> {
        let clients: Vec<Arc<LspClient>> = self.clients.read().values().cloned().collect();
        let mut all_symbols = Vec::new();
        for client in clients {
            if let Ok(symbols) = client.workspace_symbol(query).await {
                all_symbols.extend(symbols);
            }
        }
        Ok(all_symbols)
    }

    pub async fn request_document_symbols(
        &self,
        uri: &str,
        language_id: &str,
    ) -> Result<Vec<SymbolInformation>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.document_symbol(uri).await
        } else if BuiltinLanguageService::supports_language(language_id) {
            Ok(self.builtin.document_symbols(uri, language_id))
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_folding_ranges(
        &self,
        uri: &str,
        language_id: &str,
    ) -> Result<Vec<FoldingRange>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.folding_range(uri).await
        } else if BuiltinLanguageService::supports_language(language_id) {
            Ok(self.builtin.folding_ranges(uri, language_id))
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_selection_ranges(
        &self,
        uri: &str,
        language_id: &str,
        positions: Vec<LspPosition>,
    ) -> Result<Vec<SelectionRange>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.selection_range(uri, positions).await
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_document_highlights(
        &self,
        uri: &str,
        language_id: &str,
        position: LspPosition,
    ) -> Result<Vec<DocumentHighlight>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.document_highlight(uri, position).await
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_linked_editing_range(
        &self,
        uri: &str,
        language_id: &str,
        position: LspPosition,
    ) -> Result<Option<LinkedEditingRanges>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.linked_editing_range(uri, position).await
        } else if BuiltinLanguageService::supports_language(language_id) {
            Ok(self
                .builtin
                .linked_editing_range(uri, language_id, position))
        } else {
            Ok(None)
        }
    }

    pub async fn request_document_colors(
        &self,
        uri: &str,
        language_id: &str,
    ) -> Result<Vec<ColorInformation>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.document_color(uri).await
        } else if BuiltinLanguageService::supports_language(language_id) {
            Ok(self.builtin.document_colors(uri, language_id))
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_color_presentations(
        &self,
        uri: &str,
        language_id: &str,
        color: LspColor,
        range: LspRange,
    ) -> Result<Vec<ColorPresentation>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.color_presentation(uri, color, range).await
        } else if BuiltinLanguageService::supports_language(language_id) {
            Ok(self.builtin.color_presentations(color, range))
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_document_diagnostic(
        &self,
        uri: &str,
        language_id: &str,
        identifier: Option<&str>,
        previous_result_id: Option<&str>,
    ) -> Result<Option<DocumentDiagnosticReport>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client
                .document_diagnostic(uri, identifier, previous_result_id)
                .await
        } else if BuiltinLanguageService::supports_language(language_id) {
            let items = self.builtin.diagnostics(uri);
            Ok(Some(DocumentDiagnosticReport::Full {
                result_id: None,
                items,
                related_documents: None,
            }))
        } else {
            Ok(None)
        }
    }

    pub async fn request_execute_command(
        &self,
        language_id: &str,
        command: &str,
        arguments: Option<Vec<Value>>,
    ) -> Result<Value, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.execute_command(command, arguments).await
        } else {
            Ok(Value::Null)
        }
    }

    pub async fn notify_did_change_configuration(&self, settings: Value) -> Result<(), LspError> {
        let clients: Vec<Arc<LspClient>> = self.clients.read().values().cloned().collect();
        for client in clients {
            let _ = client.did_change_configuration(settings.clone()).await;
        }
        Ok(())
    }

    pub async fn notify_did_change_watched_files(
        &self,
        changes: Vec<FileEvent>,
    ) -> Result<(), LspError> {
        let clients: Vec<Arc<LspClient>> = self.clients.read().values().cloned().collect();
        for client in clients {
            let _ = client.did_change_watched_files(changes.clone()).await;
        }
        Ok(())
    }

    pub fn semantic_tokens_legend(&self, language_id: &str) -> Option<SemanticTokensLegend> {
        self.get_client(language_id)?
            .server_capabilities()?
            .semantic_tokens_legend()
    }

    pub async fn request_signature_help(
        &self,
        uri: &str,
        language_id: &str,
        position: LspPosition,
    ) -> Result<Option<SignatureHelp>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.signature_help(uri, position).await
        } else {
            Ok(None)
        }
    }

    pub async fn request_references(
        &self,
        uri: &str,
        language_id: &str,
        position: LspPosition,
        include_declaration: bool,
    ) -> Result<Vec<LspLocation>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.references(uri, position, include_declaration).await
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_implementation(
        &self,
        uri: &str,
        language_id: &str,
        position: LspPosition,
    ) -> Result<Vec<LspLocation>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.implementation(uri, position).await
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_type_definition(
        &self,
        uri: &str,
        language_id: &str,
        position: LspPosition,
    ) -> Result<Vec<LspLocation>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.type_definition(uri, position).await
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_prepare_rename(
        &self,
        uri: &str,
        language_id: &str,
        position: LspPosition,
    ) -> Result<Option<PrepareRenameResult>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.prepare_rename(uri, position).await
        } else {
            Ok(None)
        }
    }

    /// How the running server for `language_id` supports rename: `None` when there is
    /// no server or it does not rename, `Some(true)` when it answers `prepareRename`, and
    /// `Some(false)` when it renames without a prepare step. A server whose capabilities
    /// are not known yet is taken to answer `prepareRename`.
    pub fn rename_support(&self, language_id: &str) -> Option<bool> {
        let client = self.get_client(language_id)?;
        let Some(caps) = client.server_capabilities() else {
            return Some(true);
        };
        match caps.rename_provider.as_ref()? {
            Value::Bool(false) | Value::Null => None,
            Value::Object(opts) => Some(
                opts.get("prepareProvider")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            ),
            _ => Some(false),
        }
    }

    pub async fn request_rename(
        &self,
        uri: &str,
        language_id: &str,
        position: LspPosition,
        new_name: &str,
    ) -> Result<Option<WorkspaceEdit>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.rename(uri, position, new_name).await
        } else {
            Ok(None)
        }
    }

    pub async fn request_semantic_tokens_full(
        &self,
        uri: &str,
        language_id: &str,
    ) -> Result<Option<SemanticTokens>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.semantic_tokens_full(uri).await
        } else {
            Ok(None)
        }
    }

    pub async fn request_semantic_tokens_range(
        &self,
        uri: &str,
        language_id: &str,
        range: LspRange,
    ) -> Result<Option<SemanticTokens>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.semantic_tokens_range(uri, range).await
        } else {
            Ok(None)
        }
    }

    pub async fn request_inlay_hints(
        &self,
        uri: &str,
        language_id: &str,
        range: LspRange,
    ) -> Result<Vec<InlayHint>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.inlay_hints(uri, range).await
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_code_lens(
        &self,
        uri: &str,
        language_id: &str,
    ) -> Result<Vec<CodeLens>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.code_lens(uri).await
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_code_lens_resolve(
        &self,
        language_id: &str,
        lens: &CodeLens,
    ) -> Result<Option<CodeLens>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.code_lens_resolve(lens).await.map(Some)
        } else {
            Ok(None)
        }
    }

    pub async fn request_document_links(
        &self,
        uri: &str,
        language_id: &str,
    ) -> Result<Vec<DocumentLink>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.document_links(uri).await
        } else if BuiltinLanguageService::supports_language(language_id) {
            Ok(self.builtin.document_links(uri, language_id))
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_prepare_call_hierarchy(
        &self,
        uri: &str,
        language_id: &str,
        position: LspPosition,
    ) -> Result<Vec<CallHierarchyItem>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.prepare_call_hierarchy(uri, position).await
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_call_hierarchy_incoming(
        &self,
        language_id: &str,
        item: &CallHierarchyItem,
    ) -> Result<Vec<CallHierarchyIncomingCall>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.call_hierarchy_incoming(item).await
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_call_hierarchy_outgoing(
        &self,
        language_id: &str,
        item: &CallHierarchyItem,
    ) -> Result<Vec<CallHierarchyOutgoingCall>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.call_hierarchy_outgoing(item).await
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_prepare_type_hierarchy(
        &self,
        uri: &str,
        language_id: &str,
        position: LspPosition,
    ) -> Result<Vec<TypeHierarchyItem>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.prepare_type_hierarchy(uri, position).await
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_type_hierarchy_supertypes(
        &self,
        language_id: &str,
        item: &TypeHierarchyItem,
    ) -> Result<Vec<TypeHierarchyItem>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.type_hierarchy_supertypes(item).await
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn request_type_hierarchy_subtypes(
        &self,
        language_id: &str,
        item: &TypeHierarchyItem,
    ) -> Result<Vec<TypeHierarchyItem>, LspError> {
        if let Some(client) = self.get_client(language_id) {
            client.type_hierarchy_subtypes(item).await
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn notify_workspace_folders_changed(
        &self,
        added: Vec<WorkspaceFolder>,
        removed: Vec<WorkspaceFolder>,
    ) -> Result<(), LspError> {
        let clients: Vec<Arc<LspClient>> = self.clients.read().values().cloned().collect();
        for client in clients {
            let _ = client
                .did_change_workspace_folders(added.clone(), removed.clone())
                .await;
        }
        Ok(())
    }

    pub fn register_client(&self, language_id: &str, client: Arc<LspClient>) {
        self.failed_languages.write().remove(language_id);
        self.clients.write().insert(language_id.to_string(), client);
    }

    pub async fn shutdown_all(&self) {
        let clients: Vec<Arc<LspClient>> = self.clients.write().drain().map(|(_, c)| c).collect();
        for client in clients {
            let _ = client.shutdown().await;
            let _ = client.exit().await;
        }
    }

    pub fn get_diagnostics(&self, uri: &str) -> Vec<LspDiagnostic> {
        let mut all = Vec::new();
        let clients = self.clients.read();
        for client in clients.values() {
            all.extend(client.get_diagnostics(uri));
        }
        all
    }

    pub fn get_all_diagnostics(&self) -> HashMap<String, Vec<LspDiagnostic>> {
        let mut map = HashMap::new();
        let clients = self.clients.read();
        for client in clients.values() {
            for (uri, diags) in client.get_all_diagnostics() {
                map.entry(uri).or_insert_with(Vec::new).extend(diags);
            }
        }
        map
    }
}

/// Converts a filesystem path into a normalized `file:///` URI.
pub fn path_to_file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if raw.starts_with("vscode-remote://") {
        // Remote workspace roots are already URIs (translated by the remote launcher).
        return raw.replace('\\', "/");
    }
    let without_verbatim = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix("//?/"))
        .unwrap_or(&raw);
    let forward = without_verbatim.replace('\\', "/");
    format!("file:///{}", forward.trim_start_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lsp_client_manager_configs() {
        let manager = LspClientManager::new();
        assert_eq!(manager.get_config("rust").unwrap().command, "rust-analyzer");
        assert_eq!(
            manager.get_config("typescript").unwrap().command,
            "typescript-language-server"
        );
        assert_eq!(
            manager.get_config("javascript").unwrap().command,
            "typescript-language-server"
        );
        assert_eq!(
            manager.get_config("python").unwrap().command,
            "pyright-langserver"
        );
        assert_eq!(
            manager.get_config("json").unwrap().command,
            "vscode-json-language-server"
        );
        assert_eq!(manager.get_config("go").unwrap().command, "gopls");

        let rust_triggers = manager.get_trigger_characters("rust");
        assert!(rust_triggers.contains(&'.'));
        assert!(rust_triggers.contains(&':'));

        assert!(manager.get_trigger_characters("go").contains(&'.'));
    }

    #[test]
    fn test_path_to_file_uri_normalization() {
        assert_eq!(
            path_to_file_uri(Path::new("/home/dev/project")),
            "file:///home/dev/project"
        );
        assert_eq!(
            path_to_file_uri(Path::new(r"C:\Users\dev\project")),
            "file:///C:/Users/dev/project"
        );
        assert_eq!(
            path_to_file_uri(Path::new(r"\\?\C:\Users\dev\project")),
            "file:///C:/Users/dev/project"
        );
    }

    /// Hand-test note N8: a server that exits while starting (rustup's shim without the
    /// rust-analyzer component) is reported in its own words, not "LSP client not running".
    #[tokio::test]
    async fn server_that_exits_while_starting_reports_its_own_error_text() {
        let message = "error: Unknown binary 'rust-analyzer' in official toolchain 'stable'.";
        #[cfg(windows)]
        let (command, args) = (
            "cmd",
            vec!["/C".to_string(), format!("echo {message} 1>&2 & exit 1")],
        );
        #[cfg(not(windows))]
        let (command, args) = (
            "sh",
            vec!["-c".to_string(), format!("echo \"{message}\" >&2; exit 1")],
        );
        let manager = LspClientManager::new();
        manager.register_config(LspServerConfig::new("rust", command, args, vec!['.']));

        let started = manager
            .ensure_server_for_language("rust", &std::env::temp_dir())
            .await
            .unwrap();
        assert!(started.is_none());
        let reason = manager.get_failure_reason("rust").unwrap();
        assert!(
            reason.contains("Unknown binary 'rust-analyzer' in official toolchain 'stable'"),
            "{reason}"
        );
        assert!(!reason.contains("not running"), "{reason}");
    }

    #[test]
    fn server_binary_missing_only_for_program_names_found_nowhere() {
        let manager = LspClientManager::new();
        manager.register_config(LspServerConfig::new(
            "css",
            "rustcode-test-missing-css-server",
            vec!["--stdio".to_string()],
            vec![':'],
        ));
        manager.register_config(LspServerConfig::new(
            "json",
            "./bin/json-server",
            Vec::new(),
            vec![':'],
        ));
        let root = std::env::temp_dir();
        assert!(manager.server_binary_missing("css", &root));
        // A configured path isn't looked up; starting it reports its own error.
        assert!(!manager.server_binary_missing("json", &root));
        assert!(!manager.server_binary_missing("unconfigured", &root));

        manager.record_failure("css", "not installed");
        assert_eq!(
            manager.get_failure_reason("css").as_deref(),
            Some("not installed")
        );
    }

    #[tokio::test]
    async fn test_ensure_server_for_language_caches_missing_binary_and_allows_attach() {
        use tokio::io::duplex;

        let manager = LspClientManager::new();
        manager.register_config(LspServerConfig::new(
            "go",
            "nonexistent-gopls-binary-xyz-99999",
            Vec::new(),
            vec!['.'],
        ));

        let workspace = std::env::temp_dir();

        // Unconfigured language returns Ok(None) without failing
        let unconfigured = manager
            .ensure_server_for_language("unconfigured-custom-lang", &workspace)
            .await
            .unwrap();
        assert!(unconfigured.is_none());
        assert!(!manager.is_language_failed("unconfigured-custom-lang"));

        // First open with missing binary fails non-fatally and caches the failure
        let first = manager
            .ensure_server_for_language("go", &workspace)
            .await
            .unwrap();
        assert!(first.is_none());
        assert!(manager.is_language_failed("go"));
        assert!(manager.get_failure_reason("go").is_some());

        // Second open returns cached Ok(None) without error/panic
        let second = manager
            .ensure_server_for_language("go", &workspace)
            .await
            .unwrap();
        assert!(second.is_none());

        // Attaching an existing/mock LspClient clears cached failure and succeeds
        let (_server_w, client_r) = duplex(1024);
        let (client_w, _server_r) = duplex(1024);
        let mock_client = Arc::new(LspClient::from_io(client_r, client_w));
        manager.attach_client("go", mock_client.clone());
        assert!(!manager.is_language_failed("go"));

        let attached = manager
            .ensure_server_for_language("go", &workspace)
            .await
            .unwrap();
        assert!(attached.is_some());
        assert!(Arc::ptr_eq(&attached.unwrap(), &mock_client));
    }

    #[tokio::test]
    async fn test_lsp_client_manager_multi_client_diagnostics_aggregation() {
        use crate::lsp::types::{DiagnosticSeverity, LspDiagnostic, LspPosition, LspRange};
        use tokio::io::duplex;

        let manager = LspClientManager::new();
        let (server_w1, client_r1) = duplex(1024);
        let (client_w1, _server_r1) = duplex(1024);
        let client1 = Arc::new(LspClient::from_io(client_r1, client_w1));

        let (server_w2, client_r2) = duplex(1024);
        let (client_w2, _server_r2) = duplex(1024);
        let client2 = Arc::new(LspClient::from_io(client_r2, client_w2));

        let diag1 = LspDiagnostic {
            range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 5)),
            severity: Some(DiagnosticSeverity::Error),
            message: "syntax error".to_string(),
            source: Some("rust-analyzer".to_string()),
            code: None,
        };
        let diag2 = LspDiagnostic {
            range: LspRange::new(LspPosition::new(0, 6), LspPosition::new(0, 10)),
            severity: Some(DiagnosticSeverity::Warning),
            message: "variable not snake_case".to_string(),
            source: Some("clippy".to_string()),
            code: None,
        };

        client1.set_diagnostics("file:///main.rs", vec![diag1]);
        client2.set_diagnostics("file:///main.rs", vec![diag2]);

        manager.register_client("rust", client1);
        manager.register_client("clippy", client2);

        // Verify get_diagnostics aggregates both clients
        let aggregated = manager.get_diagnostics("file:///main.rs");
        assert_eq!(aggregated.len(), 2);
        assert!(aggregated.iter().any(|d| d.source.as_deref() == Some("rust-analyzer")));
        assert!(aggregated.iter().any(|d| d.source.as_deref() == Some("clippy")));

        let all_map = manager.get_all_diagnostics();
        assert_eq!(all_map.get("file:///main.rs").unwrap().len(), 2);

        let _ = server_w1;
        let _ = server_w2;
    }

    #[tokio::test]
    async fn test_lsp_client_manager_formatting_and_code_actions_routing() {
        let manager = LspClientManager::new();
        // If no client registered, should return empty Vec
        let edits = manager
            .request_formatting("file:///test.rs", "rust", FormattingOptions::new(4, true))
            .await
            .unwrap();
        assert!(edits.is_empty());

        let actions = manager
            .request_code_actions(
                "file:///test.rs",
                "rust",
                LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 1)),
                CodeActionContext::default(),
            )
            .await
            .unwrap();
        assert!(actions.is_empty());
    }
}
