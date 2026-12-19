use horizon_mod_runtime::frame_bench::gpu::*;

#[test]
fn gpu_replies_follow_submission() {
    let mut g = GpuLedger::new(RunId::new("one").unwrap(), 4);
    let a = g.issue(0, Some(91)).unwrap();
    let b = g.issue(1, Some(92)).unwrap();
    let c = g.issue(2, None).unwrap();
    let d = g.issue(3, Some(93)).unwrap();
    g.resolve(c, Some(2), Err(GpuStatus::Busy)).unwrap();
    g.resolve(b, None, Ok(4)).unwrap();
    g.resolve(a, None, Ok(7)).unwrap();
    g.seal();
    let rows = g.records();
    assert_eq!(
        rows.iter().map(|r| r.duration_us).collect::<Vec<_>>(),
        [Some(7), Some(4), None, None]
    );
    assert_eq!(rows[2].status, GpuStatus::Busy);
    assert_eq!(rows[2].received_in, Some(2));
    assert_eq!(rows[3].status, GpuStatus::PendingAtClose);
    assert_eq!(rows[3].submit_id, Some(93));
    assert!(g.resolve(d, None, Ok(1)).is_err());
    assert!(g.issue(4, None).is_err());
}

#[test]
fn stale_gpu_key() {
    let mut g = GpuLedger::new(RunId::new("two").unwrap(), 2);
    let key = g.issue(0, Some(5)).unwrap();
    let stale = GpuKey {
        run_id: RunId::new("one").unwrap(),
        ..key
    };
    assert!(g.resolve(stale, None, Ok(11)).is_err());
    assert!(g.issue(0, None).is_err());
    assert!(g.resolve(key, None, Err(GpuStatus::Ok)).is_err());
    g.resolve(key, None, Ok(0)).unwrap();
    assert!(g.resolve(key, None, Ok(12)).is_err());
    g.seal();
    assert_eq!(
        (g.records()[0].status, g.records()[0].duration_us),
        (GpuStatus::Ok, Some(0))
    );
}

#[test]
fn missing_replies_and_capture_ids() {
    for invalid in ["", "a,b", "ñ", "-", "\n", &"a".repeat(44)] {
        assert!(RunId::new(invalid).is_err());
    }
    let id = RunId::new(&"A_2".repeat(14)).unwrap();
    assert_eq!(id.as_str(), "A_2".repeat(14));
    let mut g = GpuLedger::new(id, 5);
    for (i, status) in [
        GpuStatus::Unsupported,
        GpuStatus::Busy,
        GpuStatus::Cancelled,
        GpuStatus::ReadError,
        GpuStatus::InvalidTicks,
    ]
    .into_iter()
    .enumerate()
    {
        let key = g.issue(i as u32, None).unwrap();
        g.resolve(key, None, Err(status)).unwrap();
        let r = &g.records()[i];
        assert_eq!(
            (r.frame_id, r.status, r.duration_us),
            (i as u32, status, None)
        );
    }
}
