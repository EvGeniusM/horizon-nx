use horizon_mod_runtime::frame_bench::{CaptureError, spans::*};

const LIMITS: Limits = Limits {
    spans: 4,
    depth: 3,
    transition: 2,
};
fn meta(id: u64) -> SpanMeta {
    SpanMeta {
        start_frame_id: Some(0),
        ..SpanMeta::new(id, Phase::ServerTick)
    }
}
fn bounds(s: &Span) -> (u64, u64, bool, bool) {
    (s.start_us, s.end_us, s.clipped_start, s.clipped_end)
}
fn edge(t: &mut Track, e: Edge, at: u64) {
    t.begin_transition().unwrap();
    t.publish(e, at).unwrap();
}

#[test]
fn server_crosses_open_and_close() {
    let mut t = Track::new(Lane::Server, LIMITS);
    t.enter(2000, meta(6)).unwrap();
    t.enter(9000, meta(7)).unwrap();
    t.begin_transition().unwrap();
    t.leave(7, 15000).unwrap();
    t.leave(6, 22000).unwrap();
    assert!(t.spans().is_empty());
    t.publish(Edge::Open, 10000).unwrap();
    edge(&mut t, Edge::Close, 40000);
    assert_eq!(t.spans().len(), 2);
    let find = |id| t.spans().iter().find(|s| s.meta.id == id).unwrap();
    let (parent, child) = (find(6), find(7));
    assert_eq!(bounds(parent), (10000, 22000, true, false));
    assert_eq!(bounds(child), (10000, 15000, true, false));
    assert_eq!(child.parent_id, Some(6));
    assert_eq!(parent.meta.start_frame_id, None);
    assert!(t.complete());
}

#[test]
fn late_close_is_idempotent() {
    for (start, end, want) in [
        (2, 48, Some((10, 40, true, true))),
        (10, 40, Some((10, 40, false, false))),
        (2, 10, None),
        (40, 48, None),
        (22, 48, Some((22, 40, false, true))),
    ] {
        let mut t = Track::new(Lane::Server, LIMITS);
        if start < 10 {
            t.enter(start, meta(1)).unwrap();
        }
        edge(&mut t, Edge::Open, 10);
        if start >= 10 {
            t.enter(start, meta(1)).unwrap();
        }
        t.begin_transition().unwrap();
        t.leave(1, end).unwrap();
        t.publish(Edge::Close, 40).unwrap();
        assert_eq!(
            t.spans().iter().map(bounds).collect::<Vec<_>>(),
            want.into_iter().collect::<Vec<_>>()
        );
    }
    let mut t = Track::new(Lane::Server, LIMITS);
    t.enter(2, meta(1)).unwrap();
    edge(&mut t, Edge::Open, 10);
    t.enter(12, meta(2)).unwrap();
    edge(&mut t, Edge::Close, 40);
    assert_eq!(t.spans().len(), 2);
    t.leave(2, 45).unwrap();
    t.leave(1, 48).unwrap();
    assert_eq!(t.spans().len(), 2);
    assert!(t.spans().iter().all(|s| s.clipped_end && s.end_us == 40));
}

#[test]
fn cancelled_transition_restores_previous_state() {
    let mut t = Track::new(Lane::Server, LIMITS);
    for id in 1..=2 {
        t.begin_transition().unwrap();
        t.enter(id * 10, meta(id)).unwrap();
        t.leave(id, id * 10 + 1).unwrap();
        t.publish(Edge::Cancel, 0).unwrap();
        if id == 1 {
            edge(&mut t, Edge::Open, 15);
        }
    }
    t.enter(22, meta(3)).unwrap();
    t.leave(3, 22).unwrap();
    edge(&mut t, Edge::Close, 25);
    assert_eq!(t.spans().len(), 1);
    assert_eq!(bounds(&t.spans()[0]), (20, 21, false, false));
}

#[test]
fn invalid_nesting_and_timeout_cannot_complete() {
    let mut t = Track::new(Lane::Server, LIMITS);
    edge(&mut t, Edge::Open, 10);
    t.enter(12, meta(1)).unwrap();
    assert!(t.leave(1, 11).is_err());
    t.enter(13, meta(2)).unwrap();
    assert!(t.leave(1, 14).is_err());
    t.leave(2, 15).unwrap();
    t.leave(1, 16).unwrap();
    assert!(t.enter(17, meta(2)).is_err());
    t.begin_transition().unwrap();
    t.timeout();
    assert!(!t.complete());
    assert!(t.publish(Edge::Close, 20).is_err());
}

#[test]
fn losing_a_parent_in_transition_is_explicit() {
    let mut t = Track::new(
        Lane::Server,
        Limits {
            transition: 1,
            ..LIMITS
        },
    );
    t.enter(1, meta(6)).unwrap();
    t.enter(2, meta(7)).unwrap();
    t.begin_transition().unwrap();
    t.leave(7, 13).unwrap();
    assert_eq!(t.leave(6, 14), Err(CaptureError::Overflow));
    t.publish(Edge::Open, 10).unwrap();
    edge(&mut t, Edge::Close, 20);
    assert_eq!(t.lost(), 1);
    assert!(!t.complete());
    assert_eq!(t.spans()[0].parent_id, Some(6));
}

#[test]
fn closing_at_the_same_microsecond_is_order_independent() {
    for end in [40, 41] {
        for publish_first in [true, false] {
            let mut t = Track::new(Lane::Server, LIMITS);
            edge(&mut t, Edge::Open, 10);
            t.enter(12, meta(1)).unwrap();
            t.enter(15, meta(2)).unwrap();
            t.begin_transition().unwrap();
            if publish_first {
                t.publish(Edge::Close, 40).unwrap();
            }
            t.leave(2, end).unwrap();
            t.leave(1, 41).unwrap();
            if !publish_first {
                t.publish(Edge::Close, 40).unwrap();
            }
            assert_eq!(t.spans().len(), 2);
            let find = |id| t.spans().iter().find(|s| s.meta.id == id).unwrap();
            assert_eq!(bounds(find(2)), (15, 40, false, end > 40));
            assert_eq!(bounds(find(1)), (12, 40, false, true));
        }
    }
}
