//! Dependency-graph topological peeling and cycle-breaking two-phase step planner.

use super::{BatchOperation, ExecutionPlan, ExecutionStep, normalized_path_key};
use crate::core::model::BatchMode;
use crate::core::util::time_entropy_u64;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

const MAX_TEMP_PATH_ATTEMPTS: u32 = 10_000;

struct DependencyGraph {
    forced_temp: Vec<bool>,
    dependents: Vec<Vec<usize>>,
    blocked_by_count: Vec<usize>,
}

/// Plans a cycle-safe execution sequence for `operations`.
///
/// - For `Copy`, steps are direct copies.
/// - For `Rename` / `Move`:
///   1. Case-only renames (`norm(src) == norm(dst)`) are routed through two-phase temp renames.
///   2. Topological peeling executes acyclic shift chains (`1->2`, `2->3`) in safe reverse order
///      (`2->3` first, then `1->2`) without even needing temp files.
///   3. Any remaining cycles (`a<->b`, `a->b->c->a`) are broken via atomic same-directory temp
///      names (`ToTemp` phase followed by `FromTemp` phase).
#[must_use]
pub fn plan_execution(mode: BatchMode, operations: Vec<BatchOperation>) -> ExecutionPlan {
    if mode == BatchMode::Copy {
        let steps = operations
            .iter()
            .enumerate()
            .map(|(idx, op)| ExecutionStep::Copy {
                op_index: idx,
                from: op.src.clone(),
                to: op.dst.clone(),
                is_dir: op.is_dir,
            })
            .collect();
        return ExecutionPlan {
            mode,
            operations,
            steps,
            used_two_phase: false,
        };
    }

    let mut graph = build_dependency_graph(&operations);
    let mut steps = Vec::with_capacity(operations.len() * 2);
    let scheduled = topological_peel(&operations, &mut graph, &mut steps);

    let remaining: Vec<usize> = scheduled
        .iter()
        .enumerate()
        .filter_map(|(i, &done)| (!done).then_some(i))
        .collect();
    let used_two_phase = !remaining.is_empty();

    if used_two_phase {
        append_two_phase_steps(&operations, &remaining, &mut steps);
    }

    ExecutionPlan {
        mode,
        operations,
        steps,
        used_two_phase,
    }
}

fn build_dependency_graph(operations: &[BatchOperation]) -> DependencyGraph {
    let n = operations.len();
    let src_to_idx: HashMap<(String, String), usize> = operations
        .iter()
        .enumerate()
        .map(|(i, op)| (normalized_path_key(&op.src), i))
        .collect();

    // Case-only renames (`norm(src) == norm(dst)`) are forced through a temp name because
    // Windows/macOS filesystems treat them as case-insensitive collisions.
    let mut forced_temp = vec![false; n];
    // Edge `j -> i`: op `i` writes to `dst_i` occupied by `src_j`, so `j` must run before `i`.
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut blocked_by_count = vec![0usize; n];

    for (i, op) in operations.iter().enumerate() {
        if op.src == op.dst {
            continue;
        }
        let src_key = normalized_path_key(&op.src);
        let dst_key = normalized_path_key(&op.dst);
        if src_key == dst_key {
            if let Some(slot) = forced_temp.get_mut(i) {
                *slot = true;
            }
            continue;
        }
        if let Some(&j) = src_to_idx.get(&dst_key)
            && j != i
        {
            if let Some(deps) = dependents.get_mut(j) {
                deps.push(i);
            }
            if let Some(count) = blocked_by_count.get_mut(i) {
                *count = 1;
            }
        }
    }

    DependencyGraph {
        forced_temp,
        dependents,
        blocked_by_count,
    }
}

