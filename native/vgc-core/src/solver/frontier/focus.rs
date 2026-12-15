//! Root coordinates and proof direction for focused traversals.
use super::scan::{adjust_score, tie_break, Scan};
use super::{Candidate, FrontierConfig, FrontierScratch};
use crate::solver::arena::{BoundSnapshot, ChunkedArena, NodeMatrix, SearchNode};
use rustc_hash::FxHashMap;
use std::ops::Range;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FocusTarget {
    #[default]
    Root,
    Row(u16),
    Col(u16),
    Pair(u16, u16),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FocusGoal {
    UpperAtMost(f64),
    LowerAtLeast(f64),
}

impl FocusGoal {
    pub(crate) fn target(self) -> f64 {
        match self {
            Self::UpperAtMost(t) | Self::LowerAtLeast(t) => t,
        }
    }
}

impl FocusTarget {
    pub(crate) fn validate(self, m: usize, n: usize) -> Result<(), &'static str> {
        match self {
            Self::Row(i) | Self::Pair(i, _) if i as usize >= m => Err("focus row out of range"),
            Self::Col(j) | Self::Pair(_, j) if j as usize >= n => Err("focus column out of range"),
            Self::Root => Ok(()),
            _ if m == 0 || n == 0 => Err("focus requires a nonempty root matrix"),
            _ => Ok(()),
        }
    }

    pub(super) fn ranges(self, matrix: &NodeMatrix) -> (Range<usize>, Range<usize>) {
        let one = |k: u16| k as usize..k as usize + 1;
        match self {
            Self::Root => (0..matrix.m, 0..matrix.n),
            Self::Pair(i, j) => (one(i), one(j)),
            Self::Row(i) => (one(i), 0..matrix.n),
            Self::Col(j) => (0..matrix.m, one(j)),
        }
    }

    // Always use the published endpoints seen by snapshot readers. For P2
    // take the minimum on the negative transpose, including both endpoints.
    pub(crate) fn interval(self, matrix: &NodeMatrix, root: BoundSnapshot) -> [f64; 2] {
        if self == Self::Root {
            return [root.lower, root.upper];
        }
        if let Self::Pair(i, j) = self {
            return matrix.cells.bounds(matrix.idx(i as usize, j as usize));
        }
        let (rows, cols) = self.ranges(matrix);
        let (mut lower, mut upper) = (1_f64, 1_f64);
        for i in rows {
            for j in cols.clone() {
                let [lo, hi] = matrix.cells.bounds(matrix.idx(i, j));
                let (lo, hi) = self.orient(lo, hi);
                lower = lower.min(lo);
                upper = upper.min(hi);
            }
        }
        [lower, upper]
    }

    fn orient(self, lo: f64, hi: f64) -> (f64, f64) {
        if matches!(self, Self::Col(_)) {
            (-hi, -lo)
        } else {
            (lo, hi)
        }
    }
}

pub(super) fn choose(
    arena: &ChunkedArena,
    root: &SearchNode,
    matrix: &NodeMatrix,
    config: &FrontierConfig,
    scratch: &mut FrontierScratch,
) -> Option<(Candidate, bool)> {
    let focus = config.focus;
    let turn = scratch.focus_turn.wrapping_add(config.worker_id as u32);
    scratch.focus_turn = scratch.focus_turn.wrapping_add(1);
    let priority = turn % 3;
    let col = matches!(focus, FocusTarget::Col(_));
    let lower = match focus {
        FocusTarget::Pair(..) => config.lower_target().is_some() || turn.is_multiple_of(2),
        _ => (priority == 0) != col,
    };
    let (rows, cols) = focus.ranges(matrix);
    let scan = Scan::new(matrix, matrix.cells.dense());
    // A pair has no competing candidates or equivalent groups to rank.
    if let FocusTarget::Pair(i, j) = focus {
        let (i, j) = (i as usize, j as usize);
        let (lo, hi) = scan.bounds(i, j);
        let gap = hi - lo;
        return (gap > config.min_gap
            && scan.has_live_leaf(arena, i, j, &scratch.child_scratch.path, config.min_gap))
        .then_some((
            Candidate {
                i,
                j,
                gap,
                score: gap,
            },
            lower,
        ));
    }
    let mut groups = FxHashMap::default();
    let mut best = None;
    let mut rank = (f64::NEG_INFINITY, 0., 0u64);
    for i in rows {
        for j in cols.clone() {
            let (lo, hi) = scan.bounds(i, j);
            let gap = hi - lo;
            if gap <= config.min_gap {
                continue;
            }
            // Check a folded group once. An opposing witness may put all its
            // weight on a later alias, so rank every weight on the same work.
            let live =
                || scan.has_live_leaf(arena, i, j, &scratch.child_scratch.path, config.min_gap);
            let (ri, rj) = if let Some(id) = scan.group_id(i, j) {
                let Some(coords) = *groups.entry(id).or_insert_with(|| live().then_some((i, j)))
                else {
                    continue;
                };
                coords
            } else {
                (i, j)
            };
            let (floor, ceiling) = focus.orient(lo, hi);
            let width = adjust_score(config, root.concurrency.get(), ri, rj, gap);
            // The best live endpoint wins. Equal or absent witness scores
            // fall through to the widest live group, then worker tie breaking.
            let score = match priority {
                0 => -floor,
                1 => -ceiling,
                _ => {
                    let weight = if col {
                        matrix.lower_solution.as_ref().and_then(|s| s.p1.get(i))
                    } else {
                        matrix.upper_solution.as_ref().and_then(|s| s.p2.get(j))
                    };
                    weight.copied().unwrap_or(0.) * width
                }
            };
            let next = (score, width, tie_break(config, ri, rj));
            if next > rank {
                rank = next;
                best = Some((
                    Candidate {
                        i: ri,
                        j: rj,
                        gap,
                        score,
                    },
                    lower,
                ));
            }
        }
    }
    best
}
