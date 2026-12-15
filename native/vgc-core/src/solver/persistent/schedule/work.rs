use super::*;
use crate::solver::persistent::graph::{backup, expand};

const BATCH: usize = 16;

// One-based code travels with reverse work in the summary page. Coalesced
// wakes keep the first origin, so the same backup is never billed twice.
fn origin(class: Class, k: usize) -> Result<u32> {
    (4 * k + class as usize + 1)
        .try_into()
        .map_err(|_| Error::Invalid("origin index"))
}

fn unpack(code: u32) -> (Class, usize) {
    let n = code.saturating_sub(1) as usize;
    ([Lower, Upper, Repair, Fair][n % 4], n / 4)
}

fn mark_spent(store: &mut Store, id: NodeId) -> Result<()> {
    let mut s = store.summary(id)?;
    if !s.spent {
        s.spent = true;
        store.save(s)?;
        store.wake(s.parents)?;
    }
    Ok(())
}

// Both directions ask for a minimum certified gain against every
// reply. Upper uses the complementary gain S-U and transposes the axes.
// The goal is a scheduling threshold only. A live satisfied cell remains
// available on the next rung, or as fallback if all campaigns are refuted.
fn local_choice(
    view: &View,
    order: &[usize],
    replies: &[usize],
    class: Class,
    target: Score,
) -> Option<usize> {
    let upper = class == Upper;
    let (outer, inner, secured) = if upper {
        (replies, order, view.pure_complement)
    } else {
        (order, replies, view.pure_lower)
    };
    let goal = if secured < target.ticks() {
        target.ticks()
    } else {
        MILESTONES
            .into_iter()
            .map(|m| milestone(m).ticks())
            .find(|&t| t > secured)
            .unwrap_or(S)
    };
    let mut fallback = None;
    for refuted in [false, true] {
        for &x in outer {
            if (view.potential(x, upper) < goal) != refuted {
                continue;
            }
            let mut deficient = None;
            for &y in inner {
                let (r, c) = if upper { (y, x) } else { (x, y) };
                let k = r * view.cols + c;
                let cell = view.at(k);
                if !cell.live() {
                    continue;
                }
                fallback.get_or_insert(k);
                let gain = if upper {
                    S - cell.bounds.upper.ticks()
                } else {
                    cell.bounds.lower.ticks()
                };
                if gain == 0 {
                    return Some(k);
                }
                if gain < goal {
                    deficient.get_or_insert(k);
                }
            }
            if deficient.is_some() {
                return deficient;
            }
        }
    }
    fallback
}

impl Scheduler {
    pub(in crate::solver::persistent) fn initialize(
        &mut self,
        store: &mut Store,
        game: &impl Game,
    ) -> Result<()> {
        let root = store.summary(ROOT)?;
        if root.n_rows != 0 {
            self.prepare(store, game, root)?;
        }
        Ok(())
    }

