//! Session payloads extend ABI v2 without changing the one-shot wire format.
use super::*;
use crate::solver::search::{
    AdvanceOptions, FocusGoal, FocusTarget, SessionOptions, SessionSnapshot,
};

pub const PAYLOAD_SESSION_OPTIONS: u8 = 7;
pub const PAYLOAD_ADVANCE_OPTIONS: u8 = 8;
pub const PAYLOAD_SESSION_SNAPSHOT: u8 = 9;

fn nonnegative(value: f64, field: &'static str) -> Result<f64, AbiError> {
    if !value.is_finite() || value < 0. {
        return Err(AbiError::InvalidValue(field));
    }
    Ok(value)
}

pub(super) fn safe_int(value: u64, field: &'static str) -> Result<u64, AbiError> {
    if value > (1 << 53) - 1 {
        return Err(AbiError::InvalidValue(field));
    }
    Ok(value)
}

pub fn encode_session_options(o: &SessionOptions) -> Vec<u8> {
    let mut w = BinaryWriter::with_capacity(20);
    w.write_header(PAYLOAD_SESSION_OPTIONS);
    w.write_f64(o.tolerance);
    write_solver_flags(&mut w, o);
    w.into_vec()
}

pub fn decode_session_options(bytes: &[u8]) -> Result<SessionOptions, AbiError> {
    let mut r = BinaryReader::new(bytes);
    r.read_header(PAYLOAD_SESSION_OPTIONS)?;
    let tolerance = nonnegative(r.read_f64()?, "session tolerance")?;
    let flags = r.read_u8()?;
    if flags & !(OPT_FLAG_WARM_START_ROOT | OPT_FLAG_LAZY_CELLS | OPT_FLAG_DISABLE_PRIOR) != 0 {
        return Err(AbiError::InvalidValue("session flags"));
    }
    let selection_policy = policy_from_u8(r.read_u8()?)?;
    let threads = r.read_u16()? as usize;
    if !(1..=64).contains(&threads) {
        return Err(AbiError::InvalidValue("threads (1..=64)"));
    }
    r.ensure_eof()?;
    Ok(SessionOptions {
        tolerance,
        warm_start_root: flags & OPT_FLAG_WARM_START_ROOT != 0,
        lazy_cells: flags & OPT_FLAG_LAZY_CELLS != 0,
        enable_prior: flags & OPT_FLAG_DISABLE_PRIOR == 0,
        selection_policy,
        threads,
    })
}

pub fn encode_advance_options(o: &AdvanceOptions) -> Result<Vec<u8>, AbiError> {
    o.validate_focus().map_err(AbiError::InvalidValue)?;
    let mut w = BinaryWriter::with_capacity(42);
    w.write_header(PAYLOAD_ADVANCE_OPTIONS);
    w.write_u64(safe_int(o.max_search_ms, "max_search_ms")?);
    w.write_u32(
        o.max_nodes
            .try_into()
            .map_err(|_| AbiError::InvalidValue("max_nodes"))?,
    );
    w.write_u64(safe_int(o.max_bytes as u64, "max_bytes")?);
    let (tag, i, j) = match o.focus {
        FocusTarget::Root => match o.focus_goal {
            None => (0, 0, 0),
            Some(FocusGoal::UpperAtMost(_)) => (6, 0, 0),
            Some(FocusGoal::LowerAtLeast(_)) => (7, 0, 0),
        },
        FocusTarget::Row(i) => (1, i, 0),
        FocusTarget::Col(j) => (2, 0, j),
        FocusTarget::Pair(i, j) => {
            let tag = match o.focus_goal {
                None => 3,
                Some(FocusGoal::UpperAtMost(_)) => 4,
                Some(FocusGoal::LowerAtLeast(_)) => 5,
            };
            (tag, i, j)
        }
    };
    w.write_u8(tag);
    w.write_u16(i);
    w.write_u16(j);
    w.write_bool(o.focus_tolerance.is_some());
    w.write_f64(
        o.focus_goal
            .map(FocusGoal::target)
            .or(o.focus_tolerance)
            .unwrap_or_default(),
    );
    Ok(w.into_vec())
}

