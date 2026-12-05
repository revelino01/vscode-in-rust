//! Built-in auto-detected task providers for `npm`, `cargo`, `tsc`, `gulp`, `grunt`, and `jake`.
//!
//! Scans real workspace configuration files (`package.json` + lockfiles, `Cargo.toml`,
//! `tsconfig.json`, `gulpfile.*`, `Gruntfile.*`, `Jakefile*`) and also resolves typed task
//! entries declared in `.vscode/tasks.json`.

use crate::tasks::{
    ProblemMatcherField, TaskArg, TaskDefinition, TaskGroupKind, TaskGroupSpec, TaskType,
};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodePackageManager {
    Npm,
    Pnpm,
    Yarn,
    Bun,
}

impl NodePackageManager {
    pub fn executable(&self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::Yarn => "yarn",
            Self::Bun => "bun",
        }
    }
}

/// Detects the workspace's Node package manager using lockfiles and `package.json`'s
/// `packageManager` field (`pnpm` > `yarn` > `bun` > `npm`).
pub fn detect_node_package_manager(
    workspace_root: &Path,
    package_json: Option<&Value>,
) -> NodePackageManager {
    if let Some(pm) = package_json
        .and_then(|v| v.get("packageManager"))
        .and_then(Value::as_str)
    {
        let lower = pm.trim().to_ascii_lowercase();
        if lower.starts_with("pnpm") {
            return NodePackageManager::Pnpm;
        }
        if lower.starts_with("yarn") {
            return NodePackageManager::Yarn;
        }
        if lower.starts_with("bun") {
            return NodePackageManager::Bun;
        }
        if lower.starts_with("npm") {
            return NodePackageManager::Npm;
        }
    }
    if workspace_root.join("pnpm-lock.yaml").is_file() {
        NodePackageManager::Pnpm
    } else if workspace_root.join("yarn.lock").is_file() {
        NodePackageManager::Yarn
    } else if workspace_root.join("bun.lockb").is_file()
        || workspace_root.join("bun.lock").is_file()
    {
        NodePackageManager::Bun
    } else {
        NodePackageManager::Npm
    }
}

/// A task discovered automatically from workspace project files.
#[derive(Debug, Clone, PartialEq)]
pub struct DetectedTask {
    pub provider: String,
    pub definition: TaskDefinition,
}

/// Runs all built-in task providers (`npm`, `cargo`, `tsc`, `gulp`, `grunt`, `jake`)
/// against `workspace_root`.
pub fn detect_workspace_tasks(workspace_root: &Path) -> Vec<DetectedTask> {
    let mut out = Vec::new();
    out.extend(detect_npm_tasks(workspace_root));
    out.extend(detect_cargo_tasks(workspace_root));
    out.extend(detect_tsc_tasks(workspace_root));
    out.extend(detect_gulp_tasks(workspace_root));
    out.extend(detect_grunt_tasks(workspace_root));
    out.extend(detect_jake_tasks(workspace_root));
    out
}

/// Detects `npm` / `pnpm` / `yarn` / `bun` script tasks from `package.json`.
pub fn detect_npm_tasks(workspace_root: &Path) -> Vec<DetectedTask> {
    let pkg_path = workspace_root.join("package.json");
    let Ok(raw) = std::fs::read_to_string(&pkg_path) else {
        return Vec::new();
    };
    let Ok(json_val) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let Some(scripts) = json_val.get("scripts").and_then(Value::as_object) else {
        return Vec::new();
    };
    let pm = detect_node_package_manager(workspace_root, Some(&json_val));
    let exe = pm.executable();

    let mut names: Vec<&String> = scripts.keys().collect();
    names.sort();
    let mut tasks = Vec::with_capacity(names.len());
    for name in names {
        let detail = scripts
            .get(name)
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let lower = name.to_ascii_lowercase();
        let group = if lower == "build" || lower == "compile" || lower.starts_with("build:") {
            Some(TaskGroupSpec::Kind(TaskGroupKind::Build))
        } else if lower == "test" || lower.starts_with("test:") {
            Some(TaskGroupSpec::Kind(TaskGroupKind::Test))
        } else {
            None
        };
        let mut extra = serde_json::Map::new();
        extra.insert("script".to_string(), json!(name));
        let args = if pm == NodePackageManager::Yarn {
            vec![TaskArg::String(name.clone())]
        } else {
            vec![TaskArg::String("run".into()), TaskArg::String(name.clone())]
        };
        tasks.push(DetectedTask {
            provider: "npm".to_string(),
            definition: TaskDefinition {
                label: format!("npm: {name}"),
                task_type: Some(TaskType::Other("npm".to_string())),
                command: Some(exe.to_string()),
                args,
                group,
                detail,
                is_background: Some(lower.contains("watch")),
                extra,
                ..TaskDefinition::default()
            },
        });
    }
    tasks
}

