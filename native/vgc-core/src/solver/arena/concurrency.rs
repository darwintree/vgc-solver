//! Independent of coordinate promotion. Once installed, pages live as long
//! as the node, so a worker can hold a counter across matrix writes.

use super::storage::{DENSE_LIMIT, PAGE};
use std::sync::atomic::{AtomicU16, AtomicU8, Ordering};
use std::sync::OnceLock;

pub const CELL_UNEXPANDED: u8 = 0;
pub const CELL_EXPANDING: u8 = 1;
pub const CELL_EXPANDED: u8 = 2;

pub struct InFlightGuard<'a>(&'a AtomicU16);

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Debug, Default)]
struct ConcurrencyPage {
    state: [AtomicU8; PAGE],
    in_flight: [AtomicU16; PAGE],
}

#[derive(Debug)]
enum Counters {
    Dense {
        state: Box<[AtomicU8]>,
        in_flight: Box<[AtomicU16]>,
    },
    Sparse {
        pages: Box<[OnceLock<Box<ConcurrencyPage>>]>,
    },
}

#[derive(Debug)]
pub struct CellConcurrency {
    pub(crate) memory: Option<std::sync::Arc<crate::solver::memory_budget::MemoryBudget>>,
    m: usize,
    n: usize,
    counters: Counters,
}

/// Select dense slices once outside the virtual-loss ranking loops.
pub(crate) struct DenseCounters<'a> {
    n: usize,
    state: &'a [AtomicU8],
    in_flight: &'a [AtomicU16],
}

pub(crate) trait CounterRead {
    fn load_state(&self, i: usize, j: usize) -> u8;
    fn get_in_flight(&self, i: usize, j: usize) -> u16;
}

impl CounterRead for DenseCounters<'_> {
    #[inline]
    fn load_state(&self, i: usize, j: usize) -> u8 {
        self.state[i * self.n + j].load(Ordering::Acquire)
    }
    #[inline]
    fn get_in_flight(&self, i: usize, j: usize) -> u16 {
        self.in_flight[i * self.n + j].load(Ordering::Acquire)
    }
}

impl CounterRead for CellConcurrency {
    #[inline]
    fn load_state(&self, i: usize, j: usize) -> u8 {
        self.load_state(i, j)
    }
    #[inline]
    fn get_in_flight(&self, i: usize, j: usize) -> u16 {
        self.get_in_flight(i, j)
    }
}

impl CellConcurrency {
    pub(crate) fn dense(&self) -> Option<DenseCounters<'_>> {
        match &self.counters {
            Counters::Dense { state, in_flight } => Some(DenseCounters {
                n: self.n,
                state,
                in_flight,
            }),
            Counters::Sparse { .. } => None,
        }
    }

    pub fn new(m: usize, n: usize) -> Self {
        Self::for_node(m, n, false)
    }

    pub(crate) fn for_node(m: usize, n: usize, root: bool) -> Self {
        let count = m * n;
        let counters = if root || count <= DENSE_LIMIT {
            Counters::Dense {
                state: (0..count).map(|_| AtomicU8::new(CELL_UNEXPANDED)).collect(),
                in_flight: (0..count).map(|_| AtomicU16::new(0)).collect(),
            }
        } else {
            Counters::Sparse {
                pages: (0..count.div_ceil(PAGE)).map(|_| OnceLock::new()).collect(),
            }
        };
        Self {
            m,
            n,
            counters,
            memory: None,
        }
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        match &self.counters {
            Counters::Dense { state, in_flight } => {
                size_of_val(&**state) + size_of_val(&**in_flight)
            }
            Counters::Sparse { pages } => {
                size_of_val(&**pages)
                    + pages.iter().filter(|p| p.get().is_some()).count()
                        * size_of::<ConcurrencyPage>()
            }
        }
    }

    pub fn len(&self) -> usize {
        self.m * self.n
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    fn cell<const INIT: bool>(&self, i: usize, j: usize) -> Option<(&AtomicU8, &AtomicU16)> {
        debug_assert!(i < self.m && j < self.n);
        let idx = i * self.n + j;
        match &self.counters {
            Counters::Dense { state, in_flight } => Some((&state[idx], &in_flight[idx])),
            Counters::Sparse { pages } => {
                let slot = &pages[idx / PAGE];
                let page = if INIT {
                    slot.get_or_init(|| {
                        if let Some(memory) = &self.memory {
                            memory.add(size_of::<ConcurrencyPage>());
                        }
                        Box::new(ConcurrencyPage {
                            state: [const { AtomicU8::new(CELL_UNEXPANDED) }; PAGE],
                            in_flight: [const { AtomicU16::new(0) }; PAGE],
                        })
                    })
                } else {
                    slot.get()?
                };
                Some((&page.state[idx % PAGE], &page.in_flight[idx % PAGE]))
            }
        }
    }

    #[inline]
    pub fn load_state(&self, i: usize, j: usize) -> u8 {
        self.cell::<false>(i, j)
            .map_or(CELL_UNEXPANDED, |(s, _)| s.load(Ordering::Acquire))
    }

    #[inline]
    pub fn get_in_flight(&self, i: usize, j: usize) -> u16 {
        self.cell::<false>(i, j)
            .map_or(0, |(_, f)| f.load(Ordering::Acquire))
    }

    pub(crate) fn ensure_page(
        &self,
        i: usize,
        j: usize,
        run: &crate::solver::search::Advance,
    ) -> bool {
        if let Counters::Sparse { pages } = &self.counters {
            let slot = &pages[(i * self.n + j) / PAGE];
            if slot.get().is_none() {
                let size = size_of::<ConcurrencyPage>();
                if !run.admit(size) {
                    return false;
                }
                if slot.set(Box::new(ConcurrencyPage::default())).is_err() {
                    run.memory.resize(size, 0);
                }
            }
        }
        true
    }

    pub fn try_claim_expand(&self, i: usize, j: usize) -> bool {
        let (state, _) = self.cell::<true>(i, j).unwrap();
        state
            .compare_exchange(
                CELL_UNEXPANDED,
                CELL_EXPANDING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    pub fn release_expand_claim(&self, i: usize, j: usize) {
        if let Some((state, _)) = self.cell::<false>(i, j) {
            let _ = state.compare_exchange(
                CELL_EXPANDING,
                CELL_UNEXPANDED,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }

    pub fn mark_expanded(&self, i: usize, j: usize) {
        let (state, _) = self.cell::<true>(i, j).unwrap();
        state.store(CELL_EXPANDED, Ordering::Release);
    }

    pub fn enter_in_flight(&self, i: usize, j: usize) -> InFlightGuard<'_> {
        let (_, count) = self.cell::<true>(i, j).unwrap();
        count.fetch_add(1, Ordering::AcqRel);
        InFlightGuard(count)
    }
}