pub fn decode_advance_options(bytes: &[u8]) -> Result<AdvanceOptions, AbiError> {
    let mut r = BinaryReader::new(bytes);
    r.read_header(PAYLOAD_ADVANCE_OPTIONS)?;
    let max_search_ms = safe_int(r.read_u64()?, "max_search_ms")?;
    let max_nodes = r.read_u32()? as usize;
    let max_bytes = safe_int(r.read_u64()?, "max_bytes")?
        .try_into()
        .map_err(|_| AbiError::InvalidValue("max_bytes"))?;
    let tag = r.read_u8()?;
    let focus = match (tag, r.read_u16()?, r.read_u16()?) {
        (0 | 6 | 7, 0, 0) => FocusTarget::Root,
        (1, i, 0) => FocusTarget::Row(i),
        (2, 0, j) => FocusTarget::Col(j),
        (3..=5, i, j) => FocusTarget::Pair(i, j),
        _ => return Err(AbiError::InvalidValue("focus kind or coordinates")),
    };
    let has_tolerance = r.read_bool()?;
    let value = r.read_f64()?;
    r.ensure_eof()?;
    let focus_goal = match tag {
        4 | 6 => Some(FocusGoal::UpperAtMost(value)),
        5 | 7 => Some(FocusGoal::LowerAtLeast(value)),
        _ => {
            nonnegative(value, "focus_tolerance")?;
            None
        }
    };
    let options = AdvanceOptions {
        max_search_ms,
        max_nodes,
        max_bytes,
        focus,
        focus_tolerance: has_tolerance.then_some(value),
        focus_goal,
    };
    options.validate_focus().map_err(AbiError::InvalidValue)?;
    Ok(options)
}

pub fn encode_session_snapshot(snapshot: &SessionSnapshot) -> Vec<u8> {
    let mut w = BinaryWriter::with_capacity(288 + snapshot.result.payoff_matrix.len() * 24);
    w.write_header(PAYLOAD_SESSION_SNAPSHOT);
    write_result_body(&mut w, &snapshot.result);
    w.write_bool(snapshot.focus_satisfied);
    w.write_u64(snapshot.retained_bytes as u64);
    w.write_f64(snapshot.advance_search_ms);
    w.into_vec()
}