/// Detects `cargo` tasks (`build`, `check`, `test`, `clippy`, `run`, `bench`) from `Cargo.toml`.
pub fn detect_cargo_tasks(workspace_root: &Path) -> Vec<DetectedTask> {
    let manifest_path = workspace_root.join("Cargo.toml");
    let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
        return Vec::new();
    };
    let is_workspace = raw.contains("[workspace]");
    let has_package = raw.contains("[package]");
    if !is_workspace && !has_package {
        return Vec::new();
    }

    let specs: &[(&str, &str, Option<TaskGroupKind>)] = &[
        ("build", "Compile the current package", Some(TaskGroupKind::Build)),
        ("check", "Analyze the current package without codegen", Some(TaskGroupKind::Build)),
        ("test", "Execute unit and integration tests", Some(TaskGroupKind::Test)),
        ("clippy", "Run Clippy lints", None),
        ("run", "Run the default binary target", None),
        ("bench", "Execute benchmark targets", None),
    ];

    specs
        .iter()
        .map(|(subcmd, detail, group_kind)| {
            let mut extra = serde_json::Map::new();
            extra.insert("subcommand".to_string(), json!(subcmd));
            DetectedTask {
                provider: "cargo".to_string(),
                definition: TaskDefinition {
                    label: format!("cargo: {subcmd}"),
                    task_type: Some(TaskType::Other("cargo".to_string())),
                    command: Some("cargo".to_string()),
                    args: vec![TaskArg::String((*subcmd).to_string())],
                    group: group_kind.clone().map(TaskGroupSpec::Kind),
                    problem_matcher: Some(ProblemMatcherField::Single("$rustc".to_string())),
                    detail: Some((*detail).to_string()),
                    extra,
                    ..TaskDefinition::default()
                },
            }
        })
        .collect()
}

/// Detects `tsc` build and watch tasks from `tsconfig.json`.
pub fn detect_tsc_tasks(workspace_root: &Path) -> Vec<DetectedTask> {
    let mut configs = Vec::new();
    if workspace_root.join("tsconfig.json").is_file() {
        configs.push("tsconfig.json".to_string());
    }
    if let Ok(entries) = std::fs::read_dir(workspace_root) {
        let mut extra_cfgs = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("tsconfig.") && name.ends_with(".json") && entry.path().is_file() {
                extra_cfgs.push(name);
            }
        }
        extra_cfgs.sort();
        configs.extend(extra_cfgs);
    }

    let mut tasks = Vec::new();
    for cfg_name in configs {
        let mut build_extra = serde_json::Map::new();
        build_extra.insert("tsconfig".to_string(), json!(cfg_name));
        tasks.push(DetectedTask {
            provider: "tsc".to_string(),
            definition: TaskDefinition {
                label: format!("tsc: build - {cfg_name}"),
                task_type: Some(TaskType::Other("typescript".to_string())),
                command: Some("tsc".to_string()),
                args: vec![TaskArg::String("-p".into()), TaskArg::String(cfg_name.clone())],
                group: Some(TaskGroupSpec::Kind(TaskGroupKind::Build)),
                problem_matcher: Some(ProblemMatcherField::Single("$tsc".to_string())),
                detail: Some(format!("Compile TypeScript project {cfg_name}")),
                extra: build_extra,
                ..TaskDefinition::default()
            },
        });

        let mut watch_extra = serde_json::Map::new();
        watch_extra.insert("tsconfig".to_string(), json!(cfg_name));
        watch_extra.insert("option".to_string(), json!("watch"));
        tasks.push(DetectedTask {
            provider: "tsc".to_string(),
            definition: TaskDefinition {
                label: format!("tsc: watch - {cfg_name}"),
                task_type: Some(TaskType::Other("typescript".to_string())),
                command: Some("tsc".to_string()),
                args: vec![
                    TaskArg::String("-w".into()),
                    TaskArg::String("-p".into()),
                    TaskArg::String(cfg_name.clone()),
                ],
                group: Some(TaskGroupSpec::Kind(TaskGroupKind::Build)),
                is_background: Some(true),
                problem_matcher: Some(ProblemMatcherField::Single("$tsc-watch".to_string())),
                detail: Some(format!("Watch TypeScript project {cfg_name}")),
                extra: watch_extra,
                ..TaskDefinition::default()
            },
        });
    }
    tasks
}

