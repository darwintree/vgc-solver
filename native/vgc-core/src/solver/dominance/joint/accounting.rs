use super::*;
impl JointShardStore {
    pub(crate) fn heap_bytes(
        &self,
        counts: &mut crate::solver::memory_report::MemoryCounts,
    ) -> usize {
        use crate::solver::memory_report::{spill, state_bytes, vec_bytes};
        counts.joint_lazy_only_groups = self.lazy_groups.used();
        let bytes = self.groups.heap_bytes(
            |key| state_bytes(&key.state),
            |group| {
                counts.joint_groups += 1;
                let view = &group.view;
                let mut bytes = spill(&view.sides) + spill(&view.bits) + spill(&view.modes);
                {
                    let w = group.witnesses.read().unwrap_or_else(|e| e.into_inner());
                    for list in [&w.lower, &w.upper] {
                        bytes +=
                            vec_bytes(list) + list.iter().map(|x| spill(&x.vec)).sum::<usize>();
                    }
                }
                bytes += group
                    .active
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .heap_bytes();
                bytes += group
                    .concrete
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .heap_bytes(&mut counts.joint_watchers);
                for corners in [&group.lower_corners, &group.upper_corners] {
                    bytes += corners
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .heap_bytes(&mut counts.joint_watchers);
                }
                bytes
            },
        );
        debug_assert_eq!(counts.joint_watchers, self.lazy_watchers.used());
        bytes
    }
}

pub(super) fn initial_bytes(key: &JointGroupKey, group: &Arc<JointGroup>) -> usize {
    use crate::solver::memory_report::{arc_bytes, spill, state_bytes};
    let view = &group.view;
    let mut bytes = state_bytes(&key.state)
        + arc_bytes(group)
        + spill(&view.bits)
        + spill(&view.modes)
        + spill(&view.sides);
    if view.sides.spilled() {
        bytes += group.active.lock().unwrap().heap_bytes()
            + group.concrete.lock().unwrap().heap_bytes(&mut 0);
        for corners in [&group.lower_corners, &group.upper_corners] {
            bytes += corners.lock().unwrap().heap_bytes(&mut 0);
        }
    }
    bytes
}
pub(super) fn witness_bytes(w: &JointWitnesses, spilled: bool) -> usize {
    use crate::solver::memory_report::{spill, vec_bytes};
    let mut bytes = vec_bytes(&w.lower) + vec_bytes(&w.upper);
    if spilled {
        bytes += w
            .lower
            .iter()
            .chain(&w.upper)
            .map(|w| spill(&w.vec))
            .sum::<usize>();
    }
    bytes
}
