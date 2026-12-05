//! Commit Graph rail/lane layout & branch/tag/HEAD ref badge parser for SCM.

use rustcode_platform::render::Rgba;
use rustcode_protocols::git::GitGraphCommit;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphRefKind {
    Head,
    LocalBranch,
    RemoteBranch,
    Tag,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphRefBadge {
    pub label: String,
    pub kind: GraphRefKind,
}

/// One visual commit row with precomputed lane index, rail colors, and parent rail edges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphCommitRow {
    pub commit: GitGraphCommit,
    pub lane: usize,
    pub color_index: usize,
    /// Active rails passing through this row: `(lane_index, color_index)`.
    pub active_lanes: Vec<(usize, usize)>,
    /// Parent connections leaving this row: `(from_lane, to_lane, color_index)`.
    pub parent_edges: Vec<(usize, usize, usize)>,
    pub badges: Vec<GraphRefBadge>,
}

/// Distinct rail color palette for commit graph lanes.
pub fn graph_rail_color(color_index: usize) -> Rgba {
    const PALETTE: &[(f32, f32, f32)] = &[
        (0.28, 0.66, 0.96), // blue
        (0.32, 0.80, 0.48), // green
        (0.94, 0.64, 0.24), // orange
        (0.80, 0.46, 0.92), // purple
        (0.26, 0.82, 0.84), // cyan
        (0.92, 0.36, 0.46), // rose
    ];
    let (r, g, b) = PALETTE[color_index % PALETTE.len()];
    Rgba::new(r, g, b, 1.0)
}

/// Parse Git `%D` ref strings (e.g. `"HEAD -> main"`, `"origin/main"`, `"tag: v1.0"`) into typed badges.
pub fn parse_ref_badges(refs: &[String]) -> Vec<GraphRefBadge> {
    let mut badges = Vec::new();
    for raw in refs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(target) = trimmed.strip_prefix("HEAD -> ") {
            badges.push(GraphRefBadge {
                label: format!("HEAD → {}", target.trim()),
                kind: GraphRefKind::Head,
            });
        } else if trimmed == "HEAD" {
            badges.push(GraphRefBadge {
                label: "HEAD".to_string(),
                kind: GraphRefKind::Head,
            });
        } else if let Some(tag) = trimmed.strip_prefix("tag: ") {
            badges.push(GraphRefBadge {
                label: format!("🏷 {}", tag.trim()),
                kind: GraphRefKind::Tag,
            });
        } else if trimmed.contains('/') {
            badges.push(GraphRefBadge {
                label: trimmed.to_string(),
                kind: GraphRefKind::RemoteBranch,
            });
        } else {
            badges.push(GraphRefBadge {
                label: trimmed.to_string(),
                kind: GraphRefKind::LocalBranch,
            });
        }
    }
    badges
}

/// Compute colored lane assignments and merge/branch rail edges from a chronological
/// list of [`GitGraphCommit`] entries (newest first, as produced by `GitBackend::commit_graph`).
pub fn compute_commit_graph_lanes(commits: &[GitGraphCommit]) -> Vec<GraphCommitRow> {
    // Each slot tracks an expected next commit hash on that lane and its assigned color index.
    let mut lanes: Vec<Option<(String, usize)>> = Vec::new();
    let mut next_color = 0usize;
    let mut rows = Vec::with_capacity(commits.len());

    for commit in commits {
        // Find existing lane expecting this commit, or allocate the first free lane.
        let (lane_idx, color_idx) = if let Some(pos) = lanes
            .iter()
            .position(|slot| slot.as_ref().is_some_and(|(h, _)| h == &commit.hash))
        {
            let col = lanes[pos].as_ref().map_or(0, |(_, c)| *c);
            (pos, col)
        } else if let Some(free_pos) = lanes.iter().position(Option::is_none) {
            let col = next_color;
            next_color += 1;
            lanes[free_pos] = Some((commit.hash.clone(), col));
            (free_pos, col)
        } else {
            let col = next_color;
            next_color += 1;
            let pos = lanes.len();
            lanes.push(Some((commit.hash.clone(), col)));
            (pos, col)
        };

        let active_lanes: Vec<(usize, usize)> = lanes
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| slot.as_ref().map(|(_, c)| (i, *c)))
            .collect();

        // Clear any duplicate lanes also pointing at this commit (branch merge convergence).
        for (i, slot) in lanes.iter_mut().enumerate() {
            if i != lane_idx && slot.as_ref().is_some_and(|(h, _)| h == &commit.hash) {
                *slot = None;
            }
        }

        let mut parent_edges = Vec::new();
        if commit.parents.is_empty() {
            lanes[lane_idx] = None;
        } else {
            // First parent continues on the same lane & color.
            let first_parent = &commit.parents[0];
            if let Some(existing_lane) = lanes
                .iter()
                .enumerate()
                .find(|(i, slot)| {
                    *i != lane_idx && slot.as_ref().is_some_and(|(h, _)| h == first_parent)
                })
                .map(|(i, _)| i)
            {
                let target_color = lanes[existing_lane].as_ref().map_or(color_idx, |(_, c)| *c);
                parent_edges.push((lane_idx, existing_lane, target_color));
                lanes[lane_idx] = None;
            } else {
                lanes[lane_idx] = Some((first_parent.clone(), color_idx));
                parent_edges.push((lane_idx, lane_idx, color_idx));
            }

            // Secondary parents (merges) connect to existing lanes or fork a new colored rail.
            for parent_hash in commit.parents.iter().skip(1) {
                if let Some(existing_lane) = lanes
                    .iter()
                    .position(|slot| slot.as_ref().is_some_and(|(h, _)| h == parent_hash))
                {
                    let pcol = lanes[existing_lane].as_ref().map_or(0, |(_, c)| *c);
                    parent_edges.push((lane_idx, existing_lane, pcol));
                } else if let Some(free_pos) = lanes.iter().position(Option::is_none) {
                    let pcol = next_color;
                    next_color += 1;
                    lanes[free_pos] = Some((parent_hash.clone(), pcol));
                    parent_edges.push((lane_idx, free_pos, pcol));
                } else {
                    let pcol = next_color;
                    next_color += 1;
                    let pos = lanes.len();
                    lanes.push(Some((parent_hash.clone(), pcol)));
                    parent_edges.push((lane_idx, pos, pcol));
                }
            }
        }

        // Trim trailing empty lanes so graph width stays compact.
        while lanes.last().is_some_and(Option::is_none) {
            lanes.pop();
        }

        rows.push(GraphCommitRow {
            badges: parse_ref_badges(&commit.refs),
            commit: commit.clone(),
            lane: lane_idx,
            color_index: color_idx,
            active_lanes,
            parent_edges,
        });
    }

    rows
}
