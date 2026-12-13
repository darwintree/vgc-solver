use super::support::*;

#[test]
fn bound_lower_and_upper_improve_monotonically() {
    let bound = SeqlockBound::new_unbounded();
    let lo = bound.update_lower(-0.5, 3, 0b100, true);
    assert!(lo.changed && lo.lower_improved && !lo.upper_improved);
    assert_eq!(lo.snapshot.lower, -0.5);
    assert_eq!(lo.snapshot.lower_depth, 3);
    assert_eq!(lo.snapshot.lower_faint_mask, 0b100);
    assert!(lo.snapshot.lower_used_drain);

    let hi = bound.update_upper(0.25, 2, 0b010, false);
    assert!(hi.upper_improved && !hi.lower_improved);
    assert_eq!(hi.snapshot.width(), 0.75);
    assert_eq!(hi.snapshot.upper_depth, 2);

    let worse = bound.update_lower(-0.9, 1, 0, false);
    assert!(!worse.changed);
    assert_eq!(worse.snapshot.lower, -0.5);
}

#[test]
fn bound_epsilon_ignores_tiny_and_float_noise() {
    let bound = SeqlockBound::new_unbounded();
    bound.update_lower(-0.5, 1, 0, false);
    let tiny = bound.update_lower(-0.5 + EPSILON * 0.5, 2, 0, false);
    assert!(!tiny.changed);
    let accepted = bound.update_lower(-0.5 + EPSILON * 2.0, 2, 0, false);
    assert!(accepted.changed && accepted.lower_improved);
    let same_again = bound.update_lower(-0.5 + EPSILON * 2.0, 2, 0, false);
    assert!(!same_again.changed);
}

#[test]
fn bound_crossing_clamps_and_merges_depth() {
    let bound = SeqlockBound::new_unbounded();
    bound.update_upper(0.4, 7, 0b001, true);
    let lo = bound.update_lower(0.9, 2, 0b010, false);
    assert_eq!(lo.snapshot.lower, 0.4);
    assert_eq!(lo.snapshot.lower_depth, 7);
    assert!(lo.snapshot.lower <= lo.snapshot.upper);

    let bound = SeqlockBound::new_unbounded();
    bound.update_lower(-0.4, 7, 0b100, false);
    let hi = bound.update_upper(-0.9, 2, 0b001, true);
    assert_eq!(hi.snapshot.upper, -0.4);
    assert_eq!(hi.snapshot.upper_depth, 7);
    assert!(hi.snapshot.lower <= hi.snapshot.upper);
}

#[test]
fn bound_exact_and_terminal() {
    let bound = SeqlockBound::new_terminal(0.75);
    let snap = bound.read();
    assert_eq!(snap.lower, 0.75);
    assert_eq!(snap.width(), 0.0);
    assert!(snap.exact_certified);

    let bound = SeqlockBound::new_unbounded();
    assert!(!bound.read().exact_certified);
    let marked = bound.mark_exact();
    assert!(marked.exact_changed && marked.changed);
    assert!(bound.read().exact_certified);
    let again = bound.mark_exact();
    assert!(!again.changed);
}

#[test]
fn bound_eight_thread_readers_never_see_torn_intervals() {
    let bound = Arc::new(SeqlockBound::new_unbounded());
    let writers = 4;
    let iterations = 20_000;
    let mut handles = Vec::new();
    for t in 0..THREADS {
        let bound = Arc::clone(&bound);
        handles.push(thread::spawn(move || {
            if t < writers {
                for k in 0..iterations {
                    let step = k as f64 / iterations as f64;
                    bound.update_lower(-1.0 + step * 0.5, 1, 0, false);
                    bound.update_upper(1.0 - step * 0.5, 1, 0, false);
                }
            } else {
                let mut last_lower = DEFAULT_LOWER;
                let mut last_upper = DEFAULT_UPPER;
                for _ in 0..iterations {
                    let snap = bound.read();
                    assert!(snap.lower <= snap.upper, "torn interval");
                    assert!(snap.lower >= DEFAULT_LOWER && snap.upper <= DEFAULT_UPPER);
                    assert!(snap.lower >= last_lower - 1e-12, "lower went backwards");
                    assert!(snap.upper <= last_upper + 1e-12, "upper went backwards");
                    last_lower = snap.lower;
                    last_upper = snap.upper;
                }
            }
        }));
    }
    for handle in handles {
        handle.join().expect("thread panicked");
    }
    let snap = bound.read();
    assert!(snap.lower > DEFAULT_LOWER && snap.upper < DEFAULT_UPPER);
    assert!(snap.lower >= -0.5 - 1e-3 && snap.upper <= 0.5 + 1e-3);
    assert!(snap.lower <= snap.upper);
}
