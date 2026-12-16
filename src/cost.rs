//! Cost model for logical plans (v0.7).
//!
//! Two pieces:
//!
//!   1. The [`CostModel`] trait. Users plug in whatever statistics
//!      they have - exact node counts from a catalog, sampled
//!      counts, or hand-tuned defaults. The trait carries methods
//!      for the three knobs that drive plan cost: scan cardinality,
//!      expand fan-out, and filter selectivity.
//!
//!   2. [`CardinalityCostModel`] - a permissive default that knows
//!      nothing concrete and applies simple constants. Useful for
//!      tests, demos, and "good enough until you have stats."
//!
//! Cost is estimated by [`estimate_cost`], which walks the plan tree
//! and returns a single `f64` - bigger is more expensive. The score
//! is unitless; what matters is comparing two plans against the same
//! model.
//!
//! The point of v0.7 is to give the optimizer something to score
//! against. Future passes (v0.8+) can try multiple rewrite candidates
//! and keep the cheapest.

use std::collections::HashMap;

use crate::ast::{Direction, Expr, RelationshipRange, StartLookup, StartPoint};
use crate::plan::Plan;

/// Pluggable cost model. All methods have permissive defaults so
/// implementors can override only what they have stats for.
pub trait CostModel {
    /// Estimated number of rows produced by `Scan { label }`.
    fn scan_cardinality(&self, _label: Option<&str>) -> f64 {
        1_000.0
    }

    /// Estimated fan-out per row when expanding along `rel_types` in
    /// `direction`. A fan-out of 1.0 means "exactly one neighbor on
    /// average."
    fn expand_fanout(&self, _rel_types: &[String], _direction: Direction) -> f64 {
        2.0
    }

    /// Estimated selectivity of `pred` - the fraction of rows that
    /// pass it. Must be in `[0.0, 1.0]`.
    fn filter_selectivity(&self, _pred: &Expr) -> f64 {
        0.1
    }

    /// Estimated CSV records produced for each input row.
    fn load_csv_rows(&self, _url: &Expr) -> f64 {
        1_000.0
    }

    /// Estimated collection elements produced for each input row by UNWIND.
    fn unwind_rows(&self, expression: &Expr) -> f64 {
        match expression {
            Expr::List(items) => items.len() as f64,
            _ => 10.0,
        }
    }

    /// Estimated rows returned by one legacy START lookup point.
    fn start_point_cardinality(&self, point: &StartPoint) -> f64 {
        match &point.lookup {
            StartLookup::All => 10_000.0,
            StartLookup::Ids(ids) => ids.len() as f64,
            StartLookup::Index { .. } => 100.0,
        }
    }
}

/// Cardinality-driven default cost model. No statistics - just
/// configurable defaults plus optional per-label / per-rel-type
/// overrides.
#[derive(Debug, Clone)]
pub struct CardinalityCostModel {
    /// Cardinality of an unlabeled `Scan`.
    pub default_node_count: f64,
    /// Per-label cardinality overrides.
    pub label_counts: HashMap<String, f64>,
    /// Default fan-out when no rel-type-specific value is known.
    pub default_fanout: f64,
    /// Per-rel-type fan-out overrides.
    pub rel_fanouts: HashMap<String, f64>,
    /// Default predicate selectivity.
    pub default_selectivity: f64,
}

impl Default for CardinalityCostModel {
    fn default() -> Self {
        Self {
            default_node_count: 10_000.0,
            label_counts: HashMap::new(),
            default_fanout: 5.0,
            rel_fanouts: HashMap::new(),
            default_selectivity: 0.1,
        }
    }
}

impl CardinalityCostModel {
    pub fn with_label(mut self, label: &str, count: f64) -> Self {
        self.label_counts.insert(label.to_string(), count);
        self
    }

    pub fn with_rel(mut self, rel: &str, fanout: f64) -> Self {
        self.rel_fanouts.insert(rel.to_string(), fanout);
        self
    }
}

impl CostModel for CardinalityCostModel {
    fn scan_cardinality(&self, label: Option<&str>) -> f64 {
        match label {
            Some(l) => self
                .label_counts
                .get(l)
                .copied()
                .unwrap_or(self.default_node_count),
            None => self.default_node_count,
        }
    }

    fn expand_fanout(&self, rel_types: &[String], _direction: Direction) -> f64 {
        if rel_types.is_empty() {
            return self.default_fanout;
        }
        // Average across listed rel-types - the planner doesn't yet
        // know which one a row will follow.
        let total: f64 = rel_types
            .iter()
            .map(|t| {
                self.rel_fanouts
                    .get(t)
                    .copied()
                    .unwrap_or(self.default_fanout)
            })
            .sum();
        total / rel_types.len() as f64
    }

