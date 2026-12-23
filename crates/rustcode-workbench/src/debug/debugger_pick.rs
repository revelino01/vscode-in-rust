//! VS Code's "Select debugger" flow for F5 with no launch configuration, and the entry that
//! "Create launch.json" / "Add Configuration..." writes for the chosen debugger.
//!
//! The lists are built here as plain data so the window only has to show them:
//! 1. [`select_debugger_items`]: suggested debuggers for the active language, the other
//!    installed debuggers, `More Node.js options...`, and `Install an extension for <lang>...`.
//! 2. [`configuration_choices`]: what to run with the chosen debugger (for Python: `Python
//!    File`, `Module`, `Remote Attach`, ...), each with the questions it still needs
//!    ([`ConfigInput`]).
//! 3. [`render_configuration`] / [`insert_configuration_into_launch_json`]: the launch.json text.

use rustcode_ext_host::manifest::DebuggerContribution;
use serde_json::{json, Map, Value};
use std::path::Path;

/// Debug type of the built-in JavaScript debugger (`js-debug` / Node Inspector bridge).
pub const BUILTIN_NODE_TYPE: &str = "node";
/// `pickAction` of a row that picks a debugger.
pub const PICK_DEBUGGER: &str = "debugger";
/// `pickAction` of the `More <debugger> options...` row.
pub const PICK_MORE_OPTIONS: &str = "moreOptions";
/// `pickAction` of the `Install an extension for <language>...` row.
pub const PICK_INSTALL: &str = "install";

const JS_LANGUAGES: &[&str] = &[
    "javascript",
    "typescript",
    "javascriptreact",
    "typescriptreact",
];

/// One debugger that F5 can offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebuggerEntry {
    pub debugger_type: String,
    pub label: String,
    pub languages: Vec<String>,
    pub builtin: bool,
}

/// The built-in Node.js debugger plus every labelled debugger that installed extensions
/// contribute, one per type. Debuggers without a label are internal, as in VS Code.
pub fn available_debuggers(contributed: &[DebuggerContribution]) -> Vec<DebuggerEntry> {
    let mut out = vec![DebuggerEntry {
        debugger_type: BUILTIN_NODE_TYPE.to_string(),
        label: "Node.js".to_string(),
        languages: JS_LANGUAGES.iter().map(|s| (*s).to_string()).collect(),
        builtin: true,
    }];
    for dbg in contributed {
        let Some(label) = dbg
            .label
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        else {
            continue;
        };
        let ty = dbg.debugger_type.trim();
        if ty.is_empty()
            || out.iter().any(|e| e.debugger_type == ty)
            || rustcode_protocols::dap::js_debug::JsDebugAdapterKind::is_js_debug_type(ty)
        {
            continue;
        }
        out.push(DebuggerEntry {
            debugger_type: ty.to_string(),
            label: label.to_string(),
            languages: dbg.languages.clone(),
            builtin: false,
        });
    }
    out
}

/// Rows of the `Select debugger` quick pick.
///
/// `active_lang` is the active editor's language id and `lang_name` its display name.
/// Debuggers for that language come first ("suggested"), then the other installed debuggers
/// by label, then `More Node.js options...`, then `Install an extension for <lang>...`.
/// The built-in Node.js row is only offered for JavaScript/TypeScript files; other files reach
/// it through `More Node.js options...`, as in VS Code.
pub fn select_debugger_items(
    contributed: &[DebuggerContribution],
    active_lang: Option<&str>,
    lang_name: Option<&str>,
) -> Vec<Value> {
    let debuggers = available_debuggers(contributed);
    let lang = active_lang.unwrap_or("");
    let row = |d: &DebuggerEntry| {
        json!({
            "label": d.label,
            "debugType": d.debugger_type,
            "pickAction": PICK_DEBUGGER,
        })
    };
    let (mut suggested, mut others): (Vec<&DebuggerEntry>, Vec<&DebuggerEntry>) = debuggers
        .iter()
        .partition(|d| !lang.is_empty() && d.languages.iter().any(|l| l == lang));
    others.retain(|d| !d.builtin);
    suggested.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()));
    others.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()));

    let mut items = Vec::new();
    if !suggested.is_empty() {
        items.push(json!({ "kind": -1, "label": "suggested" }));
        items.extend(suggested.iter().map(|d| row(d)));
        if !others.is_empty() {
            items.push(json!({ "kind": -1, "label": "" }));
        }
    }
    items.extend(others.iter().map(|d| row(d)));
    items.push(json!({
        "label": "More Node.js options...",
        "debugType": BUILTIN_NODE_TYPE,
        "pickAction": PICK_MORE_OPTIONS,
    }));
    items.push(json!({ "kind": -1, "label": "" }));
    let install_label = match lang_name.filter(|n| !n.trim().is_empty() && lang != "plaintext") {
        Some(name) => format!("Install an extension for {name}..."),
        None => "Install extension...".to_string(),
    };
    items.push(json!({
        "label": install_label,
        "pickAction": PICK_INSTALL,
        "searchText": lang_name.unwrap_or(""),
    }));
    items
}