pub fn decode_session_snapshot(bytes: &[u8]) -> Result<SessionSnapshot, AbiError> {
    let mut r = BinaryReader::new(bytes);
    r.read_header(PAYLOAD_SESSION_SNAPSHOT)?;
    let mut result = read_result_body(&mut r, true)?;
    let focus_satisfied = r.read_bool()?;
    let retained_bytes = safe_int(r.read_u64()?, "retained_bytes")?
        .try_into()
        .map_err(|_| AbiError::InvalidValue("retained_bytes"))?;
    result.stats.retained_bytes = retained_bytes;
    let advance_search_ms = nonnegative(r.read_f64()?, "advance_search_ms")?;
    r.ensure_eof()?;
    Ok(SessionSnapshot {
        root_converged: result.converged,
        result,
        focus_satisfied,
        retained_bytes,
        advance_search_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_frame(bytes: &[u8], rejects: impl Fn(&[u8]) -> bool) {
        for len in 0..bytes.len() {
            assert!(rejects(&bytes[..len]));
        }
        let mut extra = bytes.to_vec();
        extra.push(1);
        assert!(rejects(&extra));
        let mut wrong = bytes.to_vec();
        wrong[6] = 6;
        assert!(rejects(&wrong));
    }

    #[test]
    fn session_options_layout_and_validation() {
        let o = SessionOptions {
            tolerance: 0.1,
            threads: 64,
            enable_prior: false,
            selection_policy: SelectionPolicy::Joint,
            ..Default::default()
        };
        let b = encode_session_options(&o);
        assert_eq!(&b[16..], &[7, 2, 64, 0]);
        assert_eq!(decode_session_options(&b), Ok(o));
        check_frame(&b, |buf| decode_session_options(buf).is_err());
        for (idx, value) in [(16, 8), (17, 3), (18, 0), (18, 65)] {
            let mut bad = b.clone();
            bad[idx] = value;
            assert!(decode_session_options(&bad).is_err());
        }
        for t in [-1., f64::INFINITY, f64::NAN] {
            let mut bad = b.clone();
            bad[8..16].copy_from_slice(&t.to_le_bytes());
            assert!(decode_session_options(&bad).is_err());
        }
    }

    #[test]
    fn advance_layout_and_validation() {
        for focus in [
            FocusTarget::Root,
            FocusTarget::Row(3),
            FocusTarget::Col(5),
            FocusTarget::Pair(1, 2),
        ] {
            for focus_tolerance in [None, Some(0.), Some(0.001)] {
                let o = AdvanceOptions {
                    max_search_ms: 78,
                    max_nodes: 100,
                    max_bytes: 1 << 35,
                    focus,
                    focus_tolerance,
                    focus_goal: None,
                };
                let b = encode_advance_options(&o).unwrap();
                assert_eq!(b.len(), 42);
                assert_eq!(decode_advance_options(&b), Ok(o));
                check_frame(&b, |buf| decode_advance_options(buf).is_err());
            }
        }
        let b = encode_advance_options(&AdvanceOptions::default()).unwrap();
        for (idx, value) in [
            (15, 1),
            (27, 1),
            (28, 8),
            (29, 1),
            (31, 1),
            (33, 2),
            (41, 0xff),
        ] {
            let mut bad = b.clone();
            bad[idx] = value;
            assert!(decode_advance_options(&bad).is_err());
        }
    }

    #[test]
    fn pair_goal_wire_layout_and_validation() {
        for (tag, goal) in [
            (4, FocusGoal::UpperAtMost(-0.25)),
            (5, FocusGoal::LowerAtLeast(0.75)),
        ] {
            let options = AdvanceOptions {
                focus: FocusTarget::Pair(3, 7),
                focus_goal: Some(goal),
                ..Default::default()
            };
            let mut bytes = encode_advance_options(&options).unwrap();
            assert_eq!(bytes.len(), 42);
            assert_eq!(&bytes[28..34], &[tag, 3, 0, 7, 0, 0]);
            assert_eq!(&bytes[34..], &goal.target().to_le_bytes());
            assert_eq!(decode_advance_options(&bytes), Ok(options));
            check_frame(&bytes, |buf| decode_advance_options(buf).is_err());
            for focus in [FocusTarget::Row(3), FocusTarget::Col(7)] {
                assert!(encode_advance_options(&AdvanceOptions { focus, ..options }).is_err());
            }
            assert!(encode_advance_options(&AdvanceOptions {
                focus_tolerance: Some(0.),
                ..options
            })
            .is_err());
            bytes[33] = 1;
            assert!(decode_advance_options(&bytes).is_err());
            bytes[33] = 0;
            for target in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.01, 1.01] {
                bytes[34..].copy_from_slice(&target.to_le_bytes());
                assert!(decode_advance_options(&bytes).is_err());
            }
        }
    }

    #[test]
    fn root_goals_have_canonical_v2_frames() {
        for (tag, goal) in [
            (6, FocusGoal::UpperAtMost(-0.25)),
            (7, FocusGoal::LowerAtLeast(-0.25)),
        ] {
            let options = AdvanceOptions {
                max_search_ms: 1,
                max_nodes: 2,
                max_bytes: 3,
                focus_goal: Some(goal),
                ..Default::default()
            };
            let frame = [
                b'V', b'G', b'C', b'N', 2, 0, 8, 0, 1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0,
                0, 0, 0, 0, tag, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xd0, 0xbf,
            ];
            assert_eq!(encode_advance_options(&options).unwrap(), frame);
            assert_eq!(decode_advance_options(&frame), Ok(options));
            check_frame(&frame, |buf| decode_advance_options(buf).is_err());
            for (offset, byte) in [
                (28, 8),
                (28, 255),
                (29, 1),
                (30, 1),
                (31, 1),
                (32, 1),
                (33, 1),
                (33, 2),
            ] {
                let mut bad = frame;
                bad[offset] = byte;
                assert!(decode_advance_options(&bad).is_err());
            }
            for value in [
                f64::NAN,
                f64::INFINITY,
                f64::NEG_INFINITY,
                (-1_f64).next_down(),
                1_f64.next_up(),
            ] {
                let mut bad = frame;
                bad[34..].copy_from_slice(&value.to_le_bytes());
                assert!(decode_advance_options(&bad).is_err());
            }
        }
    }

    #[test]
    fn snapshot_embeds_one_shot_body_and_independent_completion() {
        let mut result = super::super::tests::sample_result(Some("time"));
        result.stats.retained_bytes = 12345;
        let body = encode_solve_result(&result);
        let snapshot = SessionSnapshot {
            root_converged: true,
            focus_satisfied: false,
            retained_bytes: 12345,
            advance_search_ms: 2.5,
            result,
        };
        let b = encode_session_snapshot(&snapshot);
        assert_eq!(&b[8..b.len() - 17], &body[8..]);
        assert_eq!(decode_session_snapshot(&b), Ok(snapshot));
        check_frame(&b, |buf| decode_session_snapshot(buf).is_err());
        for (idx, value) in [
            (40, 4),
            (body.len(), 2),
            (body.len() + 8, 1),
            (body.len() + 16, 0xff),
        ] {
            let mut bad = b.clone();
            bad[idx] = value;
            assert!(decode_session_snapshot(&bad).is_err());
        }
    }
}
