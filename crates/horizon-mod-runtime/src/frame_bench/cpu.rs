use super::Boundary;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    ThreadTicks,
    Deprecated,
    Unavailable,
}
#[derive(Clone, Copy, Debug)]
pub struct CpuConfig {
    pub thread_id: u64,
    pub source: Source,
    pub freq_hz: u64,
    pub epsilon_us: u64,
}
#[derive(Clone, Copy, Debug)]
pub enum Sample {
    Disabled,
    Unavailable,
    ReadError,
    ThreadChanged,
    Reading {
        thread_id: u64,
        source: Source,
        ticks: u64,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuStatus {
    Disabled,
    Unavailable,
    ReadError,
    ThreadChanged,
    SourceChanged,
    Rollback,
    ZeroFrequency,
    Overflow,
    Ok,
    ClampedJitter,
    OutOfRange,
}
#[derive(Clone, Copy, Debug)]
pub struct CpuDelta {
    pub status: CpuStatus,
    pub thread_cpu_us: Option<u64>,
    pub delta_ticks: Option<u64>,
}

impl CpuDelta {
    pub(super) fn missing(status: CpuStatus) -> Self {
        Self {
            status,
            thread_cpu_us: None,
            delta_ticks: None,
        }
    }
}

fn ticks(config: CpuConfig, sample: Sample) -> Result<u64, CpuStatus> {
    match sample {
        Sample::Disabled => Err(CpuStatus::Disabled),
        Sample::Unavailable => Err(CpuStatus::SourceChanged),
        Sample::ReadError => Err(CpuStatus::ReadError),
        Sample::ThreadChanged => Err(CpuStatus::ThreadChanged),
        Sample::Reading { thread_id, .. } if thread_id != config.thread_id => {
            Err(CpuStatus::ThreadChanged)
        }
        Sample::Reading { source, .. } if source != config.source => Err(CpuStatus::SourceChanged),
        Sample::Reading { ticks, .. } => Ok(ticks),
    }
}

/// Convert the difference, never the absolute counter (which may be near u64::MAX).
pub fn pair(config: CpuConfig, a: Boundary, b: Boundary) -> CpuDelta {
    if config.source == Source::Unavailable {
        return CpuDelta::missing(CpuStatus::Unavailable);
    }
    let (start, end) = match (ticks(config, a.cpu), ticks(config, b.cpu)) {
        (Ok(x), Ok(y)) => (x, y),
        (Err(status), _) | (_, Err(status)) => return CpuDelta::missing(status),
    };
    let (Some(delta), Some(wall)) = (end.checked_sub(start), b.at_us.checked_sub(a.at_us)) else {
        return CpuDelta::missing(CpuStatus::Rollback);
    };
    let Some(us) = (u128::from(delta) * 1_000_000).checked_div(u128::from(config.freq_hz)) else {
        return CpuDelta::missing(CpuStatus::ZeroFrequency);
    };
    let Ok(raw) = u64::try_from(us) else {
        return CpuDelta {
            delta_ticks: Some(delta),
            ..CpuDelta::missing(CpuStatus::Overflow)
        };
    };
    let (status, thread_cpu_us) = if raw <= wall {
        (CpuStatus::Ok, Some(raw))
    } else if raw - wall <= config.epsilon_us {
        (CpuStatus::ClampedJitter, Some(wall))
    } else {
        (CpuStatus::OutOfRange, None)
    };
    CpuDelta {
        status,
        thread_cpu_us,
        delta_ticks: (raw > wall).then_some(delta),
    }
}
