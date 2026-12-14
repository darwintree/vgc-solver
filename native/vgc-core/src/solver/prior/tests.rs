use super::*;

#[test]
fn root_budget_is_bounded_and_skips_small_or_short_searches() {
    assert_eq!(budget(5, 5, 0), None);
    assert_eq!(budget(48, 60, 3000), None);
    assert_eq!(budget(100, 96, 199), None);
    assert_eq!(budget(100, 96, 200), Some(Duration::from_millis(8)));
    assert_eq!(budget(120, 120, 0), Some(Duration::from_millis(36)));
}

#[test]
fn predictive_regret_finds_asymmetric_mixture_and_respects_deadline() {
    // Equalizing both replies gives x = y = (1/3, 2/3), value = 1/3.
    let a = [1., 0., 0., 0.5];
    let now = Instant::now();
    let (x, y, value) = pcfr::solve(&a, 2, 2, now + Duration::from_secs(1)).unwrap();
    for p in [x, y] {
        assert!((p[0] - 1. / 3.).abs() < 0.02);
        assert!((p[0] + p[1] - 1.).abs() < 1e-10);
    }
    assert!((value - 1. / 3.).abs() < 0.01);
    assert!(pcfr::solve(&a, 2, 2, now).is_none());
}

#[test]
fn adaptive_selection_picks_best_unused_and_preserves_anchors_in_top_candidates() {
    let scores = [0.1f32, 0.9, -0.4, 0.7, 0.9];
    let mut used = [true, false, false, false, false];
    let best_max = rollout::pick_best_unused(&scores, &used, true);
    assert_eq!(best_max, Some(1));
    used[1] = true;
    assert_eq!(rollout::pick_best_unused(&scores, &used, true), Some(4));
    assert_eq!(rollout::pick_best_unused(&scores, &used, false), Some(2));

    let top = rollout::top_candidates(&[0, 2], &scores, 4, true);
    assert_eq!(top, vec![0, 2, 1, 4]);
}