/// Kind of answer a [`ConfigInput`] asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigInputKind {
    Text,
    Port,
    /// Command-line arguments, split into a JSON array.
    Args,
}

/// One question to answer before a configuration can run, such as a module name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigInput {
    /// Dotted path of the attribute to fill, such as `module` or `connect.port`.
    pub key: String,
    pub prompt: String,
    pub default: String,
    pub kind: ConfigInputKind,
}

impl ConfigInput {
    fn new(key: &str, prompt: &str, default: &str, kind: ConfigInputKind) -> Self {
        Self {
            key: key.to_string(),
            prompt: prompt.to_string(),
            default: default.to_string(),
            kind,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "key": self.key,
            "prompt": self.prompt,
            "default": self.default,
            "kind": match self.kind {
                ConfigInputKind::Text => "text",
                ConfigInputKind::Port => "port",
                ConfigInputKind::Args => "args",
            },
        })
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        let s = |k: &str| {
            value
                .get(k)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let kind = match value.get("kind").and_then(Value::as_str) {
            Some("port") => ConfigInputKind::Port,
            Some("args") => ConfigInputKind::Args,
            _ => ConfigInputKind::Text,
        };
        let key = s("key");
        (!key.is_empty()).then(|| Self {
            key,
            prompt: s("prompt"),
            default: s("default"),
            kind,
        })
    }
}

/// One row of the second list ("what to run").
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigChoice {
    pub label: String,
    pub description: String,
    /// The configuration, attributes in the order they are written to launch.json.
    pub config: Vec<(String, Value)>,
    pub inputs: Vec<ConfigInput>,
}

impl ConfigChoice {
    fn new(label: &str, description: &str, config: Vec<(&str, Value)>) -> Self {
        Self {
            label: label.to_string(),
            description: description.to_string(),
            config: config
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
            inputs: Vec::new(),
        }
    }

    fn with_input(mut self, input: ConfigInput) -> Self {
        self.inputs.push(input);
        self
    }

    /// The configuration as a quick-pick payload (`[[key, value], ...]`, order kept).
    pub fn config_to_json(&self) -> Value {
        Value::Array(self.config.iter().map(|(k, v)| json!([k, v])).collect())
    }

    pub fn to_pick_item(&self) -> Value {
        json!({
            "label": self.label,
            "description": self.description,
            "config": self.config_to_json(),
            "inputs": self.inputs.iter().map(ConfigInput::to_json).collect::<Vec<_>>(),
        })
    }
}

