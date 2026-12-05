//! Code Coverage data model: `FileCoverage` summaries, statement/branch/declaration detailed hit
//! counts, Coverage Explorer tree sorted by coverage %, and editor gutter coverage overlay markers
//! (green / red / partial line markers ready for editor rendering).

use crate::testing::filter::normalize_uri_key;
use rustcode_ext_host::testing::{
    ExtTestDeclarationCoverage, ExtTestDetailedCoverage, ExtTestFileCoverage,
    ExtTestStatementCoverage,
};
use std::collections::{BTreeMap, HashMap};

/// Maximum number of consecutive lines expanded for a single statement coverage range.
pub const MAX_STATEMENT_LINE_SPAN: u32 = 4_096;
/// Maximum total distinct line coverage markers generated per file.
pub const MAX_GUTTER_COVERAGE_LINES: usize = 100_000;

/// Coverage status rendered in the editor gutter for a single line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineCoverageStatus {
    /// All statements & branches on this line were executed at least once (green marker).
    Covered,
    /// No statements on this line were executed (red marker).
    Uncovered,
    /// Some statements or branches on this line ran while others did not (yellow/partial marker).
    Partial,
}

/// Editor gutter coverage overlay descriptor (0-based line index).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorGutterCoverageMarker {
    pub line_0based: u32,
    pub status: LineCoverageStatus,
    pub execution_count: u32,
    pub covered_branches: u32,
    pub total_branches: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CoverageSortOrder {
    #[default]
    PercentAsc,
    PercentDesc,
    NameAsc,
    NameDesc,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoverageTotals {
    pub statement_covered: u32,
    pub statement_total: u32,
    pub branch_covered: u32,
    pub branch_total: u32,
    pub declaration_covered: u32,
    pub declaration_total: u32,
}

impl CoverageTotals {
    pub fn statement_percent(&self) -> f32 {
        if self.statement_total == 0 {
            100.0
        } else {
            (self.statement_covered as f32 / self.statement_total as f32) * 100.0
        }
    }

    pub fn branch_percent(&self) -> Option<f32> {
        (self.branch_total > 0)
            .then(|| (self.branch_covered as f32 / self.branch_total as f32) * 100.0)
    }

    pub fn declaration_percent(&self) -> Option<f32> {
        (self.declaration_total > 0)
            .then(|| (self.declaration_covered as f32 / self.declaration_total as f32) * 100.0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileCoverageDetail {
    pub uri: String,
    pub display_path: String,
    pub totals: CoverageTotals,
    pub statements: Vec<ExtTestStatementCoverage>,
    pub declarations: Vec<ExtTestDeclarationCoverage>,
}

impl FileCoverageDetail {
    pub fn from_summary_and_details(
        summary: &ExtTestFileCoverage,
        details: Option<&ExtTestDetailedCoverage>,
    ) -> Self {
        let statements = details.map(|d| d.statements.clone()).unwrap_or_default();
        let declarations = details.map(|d| d.declarations.clone()).unwrap_or_default();

        let (stmt_c, stmt_t) = summary
            .statement_coverage
            .as_ref()
            .map(|c| (c.covered, c.total))
            .unwrap_or_else(|| {
                let total = statements.len() as u32;
                let cov = statements.iter().filter(|s| s.executed > 0).count() as u32;
                (cov, total)
            });
        let (br_c, br_t) = summary
            .branch_coverage
            .as_ref()
            .map(|c| (c.covered, c.total))
            .unwrap_or_else(|| {
                let mut t = 0u32;
                let mut c = 0u32;
                for s in &statements {
                    for b in &s.branches {
                        t += 1;
                        if b.executed > 0 {
                            c += 1;
                        }
                    }
                }
                (c, t)
            });
        let (decl_c, decl_t) = summary
            .declaration_coverage
            .as_ref()
            .map(|c| (c.covered, c.total))
            .unwrap_or_else(|| {
                let total = declarations.len() as u32;
                let cov = declarations.iter().filter(|d| d.executed > 0).count() as u32;
                (cov, total)
            });

        let display_path = rustcode_platform::file_uri_to_path(&summary.uri)
            .to_string_lossy()
            .replace('\\', "/");

        Self {
            uri: summary.uri.clone(),
            display_path,
            totals: CoverageTotals {
                statement_covered: stmt_c,
                statement_total: stmt_t,
                branch_covered: br_c,
                branch_total: br_t,
                declaration_covered: decl_c,
                declaration_total: decl_t,
            },
            statements,
            declarations,
        }
    }

    pub fn coverage_percent(&self) -> f32 {
        self.totals.statement_percent()
    }

    /// Computes per-line editor gutter coverage markers (green/red/partial) from statement,
    /// branch, and declaration hit counts.
    pub fn compute_gutter_markers(&self) -> Vec<EditorGutterCoverageMarker> {
        #[derive(Default)]
        struct LineAcc {
            hit_items: u32,
            miss_items: u32,
            max_exec: u32,
            br_hit: u32,
            br_total: u32,
        }
        let mut by_line: BTreeMap<u32, LineAcc> = BTreeMap::new();

        for stmt in &self.statements {
            let start = stmt.location.start_line;
            let end = stmt
                .location
                .end_line
                .max(start)
                .min(start.saturating_add(MAX_STATEMENT_LINE_SPAN.saturating_sub(1)));
            for ln in start..=end {
                if !by_line.contains_key(&ln) && by_line.len() >= MAX_GUTTER_COVERAGE_LINES {
                    break;
                }
                let acc = by_line.entry(ln).or_default();
                if stmt.executed > 0 {
                    acc.hit_items += 1;
                    acc.max_exec = acc.max_exec.max(stmt.executed);
                } else {
                    acc.miss_items += 1;
                }
            }
            for br in &stmt.branches {
                let br_line = br
                    .location
                    .as_ref()
                    .map(|r| r.start_line)
                    .unwrap_or(stmt.location.start_line);
                if !by_line.contains_key(&br_line) && by_line.len() >= MAX_GUTTER_COVERAGE_LINES {
                    continue;
                }
                let acc = by_line.entry(br_line).or_default();
                acc.br_total += 1;
                if br.executed > 0 {
                    acc.br_hit += 1;
                    acc.max_exec = acc.max_exec.max(br.executed);
                }
            }
        }

        for decl in &self.declarations {
            let d_line = decl.location.start_line;
            if !by_line.contains_key(&d_line) && by_line.len() >= MAX_GUTTER_COVERAGE_LINES {
                continue;
            }
            let acc = by_line.entry(d_line).or_default();
            if decl.executed > 0 {
                acc.hit_items += 1;
                acc.max_exec = acc.max_exec.max(decl.executed);
            } else if acc.hit_items == 0 {
                acc.miss_items += 1;
            }
        }

        by_line
            .into_iter()
            .map(|(line_0based, acc)| {
                let branch_partial = acc.br_total > 0 && acc.br_hit > 0 && acc.br_hit < acc.br_total;
                let branch_uncovered = acc.br_total > 0 && acc.br_hit == 0;
                let status = if acc.hit_items == 0 && acc.br_hit == 0 {
                    LineCoverageStatus::Uncovered
                } else if acc.miss_items > 0 || branch_partial || branch_uncovered {
                    LineCoverageStatus::Partial
                } else {
                    LineCoverageStatus::Covered
                };
                EditorGutterCoverageMarker {
                    line_0based,
                    status,
                    execution_count: acc.max_exec,
                    covered_branches: acc.br_hit,
                    total_branches: acc.br_total,
                }
            })
            .collect()
    }
}

/// Flattened row inside the Coverage Explorer tree (folders + files).
#[derive(Debug, Clone, PartialEq)]
pub struct CoverageTreeRow {
    pub id: String,
    pub label: String,
    pub uri: Option<String>,
    pub depth: usize,
    pub is_folder: bool,
    pub totals: CoverageTotals,
    pub coverage_percent: f32,
}

#[derive(Debug, Default, Clone)]
pub struct CoverageExplorerModel {
    files_by_key: HashMap<String, FileCoverageDetail>,
    pub sort_order: CoverageSortOrder,
    pub visible: bool,
}

impl CoverageExplorerModel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_options(sort_order: CoverageSortOrder, visible: bool) -> Self {
        Self {
            files_by_key: HashMap::new(),
            sort_order,
            visible,
        }
    }

    pub fn clear(&mut self) {
        self.files_by_key.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.files_by_key.is_empty()
    }

    pub fn upsert(
        &mut self,
        summary: &ExtTestFileCoverage,
        details: Option<&ExtTestDetailedCoverage>,
    ) {
        let key = normalize_uri_key(&summary.uri);
        if key.is_empty() {
            return;
        }
        let detail = FileCoverageDetail::from_summary_and_details(summary, details);
        self.files_by_key.insert(key, detail);
    }

    pub fn set_sort_order(&mut self, order: CoverageSortOrder) {
        self.sort_order = order;
    }

    pub fn sorted_files(&self) -> Vec<&FileCoverageDetail> {
        let mut list: Vec<&FileCoverageDetail> = self.files_by_key.values().collect();
        match self.sort_order {
            CoverageSortOrder::PercentAsc => list.sort_by(|a, b| {
                a.coverage_percent()
                    .total_cmp(&b.coverage_percent())
                    .then_with(|| a.display_path.cmp(&b.display_path))
            }),
            CoverageSortOrder::PercentDesc => list.sort_by(|a, b| {
                b.coverage_percent()
                    .total_cmp(&a.coverage_percent())
                    .then_with(|| a.display_path.cmp(&b.display_path))
            }),
            CoverageSortOrder::NameAsc => {
                list.sort_by(|a, b| a.display_path.cmp(&b.display_path))
            }
            CoverageSortOrder::NameDesc => {
                list.sort_by(|a, b| b.display_path.cmp(&a.display_path))
            }
        }
        list
    }

    /// Builds a grouped folder -> file Coverage Explorer tree with aggregated folder percentages
    /// sorted according to `self.sort_order`.
    pub fn tree_rows(&self) -> Vec<CoverageTreeRow> {
        if self.files_by_key.is_empty() {
            return Vec::new();
        }
        let mut groups: HashMap<String, Vec<&FileCoverageDetail>> = HashMap::new();
        for f in self.files_by_key.values() {
            let folder = f
                .display_path
                .rsplit_once('/')
                .map(|(dir, _)| dir.to_string())
                .unwrap_or_default();
            groups.entry(folder).or_default().push(f);
        }

        let mut folder_entries: Vec<(String, CoverageTotals, Vec<&FileCoverageDetail>)> = groups
            .into_iter()
            .map(|(dir, mut files)| {
                let mut totals = CoverageTotals::default();
                for f in &files {
                    totals.statement_covered =
                        totals.statement_covered.saturating_add(f.totals.statement_covered);
                    totals.statement_total =
                        totals.statement_total.saturating_add(f.totals.statement_total);
                    totals.branch_covered =
                        totals.branch_covered.saturating_add(f.totals.branch_covered);
                    totals.branch_total = totals.branch_total.saturating_add(f.totals.branch_total);
                    totals.declaration_covered = totals
                        .declaration_covered
                        .saturating_add(f.totals.declaration_covered);
                    totals.declaration_total = totals
                        .declaration_total
                        .saturating_add(f.totals.declaration_total);
                }
                sort_file_slice(&mut files, self.sort_order);
                (dir, totals, files)
            })
            .collect();

        match self.sort_order {
            CoverageSortOrder::PercentAsc => folder_entries.sort_by(|a, b| {
                a.1.statement_percent()
                    .total_cmp(&b.1.statement_percent())
                    .then_with(|| a.0.cmp(&b.0))
            }),
            CoverageSortOrder::PercentDesc => folder_entries.sort_by(|a, b| {
                b.1.statement_percent()
                    .total_cmp(&a.1.statement_percent())
                    .then_with(|| a.0.cmp(&b.0))
            }),
            CoverageSortOrder::NameAsc => folder_entries.sort_by(|a, b| a.0.cmp(&b.0)),
            CoverageSortOrder::NameDesc => folder_entries.sort_by(|a, b| b.0.cmp(&a.0)),
        }

        let mut rows = Vec::new();
        for (dir, totals, files) in folder_entries {
            let depth = if dir.is_empty() {
                0
            } else {
                rows.push(CoverageTreeRow {
                    id: format!("dir:{dir}"),
                    label: dir.clone(),
                    uri: None,
                    depth: 0,
                    is_folder: true,
                    coverage_percent: totals.statement_percent(),
                    totals,
                });
                1
            };
            for f in files {
                let file_name = f
                    .display_path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&f.display_path)
                    .to_string();
                rows.push(CoverageTreeRow {
                    id: format!("file:{}", f.uri),
                    label: file_name,
                    uri: Some(f.uri.clone()),
                    depth,
                    is_folder: false,
                    coverage_percent: f.coverage_percent(),
                    totals: f.totals.clone(),
                });
            }
        }
        rows
    }

    pub fn overall_totals(&self) -> CoverageTotals {
        let mut tot = CoverageTotals::default();
        for f in self.files_by_key.values() {
            tot.statement_covered = tot.statement_covered.saturating_add(f.totals.statement_covered);
            tot.statement_total = tot.statement_total.saturating_add(f.totals.statement_total);
            tot.branch_covered = tot.branch_covered.saturating_add(f.totals.branch_covered);
            tot.branch_total = tot.branch_total.saturating_add(f.totals.branch_total);
            tot.declaration_covered = tot
                .declaration_covered
                .saturating_add(f.totals.declaration_covered);
            tot.declaration_total = tot
                .declaration_total
                .saturating_add(f.totals.declaration_total);
        }
        tot
    }

    /// Returns editor gutter coverage markers (green/red/partial) for `uri` (accepts `file://` URI or OS path).
    pub fn gutter_markers_for_uri(&self, uri: &str) -> Vec<EditorGutterCoverageMarker> {
        let key = normalize_uri_key(uri);
        self.files_by_key
            .get(&key)
            .map(FileCoverageDetail::compute_gutter_markers)
            .unwrap_or_default()
    }

    pub fn file_detail(&self, uri: &str) -> Option<&FileCoverageDetail> {
        let key = normalize_uri_key(uri);
        self.files_by_key.get(&key)
    }
}

fn sort_file_slice(files: &mut [&FileCoverageDetail], order: CoverageSortOrder) {
    match order {
        CoverageSortOrder::PercentAsc => files.sort_by(|a, b| {
            a.coverage_percent()
                .total_cmp(&b.coverage_percent())
                .then_with(|| a.display_path.cmp(&b.display_path))
        }),
        CoverageSortOrder::PercentDesc => files.sort_by(|a, b| {
            b.coverage_percent()
                .total_cmp(&a.coverage_percent())
                .then_with(|| a.display_path.cmp(&b.display_path))
        }),
        CoverageSortOrder::NameAsc => files.sort_by(|a, b| a.display_path.cmp(&b.display_path)),
        CoverageSortOrder::NameDesc => files.sort_by(|a, b| b.display_path.cmp(&a.display_path)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_ext_host::testing::{
        ExtTestBranchCoverage, ExtTestCoverageCount, ExtTestCoverageRange,
    };

    #[test]
    fn test_coverage_gutter_markers_green_red_partial_and_sorting() {
        let mut model = CoverageExplorerModel::new();
        let low = ExtTestFileCoverage {
            uri: "file:///repo/src/low.rs".into(),
            statement_coverage: Some(ExtTestCoverageCount {
                covered: 1,
                total: 4,
            }),
            branch_coverage: Some(ExtTestCoverageCount {
                covered: 1,
                total: 2,
            }),
            declaration_coverage: Some(ExtTestCoverageCount {
                covered: 1,
                total: 1,
            }),
            raw: serde_json::Value::Null,
        };
        let low_det = ExtTestDetailedCoverage {
            statements: vec![
                ExtTestStatementCoverage {
                    executed: 3,
                    location: ExtTestCoverageRange {
                        start_line: 0,
                        start_col: 0,
                        end_line: 0,
                        end_col: 10,
                    },
                    branches: vec![],
                },
                ExtTestStatementCoverage {
                    executed: 2,
                    location: ExtTestCoverageRange {
                        start_line: 1,
                        start_col: 0,
                        end_line: 1,
                        end_col: 10,
                    },
                    branches: vec![
                        ExtTestBranchCoverage {
                            executed: 2,
                            label: Some("true".into()),
                            location: None,
                        },
                        ExtTestBranchCoverage {
                            executed: 0,
                            label: Some("false".into()),
                            location: None,
                        },
                    ],
                },
                ExtTestStatementCoverage {
                    executed: 0,
                    location: ExtTestCoverageRange {
                        start_line: 2,
                        start_col: 0,
                        end_line: 2,
                        end_col: 10,
                    },
                    branches: vec![],
                },
            ],
            declarations: vec![],
        };
        let high = ExtTestFileCoverage {
            uri: "file:///repo/src/high.rs".into(),
            statement_coverage: Some(ExtTestCoverageCount {
                covered: 9,
                total: 10,
            }),
            ..Default::default()
        };
        model.upsert(&high, None);
        model.upsert(&low, Some(&low_det));

        let sorted = model.sorted_files();
        assert_eq!(sorted[0].uri, "file:///repo/src/low.rs");
        assert_eq!(sorted[1].uri, "file:///repo/src/high.rs");

        let markers = model.gutter_markers_for_uri("file:///repo/src/low.rs");
        assert_eq!(markers.len(), 3);
        assert_eq!(markers[0].status, LineCoverageStatus::Covered);
        assert_eq!(markers[1].status, LineCoverageStatus::Partial);
        assert_eq!(markers[2].status, LineCoverageStatus::Uncovered);
    }

    #[test]
    fn test_huge_coverage_range_is_bounded_without_oom() {
        let mut model = CoverageExplorerModel::new();
        let summary = ExtTestFileCoverage {
            uri: "file:///repo/src/malformed.rs".into(),
            ..Default::default()
        };
        let details = ExtTestDetailedCoverage {
            statements: vec![
                ExtTestStatementCoverage {
                    executed: 1,
                    location: ExtTestCoverageRange {
                        start_line: 0,
                        start_col: 0,
                        end_line: u32::MAX,
                        end_col: u32::MAX,
                    },
                    branches: vec![],
                },
                ExtTestStatementCoverage {
                    executed: 0,
                    location: ExtTestCoverageRange {
                        start_line: u32::MAX,
                        start_col: 0,
                        end_line: u32::MAX,
                        end_col: 0,
                    },
                    branches: vec![],
                },
            ],
            declarations: vec![],
        };
        model.upsert(&summary, Some(&details));
        let markers = model.gutter_markers_for_uri("file:///repo/src/malformed.rs");
        assert_eq!(markers.len(), MAX_STATEMENT_LINE_SPAN as usize + 1);
        assert_eq!(markers.first().unwrap().line_0based, 0);
        assert_eq!(markers.last().unwrap().line_0based, u32::MAX);
    }
}
