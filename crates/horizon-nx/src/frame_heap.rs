//! Process-lifetime malloc arena high water, independent of live block counts.

#[derive(Clone, Copy, Debug)]
pub struct HeapPeak {
    pub source: &'static str,
    pub arena_peak_bytes: usize,
    pub heap_limit_bytes: usize,
}

/// Read only outside the recording window. The proven source is the
/// deko3d build with newlib caches and a fixed heap ceiling.
pub fn frame_heap_peak() -> Option<HeapPeak> {
    #[cfg(all(target_os = "horizon", feature = "deko3d", feature = "allocator_cache"))]
    {
        let (start, end, arena, peak) = crate::memory::frame_heap_snapshot();
        validated(start, end, arena, peak)
    }
    #[cfg(not(all(target_os = "horizon", feature = "deko3d", feature = "allocator_cache")))]
    {
        None
    }
}

#[cfg(any(
    test,
    all(target_os = "horizon", feature = "deko3d", feature = "allocator_cache")
))]
fn validated(start: usize, end: usize, arena: usize, peak: usize) -> Option<HeapPeak> {
    let limit = end.checked_sub(start)?;
    (start != 0 && peak != 0 && arena <= peak && peak <= limit).then_some(HeapPeak {
        source: "newlib.__malloc_max_sbrked_mem",
        arena_peak_bytes: peak,
        heap_limit_bytes: limit,
    })
}

#[test]
fn frame_heap_peak_survives_free() {
    #[cfg(not(target_os = "horizon"))]
    assert!(frame_heap_peak().is_none());
    for (arena, peak) in [(100, 100), (180, 180), (110, 180)] {
        let sample = validated(1024, 1280, arena, peak).unwrap();
        assert_eq!(sample.source, "newlib.__malloc_max_sbrked_mem");
        assert_eq!(sample.arena_peak_bytes, peak);
        assert_eq!(sample.heap_limit_bytes, 256);
    }
    assert!(validated(1024, 1280, 110, 100).is_none());
    assert!(validated(1024, 1280, 0, 0).is_none());
    assert!(validated(1024, 1280, 110, 257).is_none());
    assert!(validated(usize::MAX - 10, 5, 1, 16).is_none());
    assert!(validated(0, 1280, 1, 1).is_none());
}
