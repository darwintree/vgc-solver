use super::*;
use crate::solver::persistent::graph::{backup, expand};

// Derive the next increment from the durable prefix, including after
// eviction or restart. Scheduled increments are 2, 4, 8, 16, 16, ...
fn widen(rev: &mut Revision, store: &mut Store, game: &impl Game, k: usize) -> Result<()> {
    let n = rev.weights().1.len();
    let (r, c) = (k / n, k % n);
    let done = rev.info(r, c)?.map_or(0, |x| x.materialized);
    let batch = (done.min(14) + 2).next_power_of_two() as usize;
    rev.widen(store, game, r, c, batch)?;
    Ok(())
}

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

fn mark_spent(store: &mut Store, id: NodeId, spent: [bool; 2]) -> Result<()> {
    let mut s = store.summary(id)?;
    if s.spent != spent {
        s.spent = spent;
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
                if !cell.live(class) {
                    continue;
                }

                let gain = if upper {
                    S - cell.bounds.upper.ticks()
                } else {
                    cell.bounds.lower.ticks()
                };
                if gain == 0 {
                    return Some(k);
                }
                if gain < goal && deficient.is_none_or(|(g, _)| gain < g) {
                    deficient = Some((gain, k));
                }
                if fallback.is_none_or(|(g, _)| gain < g) {
                    fallback = Some((gain, k));
                }
            }
            if let Some((_, k)) = deficient {
                return Some(k);
            }
        }
    }
    fallback.map(|(_, k)| k)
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
        // Keep sharing exact prefixes (including cycle deferrals) until
        // crossing a split. Then pin that continuation to its direction.
        let lane = (k, class.lane());
        let shared = (k, SHARED_LANE);
        let key = if self.trails.contains_key(&lane) {
            lane
        } else {
            shared
        };
        let trail = self.trails.entry(key).or_default();
        if trail.raise_at != 0 && account.units >= trail.raise_at {
            trail.raise();
        }
        let probe = !trail.frames().is_empty() && account.units >= account.probe;
        if probe {
            let top = view.at(k);
            account.probe = account.units + 32 + account.units.isqrt();
            if top.more && !top.overdue(class).is_some_and(|(_, fresh)| fresh) {
                widen(&mut root.rev, store, game, k)?;
                root.certify(store)?;
                return Ok(0);
            }
            if top
                .overdue(class)
                .is_some_and(|(child, _)| child != trail.frames()[0].0)
            {
                trail.rewind();
            }
        }
        // A backup can close the tip while this obligation is preempted.
        let mut id = trail.focus();
        let mut s = store.summary(id)?;
        while id != ROOT && (class.exhausted(s) || s.bounds.lower == s.bounds.upper) {
            trail.pop();
            id = trail.focus();
            s = store.summary(id)?;
        }
        let depth = trail.frames().len() as u64;
        let mut local;
        let local_view;
        let (rev, selection, cell) = if id == ROOT {
            let mut cell = view.at(k);
            if cell.child(class).is_some_and(|(id, _)| !trail.allows(id)) {
                let g = root
                    .rev
                    .inspect_group(store, k as u32, |child| trail.allows(child))?;
                let filtered = view::Cell::from_group(&g);
                if filtered.live(class) {
                    cell = filtered;
                } else {
                    // All shallow continuations have been tried.
                    trail.raise();
                }
            }
            (&mut root.rev, k, cell)
        } else {
            local = Revision::load(store, s)?;
            local_view = View::filtered(store, &local, |child| trail.allows(child))?;
            let region = store.region(id)?;
            let rows = game.action_order(&region, 0, local_view.rows)?;
            let cols = game.action_order(&region, 1, local_view.cols)?;
            validate(&rows, local_view.rows)?;
            validate(&cols, local_view.cols)?;
            let Some(choice) = local_choice(&local_view, &rows, &cols, class, self.target) else {
                if local_view.blocked(class) {
                    trail.defer_branch(account.units, false);
                } else {
                    trail.pop();
                    mark_spent(store, id, local_view.spent())?;
                }
                return Ok(depth);
            };
            let cell = local_view.at(choice);
            (&mut local, choice, cell)
        };
        // Interleave discovery with exploitation. Fresh children are
        // initialized before extending an already large Cartesian product.
        let candidate = if probe && id == ROOT {
            cell.overdue(class)
                .filter(|&(id, _)| trail.allows(id))
                .or(cell.child(class))
        } else {
            cell.child(class)
        };
        let request =
            cell.more && candidate.is_none_or(|(_, fresh)| !fresh && account.units % 4 == 3);
        // A high-mass child may win the normal ranking while a smaller
        // sibling is still unvisited. Spend a widening turn on it first.
        let sibling = cell
            .overdue(class)
            .filter(|&(id, fresh)| fresh && trail.allows(id));
        if request && sibling.is_none() {
            widen(rev, store, game, selection)?;
            if id == ROOT {
                root.certify(store)?;
            } else {
                backup(store, id)?;
                if store.summary(id)?.bounds != s.bounds {
                    trail.improved(id);
                }
            }
            return Ok(depth);
        }
        let selected = if request { sibling } else { candidate };
        let (child, _) = selected.ok_or(Error::Corrupt("missing continuation"))?;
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
        if next.n_rows != 0
            && next.bounds.lower < next.bounds.upper
            && !class.exhausted(next)
            && child != ROOT
        {
            let chance = cell.more || cell.multiple[class.lane()];
            let fork = chance || (id != ROOT && (s.n_rows > 1 || s.n_cols > 1));
            trail.descend(child, fork, chance, account.units);
            if cell.split && key == shared {
                let pinned = self.trails.remove(&shared).unwrap();
                self.trails.insert(lane, pinned);
            }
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
        let improvement = root.improvement(node.bounds);
        let action = self.choose(root);
        // Coalesce sibling terminals before firing a reverse update. Bound
        // both deferral and consecutive propagation so neither can starve.
        let fresh = node.queued
            && self.round % 8 != 7
            && action
                .is_some_and(|(class, k)| v.at(k).child(class).is_some_and(|(_, fresh)| fresh));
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
                // A reverse wake only backs up evidence. Widening requires
                // a new selection against the updated binding replies.
                root.certify(store)?;
            } else {
                if s.model.len == 0 {
                    let model = game.expand(&store.region(id)?)?;
                    expand(store, id, model)?;
                }
                backup(store, id)?;
                if s.n_rows != 0 {
                    if store.summary(id)?.bounds != s.bounds {
                        for lane in 0..=SHARED_LANE {
                            if let Some(trail) = self.trails.get_mut(&(k, lane)) {
                                trail.improved(id);
                            }
                        }
                    }
                    let r = Revision::load(store, s)?;
                    let spent = View::read(store, &r)?.spent();
                    mark_spent(store, id, spent)?;
                }
            }
            self.bill(class, k, u64::from(id != ROOT));
            return Ok(true);
        }
        self.backups = 0;
        if let Some(class) = improvement.filter(|_| !node.queued) {
            let k = action.map_or(0, |(_, k)| k);
            store.origin = origin(class, k)?;
            store.tick();
            root.certify(store)?;
            self.bill(class, k, 0);
            return Ok(true);
        }
        let Some((class, k)) = action else {
            return Ok(false);
        };
        store.origin = origin(class, k)?;
        store.tick();
        self.selections += 1;
        self.fair_turns += u64::from(class == Fair);
        let depth = self.descend(store, game, class, k, root)?;
        self.bill(class, k, depth);
        Ok(true)
    }
}