/// Detects `gulp` tasks from `gulpfile.{js,mjs,cjs,ts}`.
pub fn detect_gulp_tasks(workspace_root: &Path) -> Vec<DetectedTask> {
    let candidates = ["gulpfile.js", "gulpfile.mjs", "gulpfile.cjs", "gulpfile.ts"];
    let Some(file_name) = candidates
        .iter()
        .find(|f| workspace_root.join(f).is_file())
    else {
        return Vec::new();
    };
    let Ok(content) = std::fs::read_to_string(workspace_root.join(file_name)) else {
        return Vec::new();
    };

    let mut names = Vec::new();
    let mut seen = HashSet::new();
    let patterns = [
        r#"(?:gulp\.)?task\s*\(\s*['"]([^'"]+)['"]"#,
        r#"\bexports\.([A-Za-z_$][A-Za-z0-9_$-]*)\s*="#,
        r#"\bexport\s+(?:async\s+)?function\s+([A-Za-z_$][A-Za-z0-9_$]*)"#,
        r#"\bexport\s+(?:const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*="#,
    ];
    for pat in patterns {
        if let Ok(re) = Regex::new(pat) {
            for caps in re.captures_iter(&content) {
                if let Some(m) = caps.get(1) {
                    let name = m.as_str().to_string();
                    if seen.insert(name.clone()) {
                        names.push(name);
                    }
                }
            }
        }
    }
    if let Ok(re_mod) = Regex::new(r"module\.exports\s*=\s*\{([^}]+)\}") {
        if let Ok(re_key) = Regex::new(r"([A-Za-z_$][A-Za-z0-9_$]*)\s*(?:[:,}])") {
            for caps in re_mod.captures_iter(&content) {
                if let Some(body) = caps.get(1) {
                    for kcap in re_key.captures_iter(body.as_str()) {
                        if let Some(m) = kcap.get(1) {
                            let name = m.as_str().to_string();
                            if seen.insert(name.clone()) {
                                names.push(name);
                            }
                        }
                    }
                }
            }
        }
    }
    if names.is_empty() {
        names.push("default".to_string());
    }
    names.sort();

    names
        .into_iter()
        .map(|name| {
            let mut extra = serde_json::Map::new();
            extra.insert("task".to_string(), json!(name));
            DetectedTask {
                provider: "gulp".to_string(),
                definition: TaskDefinition {
                    label: format!("gulp: {name}"),
                    task_type: Some(TaskType::Other("gulp".to_string())),
                    command: Some("gulp".to_string()),
                    args: vec![TaskArg::String(name.clone())],
                    group: infer_group_from_name(&name),
                    detail: Some(format!("Gulp task from {file_name}")),
                    extra,
                    ..TaskDefinition::default()
                },
            }
        })
        .collect()
}

