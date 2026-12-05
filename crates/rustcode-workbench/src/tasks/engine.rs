//! Pure-logic task DAG resolver, VS Code variable expander, and problem matcher evaluator,
//! backed by the `/rust-anything`-verified `#![forbid(unsafe_code)]` engine in
//! [`super::task_engine_lifted`] (`1,716/1,716` exact diff, 0 dropped, 99% coverage).

#![forbid(unsafe_code)]

pub use super::task_engine_lifted::{
    collect_task_variable_refs, evaluate_problem_matcher, normalize_problem_severity,
    resolve_task_dag as resolve_task_dag_json, substitute_task_variables,
    MatchedProblem as LiftedMatchedProblem, MatcherEvalResult, TaskDagResult, VariableRefs,
    VariableSubResult,
};

use rustcode_ext_host::tasks::strip_ansi_sequences;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DagDependsOrder {
    #[default]
    Parallel,
    Sequence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DagTaskSpec {
    pub label: String,
    pub depends_on: Vec<String>,
    pub depends_order: DagDependsOrder,
    pub is_compound: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DagNode {
    pub label: String,
    pub direct_deps: Vec<String>,
    pub depends_order: DagDependsOrder,
    pub is_compound: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWave {
    pub parallel: bool,
    pub labels: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTaskDag {
    pub root: String,
    /// Deduplicated topological execution order (dependencies before dependents),
    /// including pure compound tasks.
    pub topological_order: Vec<String>,
    /// Deduplicated runnable task labels (excluding pure compound tasks).
    pub runnable_labels: Vec<String>,
    /// Verified execution waves of runnable tasks from `task_engine_lifted`.
    pub waves: Vec<TaskWave>,
    /// Deduplicated transitive closure of nodes keyed by label.
    pub nodes: HashMap<String, DagNode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DagError {
    UnknownTask(String),
    Cycle(Vec<String>),
}

/// Resolves the transitive `dependsOn` DAG starting from `root_label` by delegating to the
/// `/rust-anything`-verified [`super::task_engine_lifted::resolve_task_dag`].
pub fn resolve_task_dag(
    specs: &[DagTaskSpec],
    root_label: &str,
) -> Result<ResolvedTaskDag, DagError> {
    let payload: Vec<Value> = specs
        .iter()
        .map(|s| {
            json!({
                "label": s.label,
                "hasCommand": !s.is_compound,
                "dependsOn": s.depends_on,
                "dependsOrder": match s.depends_order {
                    DagDependsOrder::Parallel => "parallel",
                    DagDependsOrder::Sequence => "sequence",
                },
            })
        })
        .collect();
    let tasks_json = serde_json::to_string(&payload).unwrap_or_else(|_| "[]".to_string());
    let lifted = resolve_task_dag_json(&tasks_json, root_label).map_err(|msg| {
        if let Some(path_str) = msg.strip_prefix("Task dependency cycle detected: ") {
            let cycle = path_str
                .split(" -> ")
                .map(ToString::to_string)
                .collect();
            DagError::Cycle(cycle)
        } else if let Some(missing) = msg.strip_prefix("Unknown task: ") {
            DagError::UnknownTask(missing.to_string())
        } else {
            DagError::UnknownTask(msg)
        }
    })?;

    let spec_map: HashMap<&str, &DagTaskSpec> =
        specs.iter().map(|s| (s.label.as_str(), s)).collect();
    let mut nodes = HashMap::with_capacity(lifted.ordered_labels.len());
    for label in &lifted.ordered_labels {
        if let Some(spec) = spec_map.get(label.as_str()) {
            let mut dedup_deps = Vec::with_capacity(spec.depends_on.len());
            let mut seen = HashSet::new();
            for d in &spec.depends_on {
                if seen.insert(d.as_str()) {
                    dedup_deps.push(d.clone());
                }
            }
            nodes.insert(
                label.clone(),
                DagNode {
                    label: label.clone(),
                    direct_deps: dedup_deps,
                    depends_order: spec.depends_order,
                    is_compound: spec.is_compound,
                },
            );
        }
    }

    let waves = lifted
        .waves
        .into_iter()
        .map(|labels| TaskWave {
            parallel: labels.len() > 1,
            labels,
        })
        .collect();

    Ok(ResolvedTaskDag {
        root: root_label.to_string(),
        topological_order: lifted.ordered_labels,
        runnable_labels: lifted.runnable_labels,
        waves,
        nodes,
    })
}

/// Computes deadlock-free effective prerequisite labels for each node in `dag`, combining
/// explicit `dependsOn` edges with wave barriers derived directly from the verified
/// `dag.waves` produced by [`super::task_engine_lifted::resolve_task_dag`].
///
/// Because `task_engine_lifted` enforces transitive `dependsOrder: "sequence"` cursors and
/// diamond deduplication in strictly increasing wave order, gating wave `w` on wave `w - 1`
/// guarantees:
/// 1. Zero backward edges (e.g. `Root(sequence: [A, B])` where `A -> B` never deadlocks).
/// 2. Transitive subtrees of sequential siblings wait behind earlier siblings (e.g. `B -> C`
///    in `Root(sequence: [A, B])` holds `C` until `A` is ready).
pub fn compute_effective_prerequisites(dag: &ResolvedTaskDag) -> HashMap<String, Vec<String>> {
    let mut sets: HashMap<String, Vec<String>> = HashMap::new();
    for label in &dag.topological_order {
        let mut deps = dag
            .nodes
            .get(label)
            .map(|n| n.direct_deps.clone())
            .unwrap_or_default();
        deps.dedup();
        sets.insert(label.clone(), deps);
    }
    for wave_pair in dag.waves.windows(2) {
        let prev_wave = &wave_pair[0].labels;
        let cur_wave = &wave_pair[1].labels;
        for label in cur_wave {
            let list = sets.entry(label.clone()).or_default();
            for prev in prev_wave {
                if prev != label && !list.contains(prev) {
                    list.push(prev.clone());
                }
            }
        }
    }
    sets
}

/// Variable reference discovered inside a task string prior to execution.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DynamicVarRef {
    Input(String),
    Command(String),
}

/// Collects all `${input:<id>}` and `${command:<id>}` references via the verified
/// [`collect_task_variable_refs`] engine, skipping both `$${...}` and `\${...}` escapes.
pub fn collect_dynamic_var_refs(input: &str, out: &mut Vec<DynamicVarRef>) {
    // Normalize `\${` escapes into `$${` before calling the verified collector.
    let normalized = input.replace(r"\${", "$${");
    let refs = collect_task_variable_refs(&normalized);
    for id in refs.inputs {
        let item = DynamicVarRef::Input(id);
        if !out.contains(&item) {
            out.push(item);
        }
    }
    for cmd in refs.commands {
        let item = DynamicVarRef::Command(cmd);
        if !out.contains(&item) {
            out.push(item);
        }
    }
}

/// Expands `${...}` tokens using the provided resolver callback.
///
/// - Both `$${foo}` (VS Code / `task_engine` escape) and `\${foo}` unescape to literal `${foo}`.
/// - Unknown tokens (`resolve` returns `None`) are preserved verbatim as `${name}`.
/// - Unclosed `${...` is preserved verbatim.
pub fn substitute_variables_with<F>(input: &str, mut resolve: F) -> String
where
    F: FnMut(&str) -> Option<String>,
{
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    while i < n {
        if (bytes[i] == b'\\' || bytes[i] == b'$')
            && i + 2 < n
            && bytes[i + 1] == b'$'
            && bytes[i + 2] == b'{'
        {
            out.push_str("${");
            i += 3;
            continue;
        }
        if bytes[i] == b'$' && i + 1 < n && bytes[i + 1] == b'{' {
            if let Some(rel_end) = input[i + 2..].find('}') {
                let var_name = &input[i + 2..i + 2 + rel_end];
                if let Some(val) = resolve(var_name) {
                    out.push_str(&val);
                } else {
                    out.push_str("${");
                    out.push_str(var_name);
                    out.push('}');
                }
                i = i + 2 + rel_end + 1;
                continue;
            }
            out.push_str(&input[i..]);
            break;
        }
        let start = i;
        i += input[i..].chars().next().map_or(1, char::len_utf8);
        while i < n && bytes[i] != b'$' && bytes[i] != b'\\' {
            i += input[i..].chars().next().map_or(1, char::len_utf8);
        }
        out.push_str(&input[start..i]);
    }
    out
}

/// Normalized severity returned by the pure problem matcher evaluator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchedSeverity {
    Error,
    Warning,
    Info,
    Hint,
}

impl MatchedSeverity {
    fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
            Self::Hint => "hint",
        }
    }

    pub fn parse(raw: Option<&str>, default: Self) -> Self {
        let norm = normalize_problem_severity(raw.unwrap_or(""), default.as_str());
        match norm.as_str() {
            "warning" => Self::Warning,
            "info" => Self::Info,
            "hint" => Self::Hint,
            _ => Self::Error,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct EnginePatternRule {
    pub regexp: String,
    pub file: Option<usize>,
    pub line: Option<usize>,
    pub column: Option<usize>,
    pub end_line: Option<usize>,
    pub end_column: Option<usize>,
    pub severity: Option<usize>,
    pub code: Option<usize>,
    pub message: Option<usize>,
    pub r#loop: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchedProblem {
    pub file: String,
    pub line: u32,
    pub column: u32,
    pub end_line: u32,
    pub end_column: u32,
    pub severity: MatchedSeverity,
    pub code: Option<String>,
    pub message: String,
}

/// Evaluates single-line and multi-line (including `loop: true`) problem matcher rules via
/// the `/rust-anything`-verified [`evaluate_problem_matcher`] after stripping ANSI escapes.
pub fn evaluate_problem_patterns(
    rules: &[EnginePatternRule],
    default_severity: MatchedSeverity,
    output: &str,
) -> Result<Vec<MatchedProblem>, String> {
    if rules.is_empty() {
        return Ok(Vec::new());
    }
    let patterns: Vec<Value> = rules
        .iter()
        .map(|r| {
            json!({
                "regexp": r.regexp,
                "file": r.file,
                "line": r.line,
                "column": r.column,
                "endLine": r.end_line,
                "endColumn": r.end_column,
                "severity": r.severity,
                "code": r.code,
                "message": r.message,
                "loop": r.r#loop,
            })
        })
        .collect();
    let spec_json = json!({
        "owner": "task",
        "defaultSeverity": default_severity.as_str(),
        "patterns": patterns,
    })
    .to_string();

    let cleaned = strip_ansi_sequences(output);
    let lines: Vec<String> = cleaned.lines().map(ToString::to_string).collect();
    let res = evaluate_problem_matcher(&lines, &spec_json)?;
    Ok(res
        .problems
        .into_iter()
        .map(|p| MatchedProblem {
            file: p.file,
            line: p.line.max(1) as u32,
            column: p.column.max(1) as u32,
            end_line: p.end_line.max(1) as u32,
            end_column: p.end_column.max(1) as u32,
            severity: MatchedSeverity::parse(Some(&p.severity), default_severity),
            code: p.code,
            message: p.message,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dag_diamond_dedup_sequence_and_parallel_waves() {
        let specs = vec![
            DagTaskSpec {
                label: "base".into(),
                depends_on: vec![],
                depends_order: DagDependsOrder::Parallel,
                is_compound: false,
            },
            DagTaskSpec {
                label: "build".into(),
                depends_on: vec!["base".into()],
                depends_order: DagDependsOrder::Parallel,
                is_compound: false,
            },
            DagTaskSpec {
                label: "lint".into(),
                depends_on: vec!["base".into()],
                depends_order: DagDependsOrder::Parallel,
                is_compound: false,
            },
            DagTaskSpec {
                label: "all_parallel".into(),
                depends_on: vec!["build".into(), "lint".into()],
                depends_order: DagDependsOrder::Parallel,
                is_compound: true,
            },
            DagTaskSpec {
                label: "all_seq".into(),
                depends_on: vec!["build".into(), "lint".into()],
                depends_order: DagDependsOrder::Sequence,
                is_compound: true,
            },
        ];

        let par = resolve_task_dag(&specs, "all_parallel").unwrap();
        assert_eq!(
            par.topological_order,
            vec!["base", "build", "lint", "all_parallel"]
        );
        assert_eq!(par.runnable_labels, vec!["base", "build", "lint"]);
        assert_eq!(par.waves.len(), 2);
        assert_eq!(par.waves[0].labels, vec!["base"]);
        assert!(par.waves[1].parallel);
        assert_eq!(par.waves[1].labels, vec!["build", "lint"]);

        let seq = resolve_task_dag(&specs, "all_seq").unwrap();
        assert_eq!(seq.waves.len(), 3);
        assert_eq!(seq.waves[0].labels, vec!["base"]);
        assert_eq!(seq.waves[1].labels, vec!["build"]);
        assert_eq!(seq.waves[2].labels, vec!["lint"]);
    }

    #[test]
    fn test_escaped_and_dynamic_variable_refs_and_lifted_sub() {
        let mut refs = Vec::new();
        collect_dynamic_var_refs(
            r"\${input:ignored} $${input:alsoIgnored} ${input:env} ${command:pickTarget} ${input:env}",
            &mut refs,
        );
        assert_eq!(
            refs,
            vec![
                DynamicVarRef::Input("env".into()),
                DynamicVarRef::Command("pickTarget".into()),
            ]
        );
        let expanded = substitute_variables_with(r"\${file} $${file} ${file} ${unknown}", |k| {
            (k == "file").then(|| "main.rs".to_string())
        });
        assert_eq!(expanded, "${file} ${file} main.rs ${unknown}");

        let lifted = substitute_task_variables(
            "${workspaceFolderBasename}:${input:mode}:${command:pick}:$${esc}",
            r#"{"workspaceFolder":"/repo/app","inputs":{"mode":"rel"},"commands":{"pick":"x64"}}"#,
        )
        .unwrap();
        assert_eq!(lifted.value, "app:rel:x64:${esc}");
        assert!(lifted.unresolved.is_empty());
    }

    #[test]
    fn test_lifted_problem_pattern_evaluation_with_ansi() {
        let rules = vec![EnginePatternRule {
            regexp: r"^([^\s].*)\((\d+),(\d+)\):\s+(error|warning)\s+(TS\d+):\s+(.*)$".into(),
            file: Some(1),
            line: Some(2),
            column: Some(3),
            severity: Some(4),
            code: Some(5),
            message: Some(6),
            ..Default::default()
        }];
        let out = evaluate_problem_patterns(
            &rules,
            MatchedSeverity::Error,
            "\x1b[31msrc/app.ts(0,5): error TS2322: bad type\x1b[0m\n",
        )
        .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].file, "src/app.ts");
        assert_eq!(out[0].line, 1); // 1-based clamping verified
        assert_eq!(out[0].column, 5);
        assert_eq!(out[0].code.as_deref(), Some("TS2322"));
    }

    #[test]
    fn test_effective_prerequisites_sequence_diamond_no_deadlock_and_subtree_barrier() {
        // Case 1: Root(sequence: [A, B]) where A depends on B -> waves = [[B], [A], [Root]]
        let specs_diamond = vec![
            DagTaskSpec {
                label: "B".into(),
                depends_on: vec![],
                depends_order: DagDependsOrder::Parallel,
                is_compound: false,
            },
            DagTaskSpec {
                label: "A".into(),
                depends_on: vec!["B".into()],
                depends_order: DagDependsOrder::Parallel,
                is_compound: false,
            },
            DagTaskSpec {
                label: "Root".into(),
                depends_on: vec!["A".into(), "B".into()],
                depends_order: DagDependsOrder::Sequence,
                is_compound: false,
            },
        ];
        let dag1 = resolve_task_dag(&specs_diamond, "Root").unwrap();
        let prereqs1 = compute_effective_prerequisites(&dag1);
        assert!(prereqs1["B"].is_empty(), "B must have no prereqs (no deadlock)");
        assert_eq!(prereqs1["A"], vec!["B"]);
        assert!(prereqs1["Root"].contains(&"A".to_string()));

        // Case 2: Root(sequence: [A, B]) where B depends on C -> C must wait on A
        let specs_subtree = vec![
            DagTaskSpec {
                label: "A".into(),
                depends_on: vec![],
                depends_order: DagDependsOrder::Parallel,
                is_compound: false,
            },
            DagTaskSpec {
                label: "C".into(),
                depends_on: vec![],
                depends_order: DagDependsOrder::Parallel,
                is_compound: false,
            },
            DagTaskSpec {
                label: "B".into(),
                depends_on: vec!["C".into()],
                depends_order: DagDependsOrder::Parallel,
                is_compound: false,
            },
            DagTaskSpec {
                label: "Root".into(),
                depends_on: vec!["A".into(), "B".into()],
                depends_order: DagDependsOrder::Sequence,
                is_compound: false,
            },
        ];
        let dag2 = resolve_task_dag(&specs_subtree, "Root").unwrap();
        let prereqs2 = compute_effective_prerequisites(&dag2);
        assert!(prereqs2["A"].is_empty());
        assert!(
            prereqs2["C"].contains(&"A".to_string()),
            "C must wait for sequential sibling A, got {:?}",
            prereqs2["C"]
        );
        assert!(prereqs2["B"].contains(&"C".to_string()));
    }
}
