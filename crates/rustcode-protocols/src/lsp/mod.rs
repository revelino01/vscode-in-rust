//! Language Server Protocol (LSP 3.17) types, framed stdio transport, client lifecycle,
//! built-in core language services, and multi-server manager.

pub mod builtin_languages;
pub mod client;
pub mod manager;
pub mod types;

pub use builtin_languages::{
    css_color_presentations, css_extract_colors, default_language_server_configs,
    discover_standard_servers, emmet_html_abbreviation_start, expand_emmet_css, expand_emmet_html,
    format_json_document, json_diagnostics, resolve_server_binary, BuiltinLanguageService,
    DiscoveredServerStatus, ResolvedServerBinary, ServerBinarySource,
};
pub use client::{
    ApplyEditHandler, ConfigurationProvider, DiagnosticsListener, LogMessageListener, LspClient,
    LspError, NotificationListener, ProgressListener, RefreshListener, ServerRequestHandler,
    ShowMessageListener, ShowMessageRequestHandler, StderrListener,
};
pub use crate::codec::{
    decode_framed_message, encode_framed_message, read_framed_message, write_framed_message,
};
pub use manager::{
    LspClientManager, LspLaunchFuture, LspServerConfig, LspServerLauncher, ManagerStderrListener,
};
pub use types::*;