/// Read back the ordered configuration written by [`ConfigChoice::config_to_json`].
pub fn config_from_json(value: &Value) -> Vec<(String, Value)> {
    value
        .as_array()
        .map(|pairs| {
            pairs
                .iter()
                .filter_map(|pair| {
                    let key = pair.get(0)?.as_str()?.to_string();
                    Some((key, pair.get(1).cloned().unwrap_or(Value::Null)))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn is_python_type(debug_type: &str) -> bool {
    matches!(debug_type, "debugpy" | "python")
}

fn python_choices(ty: &str) -> Vec<ConfigChoice> {
    let ty = Value::String(ty.to_string());
    vec![
        ConfigChoice::new(
            "Python File",
            "Debug the currently active Python file",
            vec![
                ("name", json!("Python Debugger: Current File")),
                ("type", ty.clone()),
                ("request", json!("launch")),
                ("program", json!("${file}")),
                ("console", json!("integratedTerminal")),
            ],
        ),
        ConfigChoice::new(
            "Python File with Arguments",
            "Debug the currently active Python file with arguments",
            vec![
                (
                    "name",
                    json!("Python Debugger: Current File with Arguments"),
                ),
                ("type", ty.clone()),
                ("request", json!("launch")),
                ("program", json!("${file}")),
                ("console", json!("integratedTerminal")),
                ("args", json!([])),
            ],
        )
        .with_input(ConfigInput::new(
            "args",
            "Enter the command-line arguments for the Python file",
            "",
            ConfigInputKind::Args,
        )),
        ConfigChoice::new(
            "Module",
            "Debug a Python module by invoking it with '-m'",
            vec![
                ("name", json!("Python Debugger: Module")),
                ("type", ty.clone()),
                ("request", json!("launch")),
                ("module", json!("")),
            ],
        )
        .with_input(ConfigInput::new(
            "module",
            "Enter a Python module/package name",
            "enter-your-module-name",
            ConfigInputKind::Text,
        )),
        ConfigChoice::new(
            "Remote Attach",
            "Attach to a remote debug server",
            vec![
                ("name", json!("Python Debugger: Remote Attach")),
                ("type", ty),
                ("request", json!("attach")),
                ("connect", json!({ "host": "localhost", "port": 5678 })),
                (
                    "pathMappings",
                    json!([{ "localRoot": "${workspaceFolder}", "remoteRoot": "." }]),
                ),
            ],
        )
        .with_input(ConfigInput::new(
            "connect.host",
            "Enter a valid host name or IP address",
            "localhost",
            ConfigInputKind::Text,
        ))
        .with_input(ConfigInput::new(
            "connect.port",
            "Enter the port number that the debug server is listening on",
            "5678",
            ConfigInputKind::Port,
        )),
    ]
}

fn node_launch_program() -> ConfigChoice {
    ConfigChoice::new(
        "Launch Program",
        "Run the active file with Node.js",
        vec![
            ("type", json!("node")),
            ("request", json!("launch")),
            ("name", json!("Launch Program")),
            ("program", json!("${file}")),
            ("skipFiles", json!(["<node_internals>/**"])),
        ],
    )
}

/// `npm` scripts of `package.json` in `root`, as js-debug's "Run Script: <name>" entries.
fn npm_script_choices(root: Option<&Path>) -> Vec<ConfigChoice> {
    let Some(root) = root else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(root.join("package.json")) else {
        return Vec::new();
    };
    let Ok(pkg) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let Some(scripts) = pkg.get("scripts").and_then(Value::as_object) else {
        return Vec::new();
    };
    scripts
        .keys()
        .map(|name| {
            ConfigChoice::new(
                &format!("Run Script: {name}"),
                &format!("npm run {name}"),
                vec![
                    ("type", json!("node-terminal")),
                    ("name", json!(format!("Run Script: {name}"))),
                    ("request", json!("launch")),
                    ("command", json!(format!("npm run {name}"))),
                    ("cwd", json!("${workspaceFolder}")),
                ],
            )
        })
        .collect()
}

fn ordered_from_object(obj: &Map<String, Value>) -> Vec<(String, Value)> {
    // Keep VS Code's usual leading attributes first, the rest alphabetically.
    let mut out: Vec<(String, Value)> = Vec::new();
    for key in ["name", "type", "request"] {
        if let Some(v) = obj.get(key) {
            out.push((key.to_string(), v.clone()));
        }
    }
    for (k, v) in obj {
        if !matches!(k.as_str(), "name" | "type" | "request") {
            out.push((k.clone(), v.clone()));
        }
    }
    out
}

/// What can run with `debug_type`: the second list after `Select debugger`.
///
/// `more_options` is the `More Node.js options...` row. `root` is the first workspace folder,
/// used for `npm` scripts and Cargo projects.
pub fn configuration_choices(
    debug_type: &str,
    label: &str,
    contribution: Option<&DebuggerContribution>,
    root: Option<&Path>,
    more_options: bool,
) -> Vec<ConfigChoice> {
    if debug_type == BUILTIN_NODE_TYPE {
        if more_options {
            let mut choices = npm_script_choices(root);
            choices.push(node_launch_program());
            return choices;
        }
        return vec![node_launch_program()];
    }
    if is_python_type(debug_type) {
        return python_choices(debug_type);
    }
    if matches!(debug_type, "lldb" | "codelldb")
        && root.is_some_and(|r| r.join("Cargo.toml").is_file())
    {
        return vec![ConfigChoice::new(
            "Debug executable",
            "Build with Cargo and debug the binary",
            vec![
                ("type", json!(debug_type)),
                ("request", json!("launch")),
                ("name", json!("Debug executable")),
                ("cargo", json!({ "args": ["build"] })),
                ("args", json!([])),
                ("cwd", json!("${workspaceFolder}")),
            ],
        )];
    }
    let initial: Vec<ConfigChoice> = contribution
        .and_then(|c| c.initial_configurations.as_ref())
        .map(|init| match init {
            Value::Array(arr) => arr.clone(),
            obj @ Value::Object(_) => vec![obj.clone()],
            _ => Vec::new(),
        })
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| {
            let obj = v.as_object()?;
            let name = obj.get("name")?.as_str()?.to_string();
            obj.get("type")?.as_str()?;
            obj.get("request")?.as_str()?;
            Some(ConfigChoice {
                label: name,
                description: String::new(),
                config: ordered_from_object(obj),
                inputs: Vec::new(),
            })
        })
        .collect();
    if !initial.is_empty() {
        return initial;
    }
    vec![ConfigChoice::new(
        label,
        "",
        vec![
            ("type", json!(debug_type)),
            ("request", json!("launch")),
            ("name", json!(label)),
            ("program", json!("${file}")),
        ],
    )]
}

/// Split command-line arguments, honouring double and single quotes.
pub fn split_args(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has_token = false;
    for ch in text.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                has_token = true;
            }
            None if ch.is_whitespace() => {
                if has_token {
                    out.push(std::mem::take(&mut cur));
                    has_token = false;
                }
            }
            None => {
                cur.push(ch);
                has_token = true;
            }
        }
    }
    if has_token {
        out.push(cur);
    }
    out
}

/// Fill `input` with the user's `answer` (empty means the default). Errors for an invalid
/// port.
pub fn apply_input(
    config: &mut [(String, Value)],
    input: &ConfigInput,
    answer: &str,
) -> Result<(), String> {
    let answer = answer.trim();
    let answer = if answer.is_empty() {
        input.default.as_str()
    } else {
        answer
    };
    let value = match input.kind {
        ConfigInputKind::Text => Value::String(answer.to_string()),
        ConfigInputKind::Args => {
            Value::Array(split_args(answer).into_iter().map(Value::String).collect())
        }
        ConfigInputKind::Port => match answer.parse::<u16>() {
            Ok(port) if port != 0 => json!(port),
            _ => return Err(format!("'{answer}' is not a valid port number.")),
        },
    };
    let mut parts = input.key.split('.');
    let top = parts.next().unwrap_or_default();
    let rest: Vec<&str> = parts.collect();
    let slot = match config.iter_mut().find(|(k, _)| k == top) {
        Some((_, v)) => v,
        None => return Ok(()),
    };
    if rest.is_empty() {
        *slot = value;
        return Ok(());
    }
    let mut target = slot;
    for (i, part) in rest.iter().enumerate() {
        if !target.is_object() {
            *target = Value::Object(Map::new());
        }
        let obj = target.as_object_mut().expect("object");
        if i + 1 == rest.len() {
            obj.insert((*part).to_string(), value);
            return Ok(());
        }
        target = obj
            .entry((*part).to_string())
            .or_insert(Value::Object(Map::new()));
    }
    Ok(())
}

/// The configuration as a JSON object (for launching).
pub fn config_to_object(config: &[(String, Value)]) -> Value {
    Value::Object(config.iter().cloned().collect())
}

fn render_value(value: &Value, indent: &str) -> String {
    match value {
        Value::Array(items) if items.iter().all(|v| !v.is_object() && !v.is_array()) => {
            let parts: Vec<String> = items.iter().map(|v| v.to_string()).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::Object(_) | Value::Array(_) => {
            let mut buf = Vec::new();
            let fmt = serde_json::ser::PrettyFormatter::with_indent(b"\t");
            let mut ser = serde_json::Serializer::with_formatter(&mut buf, fmt);
            serde::Serialize::serialize(value, &mut ser).expect("serialize json");
            let text = String::from_utf8(buf).unwrap_or_default();
            text.replace('\n', &format!("\n{indent}"))
        }
        other => other.to_string(),
    }
}

/// One configuration as launch.json text, its braces at `indent` (VS Code uses two tabs).
pub fn render_configuration(config: &[(String, Value)], indent: &str) -> String {
    let inner = format!("{indent}\t");
    let fields: Vec<String> = config
        .iter()
        .map(|(k, v)| {
            format!(
                "{inner}{}: {}",
                Value::String(k.clone()),
                render_value(v, &inner)
            )
        })
        .collect();
    format!("{{\n{}\n{indent}}}", fields.join(",\n"))
}

/// A new launch.json holding `config`, in VS Code's layout.
pub fn new_launch_json(config: &[(String, Value)]) -> String {
    format!(
        "{{\n\
         \t// Use IntelliSense to learn about possible attributes.\n\
         \t// Hover to view descriptions of existing attributes.\n\
         \t// For more information, visit: https://go.microsoft.com/fwlink/?linkid=830387\n\
         \t\"version\": \"0.2.0\",\n\
         \t\"configurations\": [\n\
         \t\t{}\n\
         \t]\n\
         }}\n",
        render_configuration(config, "\t\t")
    )
}

/// Byte ranges of the code in `text` that is not inside a string or a comment, as a mask.
fn code_mask(text: &str) -> Vec<bool> {
    let bytes = text.as_bytes();
    let mut mask = vec![true; bytes.len()];
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                let start = i;
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                let end = (i + 1).min(bytes.len());
                // Keep the quotes themselves as code so keys can be matched.
                for m in &mut mask[start + 1..end.saturating_sub(1).max(start + 1)] {
                    *m = false;
                }
                i = end;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    mask[i] = false;
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let start = i;
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                let end = (i + 2).min(bytes.len());
                for m in &mut mask[start..end] {
                    *m = false;
                }
                i = end;
            }
            _ => i += 1,
        }
    }
    mask
}