    // A root account is a resumable continuation. Descending one more
    // level has an explicit cost, with no recursion or fixed depth limit.
    fn descend(
        &mut self,
        store: &mut Store,
        game: &impl Game,
        class: Class,
        k: usize,
        root: &mut Root,
    ) -> Result<u64> {
        let view = &root.view;
        let account = self.accounts.entry(k).or_insert_with(|| Account {
            seen: view.at(k).bounds,
            ..Account::default()
        });
        let trail = self.trails.entry(k).or_default();
        if trail.raise_at != 0 && account.units >= trail.raise_at {
            trail.raise();
        }
        let probe = !trail.frames().is_empty() && account.units >= account.probe;
        if probe {
            let top = view.at(k).select(true);
            account.probe = account.units + 32 + account.units.isqrt();
            if top.more && !top.child.is_some_and(|(_, fresh)| fresh) {
                root.rev
                    .widen(store, game, k / view.cols, k % view.cols, BATCH)?;
                root.publish(store)?;
                return Ok(0);
            }
            if top
                .child
                .is_some_and(|(child, _)| child != trail.frames()[0].0)
            {
                trail.rewind();
            }
        }
        // A backup can close the tip while this obligation is preempted.
        let mut id = trail.focus();
        let mut s = store.summary(id)?;
        while id != ROOT && (s.spent || s.bounds.lower == s.bounds.upper) {
            trail.pop();
            id = trail.focus();
            s = store.summary(id)?;
        }
        let depth = trail.frames().len() as u64;
        let mut local;
        let local_view;
        let (rev, selection, cell) = if id == ROOT {
            let fair = probe || class == Fair;
            let mut cell = view.at(k).select(fair);
            if cell.child.is_some_and(|(id, _)| !trail.allows(id)) {
                let g = root
                    .rev
                    .inspect_group(store, k as u32, |child| trail.allows(child))?;
                if let Some(next) = if fair { g.overdue } else { g.best } {
                    cell.child = Some((next.id, next.model.len == 0));
                } else if cell.more {
                    cell.child = None;
                } else {
                    // All shallow continuations have been tried.
                    trail.raise();
                }
            }
            (&mut root.rev, k, cell)
        } else {
            local = Revision::load(store, s)?;
            local_view = View::filtered(store, &local, class == Fair, |child| trail.allows(child))?;
            let region = store.region(id)?;
            let rows = game.action_order(&region, 0, local_view.rows)?;
            let cols = game.action_order(&region, 1, local_view.cols)?;
            validate(&rows, local_view.rows)?;
            validate(&cols, local_view.cols)?;
            let Some(choice) = local_choice(&local_view, &rows, &cols, class, self.target) else {
                if local_view.blocked {
                    trail.defer_branch(account.units, false);
                } else {
                    trail.pop();
                    mark_spent(store, id)?;
                }
                return Ok(depth);
            };
            let cell = local_view.at(choice);
            (&mut local, choice, cell)
        };
        // Interleave discovery with exploitation. Fresh children are
        // initialized before extending an already large Cartesian product.
        let widen = cell.more
            && cell
                .child
                .is_none_or(|(_, fresh)| !fresh && account.units % 4 == 3);
        if widen {
            let n = rev.weights().1.len();
            rev.widen(store, game, selection / n, selection % n, BATCH)?;
            if id == ROOT {
                root.publish(store)?;
            } else {
                backup(store, id)?;
                if store.summary(id)?.bounds != s.bounds {
                    trail.improved(id);
                }
            }
            return Ok(depth);
        }
        let (child, _) = cell.child.ok_or(Error::Corrupt("missing continuation"))?;
        if id == ROOT {
            account.probe = account.units + 32 + account.units.isqrt();
        }
        let mut next = store.summary(child)?;
        store.visit(next)?;
        let depth = depth + 1;
        if next.model.len == 0 {
            let model = game.expand(&store.region(child)?)?;
            expand(store, child, model)?;
            backup(store, child)?;
            next = store.summary(child)?;
        }
        if next.n_rows != 0 && next.bounds.lower < next.bounds.upper && !next.spent && child != ROOT
        {
            let fork = cell.more || cell.multiple || (id != ROOT && (s.n_rows > 1 || s.n_cols > 1));
            trail.descend(child, fork, cell.more || cell.multiple, account.units);
        }
        Ok(depth)
    }

    pub(in crate::solver::persistent) fn step(
        &mut self,
        store: &mut Store,
        game: &impl Game,
        root: &mut Root,
    ) -> Result<bool> {
        let node = store.summary(ROOT)?;
        self.prepare(store, game, node)?;
        root.prepare(store, self)?;
        let v = &root.view;
        let coverage = root.coverage();
        let weights_changed =
            self.best != root.rev.weights().0 && coverage.floor() > node.bounds.lower;
        let action = self.choose(v, coverage);
        // Coalesce sibling terminals before firing a reverse update. Bound
        // both deferral and consecutive propagation so neither can starve.
        let fresh = node.queued
            && self.round % 8 != 7
            && action.is_some_and(|(_, k)| v.at(k).child.is_some_and(|(_, fresh)| fresh));
        if store.pending() && (action.is_none() || (!fresh && self.backups < 3)) {
            let id = store.pop()?.ok_or(Error::Corrupt("work queue"))?;
            let s = store.summary(id)?;
            let (class, k) = unpack(s.origin);
            if k >= v.rows * v.cols {
                return Err(Error::Corrupt("backup origin"));
            }
            store.origin = origin(class, k)?;
            self.backups += 1;
            if id == ROOT {
                let cell = v.at(k);
                if cell.more
                    && cell.child.is_none()
                    && v.cells.contains_key(&k)
                    && self.account(k).until <= self.round
                {
                    root.rev.widen(store, game, k / v.cols, k % v.cols, BATCH)?;
                }
                if weights_changed {
                    root.reweight(store, &self.best)?;
                }
                root.publish(store)?;
            } else {
                if s.model.len == 0 {
                    let model = game.expand(&store.region(id)?)?;
                    expand(store, id, model)?;
                }
                backup(store, id)?;
                if s.n_rows != 0 {
                    if store.summary(id)?.bounds != s.bounds {
                        if let Some(trail) = self.trails.get_mut(&k) {
                            trail.improved(id);
                        }
                    }
                    let r = Revision::load(store, s)?;
                    if !View::read(store, &r, false)?.live() {
                        mark_spent(store, id)?;
                    }
                }
            }
            self.bill(class, k, u64::from(id != ROOT));
            return Ok(true);
        }
        self.backups = 0;
        if weights_changed && !node.queued {
            let k = action.map_or(0, |(_, k)| k);
            store.origin = origin(Repair, k)?;
            store.tick();
            root.reweight(store, &self.best)?;
            root.publish(store)?;
            self.bill(Repair, k, 0);
            return Ok(true);
        }
        let Some((class, k)) = action else {
            return Ok(false);
        };
        store.origin = origin(class, k)?;
        store.tick();
        let depth = self.descend(store, game, class, k, root)?;
        self.bill(class, k, depth);
        Ok(true)
    }
}