fn topological_peel(
    operations: &[BatchOperation],
    graph: &mut DependencyGraph,
    steps: &mut Vec<ExecutionStep>,
) -> Vec<bool> {
    let mut queue = collect_ready_ops(graph);
    let mut scheduled = vec![false; operations.len()];

    while let Some(u) = queue.pop_front() {
        let Some(op) = operations.get(u) else {
            continue;
        };
        if let Some(done) = scheduled.get_mut(u) {
            *done = true;
        }
        steps.push(direct_step_for_op(u, op));
        release_dependents(u, graph, &mut queue);
    }

    scheduled
}

fn collect_ready_ops(graph: &DependencyGraph) -> VecDeque<usize> {
    graph
        .forced_temp
        .iter()
        .zip(graph.blocked_by_count.iter())
        .enumerate()
        .filter_map(|(i, (&forced, &blocked))| (!forced && blocked == 0).then_some(i))
        .collect()
}

fn direct_step_for_op(op_index: usize, op: &BatchOperation) -> ExecutionStep {
    if op.src == op.dst {
        ExecutionStep::SetTimestamp {
            op_index,
            path: op.dst.clone(),
        }
    } else {
        ExecutionStep::DirectRename {
            op_index,
            from: op.src.clone(),
            to: op.dst.clone(),
        }
    }
}

fn release_dependents(u: usize, graph: &mut DependencyGraph, queue: &mut VecDeque<usize>) {
    let Some(deps) = graph.dependents.get(u) else {
        return;
    };
    for &dep in deps {
        if graph.forced_temp.get(dep).copied().unwrap_or(false) {
            continue;
        }
        let Some(count) = graph.blocked_by_count.get_mut(dep) else {
            continue;
        };
        if *count > 0 {
            *count -= 1;
            if *count == 0 {
                queue.push_back(dep);
            }
        }
    }
}

fn append_two_phase_steps(
    operations: &[BatchOperation],
    remaining: &[usize],
    steps: &mut Vec<ExecutionStep>,
) {
    let batch_nonce = time_entropy_u64(
        0x5EED_CAFE_u64,
        (operations.len() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15),
    );

    let mut reserved_temps: HashSet<(String, String)> = HashSet::with_capacity(remaining.len());
    let mut temp_paths: Vec<(usize, PathBuf)> = Vec::with_capacity(remaining.len());

    // Phase 1A: move all cycle / case-only sources to collision-free same-directory temp paths.
    for &i in remaining {
        let Some(op) = operations.get(i) else {
            continue;
        };
        let parent = op.src.parent().unwrap_or_else(|| Path::new(""));
        let temp = pick_unique_temp_path(parent, batch_nonce, i, &mut reserved_temps);
        steps.push(ExecutionStep::ToTemp {
            op_index: i,
            from: op.src.clone(),
            temp: temp.clone(),
        });
        temp_paths.push((i, temp));
    }

    // Phase 2: move every temp path to its final destination.
    for (i, temp) in temp_paths {
        if let Some(op) = operations.get(i) {
            steps.push(ExecutionStep::FromTemp {
                op_index: i,
                temp,
                to: op.dst.clone(),
            });
        }
    }
}

fn pick_unique_temp_path(
    parent: &Path,
    nonce: u64,
    index: usize,
    reserved: &mut HashSet<(String, String)>,
) -> PathBuf {
    for attempt in 0..MAX_TEMP_PATH_ATTEMPTS {
        let name = if attempt == 0 {
            format!(".__ren_tmp_{nonce:08x}_{index}")
        } else {
            format!(".__ren_tmp_{nonce:08x}_{index}_{attempt}")
        };
        let candidate = parent.join(&name);
        let key = normalized_path_key(&candidate);
        if !reserved.contains(&key) && !candidate.exists() {
            reserved.insert(key);
            return candidate;
        }
    }
    let fallback = parent.join(format!(
        ".__ren_tmp_{nonce:016x}_{index}_{MAX_TEMP_PATH_ATTEMPTS}"
    ));
    reserved.insert(normalized_path_key(&fallback));
    fallback
}