/// Add `config` to the `"configurations"` array of an existing launch.json, keeping the rest
/// of the file (comments included). Returns the new text and the byte offset of the new
/// entry's `{`, or `None` when the file has no top-level `"configurations"` array to extend.
pub fn insert_configuration_into_launch_json(
    text: &str,
    config: &[(String, Value)],
) -> Option<(String, usize)> {
    let mask = code_mask(text);
    let bytes = text.as_bytes();
    let key = "\"configurations\"";
    let skip_blank = |mut i: usize| {
        while i < bytes.len() && (!mask[i] || bytes[i].is_ascii_whitespace()) {
            i += 1;
        }
        i
    };
    let mut search = 0;
    let open = loop {
        let at = search + text[search..].find(key)?;
        search = at + key.len();
        // Only the top-level key: a compound's "configurations" is nested deeper.
        let depth: i32 = (0..at)
            .filter(|&j| mask[j])
            .map(|j| match bytes[j] {
                b'{' | b'[' => 1,
                b'}' | b']' => -1,
                _ => 0,
            })
            .sum();
        if !mask[at] || depth != 1 {
            continue;
        }
        let colon = skip_blank(at + key.len());
        if bytes.get(colon) != Some(&b':') {
            continue;
        }
        let bracket = skip_blank(colon + 1);
        if bytes.get(bracket) == Some(&b'[') {
            break bracket;
        }
        return None;
    };
    let mut depth = 0i32;
    let mut close = None;
    for (j, &b) in bytes.iter().enumerate().skip(open) {
        if !mask[j] {
            continue;
        }
        match b {
            b'[' | b'{' => depth += 1,
            b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(j);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close?;
    let last_code = (open + 1..close)
        .rev()
        .find(|&j| mask[j] && !bytes[j].is_ascii_whitespace());
    let entry = render_configuration(config, "\t\t");
    match last_code {
        None => {
            // Empty array (maybe only comments inside): put the entry on its own line.
            let mut out = String::with_capacity(text.len() + entry.len() + 8);
            out.push_str(&text[..open + 1]);
            let inner = text[open + 1..close].trim_end();
            out.push_str(inner);
            out.push_str("\n\t\t");
            let at = out.len();
            out.push_str(&entry);
            out.push_str("\n\t");
            out.push_str(&text[close..]);
            Some((out, at))
        }
        Some(last) => {
            let mut out = String::with_capacity(text.len() + entry.len() + 8);
            out.push_str(&text[..=last]);
            if bytes[last] != b',' {
                out.push(',');
            }
            out.push_str("\n\t\t");
            let at = out.len();
            out.push_str(&entry);
            out.push_str(&text[last + 1..]);
            Some((out, at))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn debugpy() -> DebuggerContribution {
        DebuggerContribution {
            debugger_type: "debugpy".to_string(),
            label: Some("Python Debugger".to_string()),
            languages: vec!["python".to_string()],
            ..Default::default()
        }
    }

    fn labels(items: &[Value]) -> Vec<String> {
        items
            .iter()
            .filter(|v| v.get("kind").is_none())
            .map(|v| v["label"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn select_debugger_lists_installed_debuggers_and_install_row() {
        let cmake = DebuggerContribution {
            debugger_type: "cmake".to_string(),
            label: Some("CMake Debugger".to_string()),
            ..Default::default()
        };
        let hidden = DebuggerContribution {
            debugger_type: "internal".to_string(),
            ..Default::default()
        };
        let items =
            select_debugger_items(&[cmake, debugpy(), hidden], Some("python"), Some("Python"));
        assert_eq!(
            labels(&items),
            vec![
                "Python Debugger",
                "CMake Debugger",
                "More Node.js options...",
                "Install an extension for Python...",
            ]
        );
        assert_eq!(items[0]["label"], "suggested");
        assert_eq!(items[1]["debugType"], "debugpy");
        assert_eq!(items.last().unwrap()["pickAction"], PICK_INSTALL);
    }

    #[test]
    fn select_debugger_suggests_node_for_javascript() {
        let items = select_debugger_items(&[debugpy()], Some("javascript"), Some("JavaScript"));
        assert_eq!(
            labels(&items),
            vec![
                "Node.js",
                "Python Debugger",
                "More Node.js options...",
                "Install an extension for JavaScript...",
            ]
        );
        let none = select_debugger_items(&[], None, None);
        assert_eq!(
            labels(&none),
            vec!["More Node.js options...", "Install extension..."]
        );
    }

    #[test]
    fn python_second_list_and_inputs() {
        let choices = configuration_choices("debugpy", "Python Debugger", None, None, false);
        let names: Vec<&str> = choices.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Python File",
                "Python File with Arguments",
                "Module",
                "Remote Attach"
            ]
        );
        let file = &choices[0];
        assert!(file.inputs.is_empty());
        assert_eq!(
            config_to_object(&file.config),
            json!({
                "name": "Python Debugger: Current File",
                "type": "debugpy",
                "request": "launch",
                "program": "${file}",
                "console": "integratedTerminal"
            })
        );

        let mut remote = choices[3].config.clone();
        apply_input(&mut remote, &choices[3].inputs[0], "10.0.0.2").unwrap();
        assert!(apply_input(&mut remote, &choices[3].inputs[1], "abc").is_err());
        apply_input(&mut remote, &choices[3].inputs[1], "").unwrap();
        let obj = config_to_object(&remote);
        assert_eq!(obj["connect"], json!({ "host": "10.0.0.2", "port": 5678 }));
        assert_eq!(obj["request"], "attach");

        let mut args = choices[1].config.clone();
        apply_input(&mut args, &choices[1].inputs[0], "--name \"a b\" -v").unwrap();
        assert_eq!(
            config_to_object(&args)["args"],
            json!(["--name", "a b", "-v"])
        );
    }

    #[test]
    fn node_choices_and_npm_scripts() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"build":"tsc","start":"node ."}}"#,
        )
        .unwrap();
        let direct = configuration_choices("node", "Node.js", None, Some(dir.path()), false);
        assert_eq!(direct.len(), 1);
        assert_eq!(
            config_to_object(&direct[0].config),
            json!({
                "type": "node",
                "request": "launch",
                "name": "Launch Program",
                "program": "${file}",
                "skipFiles": ["<node_internals>/**"]
            })
        );
        let more = configuration_choices("node", "Node.js", None, Some(dir.path()), true);
        let names: Vec<&str> = more.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            names,
            vec!["Run Script: build", "Run Script: start", "Launch Program"]
        );
        assert_eq!(
            config_to_object(&more[0].config)["command"],
            "npm run build"
        );
    }

    #[test]
    fn contributed_initial_configurations_are_offered() {
        let contrib = DebuggerContribution {
            debugger_type: "coreclr".to_string(),
            label: Some("C#".to_string()),
            initial_configurations: Some(json!([
                { "name": ".NET Core Launch", "type": "coreclr", "request": "launch", "program": "${workspaceFolder}/bin/app.dll" }
            ])),
            ..Default::default()
        };
        let choices = configuration_choices("coreclr", "C#", Some(&contrib), None, false);
        assert_eq!(choices.len(), 1);
        assert_eq!(
            choices[0].config[0],
            ("name".to_string(), json!(".NET Core Launch"))
        );
        assert_eq!(choices[0].config[1].0, "type");
        let fallback = configuration_choices("cmake", "CMake Debugger", None, None, false);
        assert_eq!(config_to_object(&fallback[0].config)["type"], "cmake");
    }

    #[test]
    fn new_launch_json_is_valid_and_ordered() {
        let choices = python_choices("debugpy");
        let text = new_launch_json(&choices[0].config);
        let expected = "\t\"configurations\": [\n\t\t{\n\t\t\t\"name\": \"Python Debugger: Current File\",\n\t\t\t\"type\": \"debugpy\",\n\t\t\t\"request\": \"launch\",\n\t\t\t\"program\": \"${file}\",\n\t\t\t\"console\": \"integratedTerminal\"\n\t\t}\n\t]\n}\n";
        assert!(text.ends_with(expected), "{text}");
        let parsed = rustcode_protocols::dap::parse_launch_json(&text).unwrap();
        assert_eq!(parsed.configurations.len(), 1);
        assert_eq!(parsed.configurations[0].adapter_type, "debugpy");
        assert_eq!(parsed.configurations[0].program.as_deref(), Some("${file}"));

        let remote = new_launch_json(&choices[3].config);
        let parsed = rustcode_protocols::dap::parse_launch_json(&remote).unwrap();
        assert_eq!(parsed.configurations[0].extra["connect"]["port"], 5678);
    }

    #[test]
    fn insert_into_empty_and_filled_configurations() {
        let node = node_launch_program();
        let empty = "{\n\t// keep me\n\t\"version\": \"0.2.0\",\n\t\"configurations\": []\n}\n";
        let (out, at) = insert_configuration_into_launch_json(empty, &node.config).unwrap();
        assert!(out.contains("// keep me"));
        assert_eq!(&out[at..at + 1], "{");
        let parsed = rustcode_protocols::dap::parse_launch_json(&out).unwrap();
        assert_eq!(parsed.configurations.len(), 1);
        assert_eq!(parsed.configurations[0].name, "Launch Program");

        let python = python_choices("debugpy");
        let (out2, _) = insert_configuration_into_launch_json(&out, &python[0].config).unwrap();
        let parsed = rustcode_protocols::dap::parse_launch_json(&out2).unwrap();
        let names: Vec<&str> = parsed
            .configurations
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(
            names,
            vec!["Launch Program", "Python Debugger: Current File"]
        );

        // A trailing comma and a commented-out "configurations" key are handled.
        let tricky = "{\n\t// \"configurations\": [1],\n\t\"configurations\": [\n\t\t{\"name\": \"a [x]\", \"type\": \"node\", \"request\": \"launch\"},\n\t]\n}";
        let (out3, _) = insert_configuration_into_launch_json(tricky, &node.config).unwrap();
        let parsed = rustcode_protocols::dap::parse_launch_json(&out3).unwrap();
        assert_eq!(parsed.configurations.len(), 2);
        assert!(insert_configuration_into_launch_json("{}", &node.config).is_none());
    }
}
