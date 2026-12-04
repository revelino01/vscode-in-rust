//! Debug Adapter Protocol (DAP) types, bidirectional client, `launch.json`, and `js-debug` bridge.

pub mod client;
pub mod js_debug;
pub mod launch;
pub mod types;

pub use client::{
    DapClient, DapError, DapEventListener, DapReverseRequestHandler, DapStderrListener,
    DapTypedEventListener, RunInTerminalHandler, StartDebuggingHandler,
};
pub use js_debug::{
    find_node_binary, launch_dap_for_config, launch_js_debug, parse_dap_server_listen_addr,
    resolve_js_debug_adapter, spawn_dap_debug_server, spawn_node_inspector_dap_bridge,
    JsDebugAdapterKind, JsDebugResolution, JsDebugSearchOptions, JsDebugServerSource,
};
pub use launch::{
    discover_workspace_launch_configs, expand_launch_variables, load_launch_json,
    parse_code_workspace_launch, parse_launch_json, strip_jsonc, CompoundConfigRef,
    CompoundConfiguration, DynamicVarResolver, FolderLaunchConfigs, LaunchConfigError,
    LaunchConfigFile, LaunchConfiguration, LaunchInput, LaunchPresentation, LaunchRequestKind,
    LaunchVariableContext, PickStringOption, ResolvedCompoundLaunch,
};
pub use types::*;