/// Detects `grunt` tasks from `Gruntfile.{js,cjs,coffee}`.
pub fn detect_grunt_tasks(workspace_root: &Path) -> Vec<DetectedTask> {
    let candidates = ["Gruntfile.js", "Gruntfile.cjs", "Gruntfile.coffee"];
    let Some(file_name) = candidates
        .iter()
        .find(|f| workspace_root.join(f).is_file())
    else {
        return Vec::new();
    };
    let Ok(content) = std::fs::read_to_string(workspace_root.join(file_name)) else {
        return Vec::new();
    };

    let mut names = Vec::new();
    let mut seen = HashSet::new();
    if let Ok(re) =
        Regex::new(r#"grunt\.register(?:Multi)?Task\s*\(?\s*['"]([^'"]+)['"]"#)
    {
        for caps in re.captures_iter(&content) {
            if let Some(m) = caps.get(1) {
                let name = m.as_str().to_string();
                if seen.insert(name.clone()) {
                    names.push(name);
                }
            }
        }
    }
    if names.is_empty() {
        names.push("default".to_string());
    }
    names.sort();

    names
        .into_iter()
        .map(|name| {
            let mut extra = serde_json::Map::new();
            extra.insert("task".to_string(), json!(name));
            DetectedTask {
                provider: "grunt".to_string(),
                definition: TaskDefinition {
                    label: format!("grunt: {name}"),
                    task_type: Some(TaskType::Other("grunt".to_string())),
                    command: Some("grunt".to_string()),
                    args: vec![TaskArg::String(name.clone())],
                    group: infer_group_from_name(&name),
                    detail: Some(format!("Grunt task from {file_name}")),
                    extra,
                    ..TaskDefinition::default()
                },
            }
        })
        .collect()
}

/// Detects `jake` tasks from `Jakefile`, `Jakefile.js`, or `Jakefile.ts` (including namespaces).
pub fn detect_jake_tasks(workspace_root: &Path) -> Vec<DetectedTask> {
    let candidates = ["Jakefile", "Jakefile.js", "Jakefile.ts"];
    let Some(file_name) = candidates
        .iter()
        .find(|f| workspace_root.join(f).is_file())
    else {
        return Vec::new();
    };
    let Ok(content) = std::fs::read_to_string(workspace_root.join(file_name)) else {
        return Vec::new();
    };

    let mut names = Vec::new();
    let mut seen = HashSet::new();
    let re_ns = Regex::new(r#"\bnamespace\s*\(\s*['"]([^'"]+)['"]"#).ok();
    let re_task = Regex::new(r#"\btask\s*\(\s*['"]([^'"]+)['"]"#).ok();

    let mut ns_stack: Vec<(String, i32)> = Vec::new();
    let mut brace_depth: i32 = 0;

    for line in content.lines() {
        if let Some(ref re) = re_ns {
            if let Some(caps) = re.captures(line) {
                if let Some(m) = caps.get(1) {
                    ns_stack.push((m.as_str().to_string(), brace_depth));
                }
            }
        }
        if let Some(ref re) = re_task {
            for caps in re.captures_iter(line) {
                if let Some(m) = caps.get(1) {
                    let raw_name = m.as_str();
                    let full_name = if ns_stack.is_empty() {
                        raw_name.to_string()
                    } else {
                        let prefix: Vec<&str> =
                            ns_stack.iter().map(|(ns, _)| ns.as_str()).collect();
                        format!("{}:{raw_name}", prefix.join(":"))
                    };
                    if seen.insert(full_name.clone()) {
                        names.push(full_name);
                    }
                }
            }
        }
        for ch in line.chars() {
            match ch {
                '{' => brace_depth += 1,
                '}' => {
                    brace_depth = (brace_depth - 1).max(0);
                    while ns_stack
                        .last()
                        .is_some_and(|(_, open_depth)| brace_depth <= *open_depth)
                    {
                        ns_stack.pop();
                    }
                }
                _ => {}
            }
        }
    }

    if names.is_empty() {
        names.push("default".to_string());
    }
    names.sort();

    names
        .into_iter()
        .map(|name| {
            let mut extra = serde_json::Map::new();
            extra.insert("task".to_string(), json!(name));
            DetectedTask {
                provider: "jake".to_string(),
                definition: TaskDefinition {
                    label: format!("jake: {name}"),
                    task_type: Some(TaskType::Other("jake".to_string())),
                    command: Some("jake".to_string()),
                    args: vec![TaskArg::String(name.clone())],
                    group: infer_group_from_name(&name),
                    detail: Some(format!("Jake task from {file_name}")),
                    extra,
                    ..TaskDefinition::default()
                },
            }
        })
        .collect()
}

fn infer_group_from_name(name: &str) -> Option<TaskGroupSpec> {
    let lower = name.to_ascii_lowercase();
    let leaf = lower.rsplit(':').next().unwrap_or(&lower);
    if leaf == "build" || leaf == "compile" || leaf == "dist" {
        Some(TaskGroupSpec::Kind(TaskGroupKind::Build))
    } else if leaf == "test" || leaf == "check" {
        Some(TaskGroupSpec::Kind(TaskGroupKind::Test))
    } else {
        None
    }
}

/// Synthesizes `(command, args)` for typed provider task entries in `.vscode/tasks.json`
/// that omit an explicit `command` (e.g. `{ "type": "npm", "script": "build" }`).
pub fn synthesize_provider_command(
    task: &TaskDefinition,
    workspace_root: Option<&Path>,
) -> Option<(String, Vec<TaskArg>)> {
    let task_type = task.task_type.as_ref()?.as_str().to_ascii_lowercase();
    match task_type.as_str() {
        "npm" => {
            let script = task.extra.get("script").and_then(Value::as_str)?;
            let pm = workspace_root
                .map(|root| {
                    let pkg = std::fs::read_to_string(root.join("package.json"))
                        .ok()
                        .and_then(|s| serde_json::from_str::<Value>(&s).ok());
                    detect_node_package_manager(root, pkg.as_ref())
                })
                .unwrap_or(NodePackageManager::Npm);
            let mut args = if pm == NodePackageManager::Yarn {
                vec![TaskArg::String(script.to_string())]
            } else {
                vec![
                    TaskArg::String("run".to_string()),
                    TaskArg::String(script.to_string()),
                ]
            };
            args.extend(task.args.clone());
            Some((pm.executable().to_string(), args))
        }
        "cargo" => {
            let subcmd = task
                .command
                .as_deref()
                .filter(|c| *c != "cargo")
                .or_else(|| task.extra.get("subcommand").and_then(Value::as_str))?;
            let mut args = vec![TaskArg::String(subcmd.to_string())];
            args.extend(task.args.clone());
            Some(("cargo".to_string(), args))
        }
        "typescript" | "tsc" => {
            let tsconfig = task
                .extra
                .get("tsconfig")
                .and_then(Value::as_str)
                .unwrap_or("tsconfig.json");
            let watch = task
                .extra
                .get("option")
                .and_then(Value::as_str)
                .is_some_and(|o| o.eq_ignore_ascii_case("watch"));
            let mut args = Vec::new();
            if watch {
                args.push(TaskArg::String("-w".to_string()));
            }
            args.push(TaskArg::String("-p".to_string()));
            args.push(TaskArg::String(tsconfig.to_string()));
            args.extend(task.args.clone());
            Some(("tsc".to_string(), args))
        }
        "gulp" | "grunt" | "jake" => {
            let target = task.extra.get("task").and_then(Value::as_str)?;
            let mut args = vec![TaskArg::String(target.to_string())];
            args.extend(task.args.clone());
            Some((task_type, args))
        }
        _ => None,
    }
}

/// Returns `true` when `task` is a pure compound task (`dependsOn` present and no executable
/// `command` or typed provider script/task target).
pub fn is_pure_compound_task(task: &TaskDefinition) -> bool {
    let has_deps = task
        .depends_on
        .as_ref()
        .is_some_and(|d| !d.labels().is_empty());
    if !has_deps {
        return false;
    }
    let has_command = task
        .command
        .as_deref()
        .is_some_and(|c| !c.trim().is_empty());
    if has_command {
        return false;
    }
    synthesize_provider_command(task, None).is_none()
}