    fn filter_selectivity(&self, _pred: &Expr) -> f64 {
        self.default_selectivity
    }
}

/// Per-operator estimate carrying both rows-out and accumulated cost.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Estimate {
    pub cardinality: f64,
    pub cost: f64,
}

/// Estimate the cost of `plan` against `model`. The returned `f64` is
/// unitless - compare plans, don't compare across models.
pub fn estimate_cost<M: CostModel + ?Sized>(plan: &Plan, model: &M) -> f64 {
    estimate(plan, model).cost
}

/// Same as [`estimate_cost`] but returns the full estimate including
/// estimated cardinality.
pub fn estimate<M: CostModel + ?Sized>(plan: &Plan, model: &M) -> Estimate {
    estimate_with_input(plan, model, 1.0)
}

fn estimate_with_input<M: CostModel + ?Sized>(
    plan: &Plan,
    model: &M,
    segment_cardinality: f64,
) -> Estimate {
    match plan {
        Plan::SegmentInput { .. } => Estimate {
            cardinality: segment_cardinality,
            cost: 0.0,
        },
        Plan::NextUnion { input, union } => {
            let input = estimate_preceding_segment(input, model, segment_cardinality);
            let union = estimate_with_input(union, model, input.cardinality);
            Estimate {
                cardinality: union.cardinality,
                cost: input.cost + union.cost,
            }
        }
        Plan::Empty => Estimate {
            cardinality: 1.0,
            cost: 0.0,
        },
        Plan::CreateIndex { .. }
        | Plan::DropIndex { .. }
        | Plan::CreateNamedIndex { .. }
        | Plan::DropNamedIndex { .. }
        | Plan::CreateNamedNodeConstraint { .. }
        | Plan::DropNamedConstraint { .. }
        | Plan::CreateVectorIndex { .. }
        | Plan::CreateNodeConstraint { .. }
        | Plan::CreateRelationshipConstraint { .. }
        | Plan::DropNodeConstraint { .. }
        | Plan::DropRelationshipConstraint { .. } => Estimate {
            cardinality: 0.0,
            cost: 1.0,
        },
        Plan::Scan { label, .. } => {
            let card = model.scan_cardinality(label.as_deref());
            Estimate {
                cardinality: card,
                cost: card,
            }
        }
        Plan::Expand {
            input,
            rel_types,
            range,
            direction,
            ..
        } => {
            let inp = estimate_with_input(input, model, segment_cardinality);
            let f = relationship_fanout(model.expand_fanout(rel_types, *direction), range.as_ref());
            let card = inp.cardinality * f;
            Estimate {
                cardinality: card,
                cost: inp.cost + card,
            }
        }
        Plan::Filter { input, pred } => {
            let inp = estimate_with_input(input, model, segment_cardinality);
            let sel = model.filter_selectivity(pred).clamp(0.0, 1.0);
            Estimate {
                cardinality: inp.cardinality * sel,
                cost: inp.cost + inp.cardinality,
            }
        }
        Plan::Conditional {
            input,
            branches,
            else_branch,
        } => {
            let mut estimates = branches
                .iter()
                .map(|(_, branch)| estimate_with_input(branch, model, segment_cardinality));
            let first = estimates.next().unwrap_or(Estimate {
                cardinality: 0.0,
                cost: 0.0,
            });
            let mut cardinality = first.cardinality;
            let mut cost = first.cost;
            for branch in estimates {
                cardinality = cardinality.max(branch.cardinality);
                cost += branch.cost;
            }
            if let Some(branch) = else_branch {
                let estimate = estimate_with_input(branch, model, segment_cardinality);
                cardinality = cardinality.max(estimate.cardinality);
                cost += estimate.cost;
            }
            let input = estimate_with_input(input, model, segment_cardinality);
            Estimate {
                cardinality: input.cardinality * cardinality,
                cost: input.cost + input.cardinality * cost,
            }
        }
        Plan::PropertyMapFilter { input, map, .. } => {
            let inp = estimate_with_input(input, model, segment_cardinality);
            let sel = model.filter_selectivity(map).clamp(0.0, 1.0);
            Estimate {
                cardinality: inp.cardinality * sel,
                cost: inp.cost + inp.cardinality,
            }
        }
        Plan::PlannerHint { input, .. } => estimate_with_input(input, model, segment_cardinality),
        Plan::PeriodicCommit { input, .. } => {
            estimate_with_input(input, model, segment_cardinality)
        }
        Plan::Explain { input } => estimate_with_input(input, model, segment_cardinality),
        Plan::Profile { input } => estimate_with_input(input, model, segment_cardinality),
        Plan::Create {
            input,
            unique,
            patterns,
        } => {
            let inp = estimate_with_input(input, model, segment_cardinality);
            let work =
                inp.cardinality * patterns.len().max(1) as f64 * if *unique { 2.0 } else { 1.0 };
            Estimate {
                cardinality: inp.cardinality,
                cost: inp.cost + work,
            }
        }
        Plan::Insert { input, patterns } | Plan::Replace { input, patterns } => {
            let input = estimate_with_input(input, model, segment_cardinality);
            let work = input.cardinality * patterns.len().max(1) as f64;
            Estimate {
                cardinality: input.cardinality,
                cost: input.cost + work,
            }
        }
        Plan::Merge { input, actions, .. } => {
            let inp = estimate_with_input(input, model, segment_cardinality);
            let work = inp.cardinality * (1 + actions.len()) as f64;
            Estimate {
                cardinality: inp.cardinality,
                cost: inp.cost + work,
            }
        }
        Plan::Set { input, items } => {
            let inp = estimate_with_input(input, model, segment_cardinality);
            Estimate {
                cardinality: inp.cardinality,
                cost: inp.cost + inp.cardinality * items.len().max(1) as f64,
            }
        }
        Plan::Remove { input, items } => {
            let inp = estimate_with_input(input, model, segment_cardinality);
            Estimate {
                cardinality: inp.cardinality,
                cost: inp.cost + inp.cardinality * items.len().max(1) as f64,
            }
        }
        Plan::Delete {
            input, expressions, ..
        } => {
            let inp = estimate_with_input(input, model, segment_cardinality);
            Estimate {
                cardinality: inp.cardinality,
                cost: inp.cost + inp.cardinality * expressions.len().max(1) as f64,
            }
        }
        Plan::Unwind {
            input, expression, ..
        } => {
            let inp = estimate_with_input(input, model, segment_cardinality);
            let cardinality = inp.cardinality * model.unwind_rows(expression).max(0.0);
            Estimate {
                cardinality,
                cost: inp.cost + cardinality,
            }
        }
        Plan::Foreach {
            input,
            expression,
            updates,
            ..
        } => {
            let inp = estimate_with_input(input, model, segment_cardinality);
            let body = estimate_with_input(updates, model, segment_cardinality);
            let iterations = model.unwind_rows(expression).max(0.0);
            Estimate {
                cardinality: inp.cardinality,
                cost: inp.cost + inp.cardinality * iterations * body.cost.max(1.0),
            }
        }
        Plan::Start {
            input,
            points,
            predicate,
        } => {
            let inp = estimate_with_input(input, model, segment_cardinality);
            let lookup_rows = points.iter().fold(1.0, |rows, point| {
                rows * model.start_point_cardinality(point).max(0.0)
            });
            let unfiltered = inp.cardinality * lookup_rows;
            let selectivity = predicate
                .as_ref()
                .map_or(1.0, |expr| model.filter_selectivity(expr).clamp(0.0, 1.0));
            Estimate {
                cardinality: unfiltered * selectivity,
                cost: inp.cost + unfiltered,
            }
        }
        Plan::Project { input, .. } => {
            let inp = estimate_with_input(input, model, segment_cardinality);
            Estimate {
                cardinality: inp.cardinality,
                cost: inp.cost + inp.cardinality,
            }
        }
        Plan::Sort { input, .. } => {
            let inp = estimate_with_input(input, model, segment_cardinality);
            let n = inp.cardinality.max(1.0);
            Estimate {
                cardinality: n,
                cost: inp.cost + n * n.ln().max(1.0),
            }
        }
        Plan::Limit { input, count } => {
            let inp = estimate_with_input(input, model, segment_cardinality);
            let lim = expr_as_f64(count).unwrap_or(inp.cardinality);
            Estimate {
                cardinality: lim.min(inp.cardinality),
                cost: inp.cost + lim.min(inp.cardinality),
            }
        }
        Plan::Skip { input, count } => {
            let inp = estimate_with_input(input, model, segment_cardinality);
            let skip = expr_as_f64(count).unwrap_or(0.0);
            Estimate {
                cardinality: (inp.cardinality - skip).max(0.0),
                cost: inp.cost + inp.cardinality,
            }
        }
        Plan::Cartesian { left, right } => {
            let l = estimate_with_input(left, model, segment_cardinality);
            let r = estimate_with_input(right, model, segment_cardinality);
            let card = l.cardinality * r.cardinality;
            Estimate {
                cardinality: card,
                cost: l.cost + r.cost + card,
            }
        }
        Plan::Optional { input, optional } => {
            let i = estimate_with_input(input, model, segment_cardinality);
            let o = estimate_with_input(optional, model, segment_cardinality);
            // Outer-apply: at least the input rows pass through; up
            // to the optional rows extend them.
            let card = i.cardinality.max(o.cardinality);
            Estimate {
                cardinality: card,
                cost: i.cost + o.cost + i.cardinality,
            }
        }
        Plan::ShortestPath { input, .. } => {
            let input = estimate_with_input(input, model, segment_cardinality);
            Estimate {
                cardinality: input.cardinality,
                cost: input.cost + input.cardinality,
            }
        }
        Plan::NamedPath { input, .. } => {
            let input = estimate_with_input(input, model, segment_cardinality);
            Estimate {
                cardinality: input.cardinality,
                cost: input.cost + input.cardinality,
            }
        }
        Plan::ProcedureCall { input, .. } => {
            let input = estimate_with_input(input, model, segment_cardinality);
            Estimate {
                cardinality: input.cardinality,
                cost: input.cost + input.cardinality,
            }
        }
        Plan::LoadCsv { input, url, .. } => {
            let input = estimate_with_input(input, model, segment_cardinality);
            let cardinality = input.cardinality * model.load_csv_rows(url).max(0.0);
            Estimate {
                cardinality,
                cost: input.cost + cardinality,
            }
        }
        Plan::Distinct { input } => {
            let i = estimate_with_input(input, model, segment_cardinality);
            // Conservatively assume at most half the rows survive dedup.
            // Without statistics, any estimate is speculative.
            Estimate {
                cardinality: (i.cardinality / 2.0).max(1.0),
                cost: i.cost + i.cardinality,
            }
        }
        Plan::Union { left, right, all } => {
            let left = estimate_with_input(left, model, segment_cardinality);
            let right = estimate_with_input(right, model, segment_cardinality);
            let combined = left.cardinality + right.cardinality;
            let cardinality = if *all || combined == 0.0 {
                combined
            } else {
                (combined / 2.0).max(1.0)
            };
            Estimate {
                cardinality,
                cost: left.cost + right.cost + combined,
            }
        }
        Plan::Subquery { input, subquery } => {
            let outer = estimate_with_input(input, model, segment_cardinality);
            let inner = estimate_with_input(subquery, model, segment_cardinality);
            Estimate {
                cardinality: outer.cardinality * inner.cardinality.max(1.0),
                cost: outer.cost + inner.cost,
            }
        }
        Plan::SubqueryInTransactions {
            input,
            subquery,
            returns_rows,
            ..
        } => {
            let outer = estimate_with_input(input, model, segment_cardinality);
            let inner = estimate_with_input(subquery, model, segment_cardinality);
            Estimate {
                cardinality: if *returns_rows {
                    outer.cardinality * inner.cardinality
                } else {
                    outer.cardinality
                },
                cost: outer.cost + inner.cost,
            }
        }
        Plan::Use { input, .. } | Plan::SubqueryScope { input, .. } => {
            estimate_with_input(input, model, segment_cardinality)
        }
        Plan::Next { input } => estimate_preceding_segment(input, model, segment_cardinality),
        Plan::Finish { input } => Estimate {
            cardinality: 0.0,
            cost: estimate_with_input(input, model, segment_cardinality).cost,
        },
    }
}

fn estimate_preceding_segment<M: CostModel + ?Sized>(
    input: &Plan,
    model: &M,
    segment_cardinality: f64,
) -> Estimate {
    let mut estimate = estimate_with_input(input, model, segment_cardinality);
    if matches!(input, Plan::Finish { .. }) {
        estimate.cardinality = 1.0;
    }
    estimate
}

fn relationship_fanout(base: f64, range: Option<&RelationshipRange>) -> f64 {
    let Some(range) = range else {
        return base;
    };
    // Unbounded paths use three representative hop counts. Cap exponents so
    // malformed or extreme user bounds cannot overflow the heuristic.
    let start = range.start.unwrap_or(1).min(16);
    let end = range.end.unwrap_or(start.saturating_add(2)).min(16);
    if start > end {
        return 0.0;
    }
    (start..=end).map(|hops| base.powi(hops as i32)).sum()
}

fn expr_as_f64(e: &Expr) -> Option<f64> {
    match e {
        Expr::Literal(crate::ast::Literal::Int(n)) => Some(*n as f64),
        Expr::Literal(crate::ast::Literal::Float(f)) => Some(*f),
        _ => None,
    }
}
