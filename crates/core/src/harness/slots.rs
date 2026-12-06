const GIB: u64 = 1 << 30;
/// Graphics memory kept free when the game may render on the translation GPU.
pub const SHARED_VRAM_RESERVE: u64 = 2 * GIB;
/// Graphics memory kept free when the game renders on another GPU: headroom
/// for the driver and the server's own buffers only.
pub const SEPARATE_VRAM_RESERVE: u64 = 512 << 20;
const RAM_FLOOR: u64 = 4 * GIB;
const DEFAULT_RAM_PER_SLOT: u64 = 256 << 20;

/// Resource snapshot for an existing model server. Unknown resource levels
/// leave the caller at one request at a time.
#[derive(Clone, Copy, Debug)]
pub struct SlotHardware {
    pub self_host: bool,
    pub on_gpu: bool,
    pub available_vram_bytes: Option<u64>,
    pub total_ram_bytes: Option<u64>,
    pub available_ram_bytes: Option<u64>,
    /// Mid-run signal that concurrent requests have raised latency.
    pub latency_rising: bool,
    /// Graphics memory left free beyond the model and its slots.
    pub vram_reserve_bytes: u64,
}

impl SlotHardware {
    pub(crate) fn known_free_ram(&self) -> Option<u64> {
        self.available_ram_bytes
            .zip(self.total_ram_bytes)
            .map(|(free, _)| free)
    }

    pub(crate) fn below_vram_reserve(&self) -> bool {
        self.available_vram_bytes
            .is_some_and(|free| free < self.vram_reserve_bytes)
    }
}

/// Footprint of one additional slot and slot counts with a measured speedup
/// and no additional failures for this model.
pub struct ModelSlots<'a> {
    pub kv_bytes_per_slot: u64,
    pub host_ram_bytes_per_slot: Option<u64>,
    pub proven_counts: &'a [usize],
}

impl ModelSlots<'_> {
    pub(crate) fn ram_reserve(&self, slots: usize) -> u64 {
        let per_slot = self
            .host_ram_bytes_per_slot
            .filter(|cost| *cost > 0)
            .unwrap_or(DEFAULT_RAM_PER_SLOT);
        RAM_FLOOR.saturating_add(per_slot.saturating_mul(slots.saturating_sub(1) as u64))
    }

    pub(crate) fn vram_slots(&self, hardware: &SlotHardware) -> usize {
        if !hardware.self_host || !hardware.on_gpu || hardware.latency_rising {
            return 1;
        }
        let additional = hardware
            .available_vram_bytes
            .and_then(|vram| vram.checked_sub(hardware.vram_reserve_bytes))
            .and_then(|spare| spare.checked_div(self.kv_bytes_per_slot))
            .unwrap_or(0);
        self.largest_proven(|count| (count - 1) as u64 <= additional)
    }

    fn largest_proven(&self, fits: impl Fn(usize) -> bool) -> usize {
        self.proven_counts
            .iter()
            .copied()
            .filter(|count| *count > 1 && fits(*count))
            .max()
            .unwrap_or(1)
    }
}

pub fn parallel_slots(hardware: &SlotHardware, model: &ModelSlots<'_>) -> usize {
    let Some(free) = hardware.known_free_ram() else {
        return 1;
    };
    let vram_slots = model.vram_slots(hardware);
    model.largest_proven(|count| count <= vram_slots && free >= model.ram_reserve(count))
}

/// Require sustained pressure before restarting a healthy server. A recovered
/// or unavailable sample clears the pending signal.
#[derive(Default)]
pub(crate) struct RamPressure {
    was_low: bool,
}

impl RamPressure {
    pub(crate) fn observe(&mut self, free: Option<u64>, reserve: u64) -> Option<u64> {
        let low = free.filter(|free| *free < reserve);
        let was_low = std::mem::replace(&mut self.was_low, low.is_some());
        low.filter(|_| was_low)
    }
}

#[derive(Default)]
struct WindowTotals {
    rows: f64,
    output_chars: f64,
    failures: f64,
    elapsed: f64,
    request_seconds: f64,
}

/// Compare consecutive groups at the same load to avoid reacting to one short
/// batch or to a cache dependency that temporarily leaves slots idle.
pub(crate) struct DispatchWidth {
    current: usize,
    allowed: Vec<usize>,
    previous: Option<(f64, f64, f64)>,
    samples: usize,
    totals: WindowTotals,
    settle: usize,
    slow_windows: usize,
    check_latency: bool,
    adaptive_throughput: bool,
}

pub(crate) struct DispatchSample {
    pub width: usize,
    pub rows: usize,
    pub output_chars: usize,
    pub failures: usize,
    pub elapsed: f64,
    pub request_seconds: f64,
    pub pressure: bool,
}

impl DispatchWidth {
    pub(crate) fn new(allowed: Vec<usize>, check_latency: bool) -> Self {
        Self {
            current: 0,
            allowed,
            previous: None,
            samples: 0,
            totals: WindowTotals::default(),
            settle: 0,
            slow_windows: 0,
            check_latency,
            adaptive_throughput: true,
        }
    }

    /// Self Host starts at its hardware-sized slot count and only steps down on
    /// real signals (errors, memory pressure, or the managed slot limit
    /// dropping), not when lines get longer.
    pub(crate) fn managed(allowed: Vec<usize>) -> Self {
        let mut controller = Self {
            current: 0,
            allowed,
            previous: None,
            samples: 0,
            totals: WindowTotals::default(),
            settle: 0,
            slow_windows: 0,
            check_latency: false,
            adaptive_throughput: false,
        };
        controller.start_wide();
        controller
    }

    pub(crate) fn width(&self) -> usize {
        self.allowed[self.current]
    }

    pub(crate) fn max_width(&self) -> usize {
        self.allowed.iter().copied().max().unwrap_or(1)
    }

    /// Start at the widest allowed width: a short run (an Auto fix batch)
    /// ends before a ramp from one would reach the server's slots.
    pub(crate) fn start_wide(&mut self) {
        self.current = self.allowed.len().saturating_sub(1);
    }

    #[cfg(debug_assertions)]
    pub(crate) fn start_at(&mut self, width: usize) {
        if let Some(index) = self.allowed.iter().position(|allowed| *allowed == width) {
            self.current = index;
        }
    }

    pub(crate) fn back_off(&mut self) {
        let half = self.width().div_ceil(2);
        while self.width() > half {
            self.current -= 1;
        }
        self.previous = None;
        self.samples = 0;
        self.totals = WindowTotals::default();
        self.settle = 4;
        self.slow_windows = 0;
    }

    pub(crate) fn observe(&mut self, sample: DispatchSample) {
        if sample.pressure {
            self.back_off();
            return;
        }
        if sample.width != self.width() || self.allowed.len() == 1 {
            return;
        }
        self.samples += 1;
        self.totals.rows += sample.rows as f64;
        self.totals.output_chars += sample.output_chars as f64;
        self.totals.failures += sample.failures as f64;
        self.totals.elapsed += sample.elapsed;
        self.totals.request_seconds += sample.request_seconds;
        if self.samples < 3 {
            return;
        }
        let totals = std::mem::take(&mut self.totals);
        self.samples = 0;
        let measured = (
            totals.output_chars / totals.elapsed.max(f64::EPSILON),
            totals.request_seconds / totals.rows.max(1.0),
            totals.failures / totals.rows.max(1.0),
        );
        if !self.adaptive_throughput {
            let baseline_failures = self.previous.map_or(0.0, |(_, _, failures)| failures);
            if measured.2 > baseline_failures + 0.02 {
                self.current = self.current.saturating_sub(1);
                self.previous = None;
                self.settle = 2;
                self.slow_windows = 0;
                return;
            }
            if self.settle > 0 {
                self.settle -= 1;
            } else if self.current + 1 < self.allowed.len() {
                self.current += 1;
                self.previous = Some(measured);
            }
            return;
        }
        if let Some((throughput, latency, failures)) = self.previous {
            let latency_rising = self.check_latency && measured.1 > latency * 1.5;
            let error_rate_rising = measured.2 > failures + 0.02;
            let noticeably_slower = measured.0 < throughput * 0.95;
            self.slow_windows = if noticeably_slower {
                self.slow_windows + 1
            } else {
                0
            };
            if latency_rising || error_rate_rising || self.slow_windows >= 2 {
                self.current = self.current.saturating_sub(1);
                self.previous = None;
                self.settle = 2;
                self.slow_windows = 0;
                return;
            }
            // Hold near a plateau and require a second measurement for a
            // throughput-only retreat. Recovery can make one window expensive.
            if measured.0 < throughput * 1.05 {
                return;
            }
        }
        if self.settle > 0 {
            self.settle -= 1;
        } else if self.current + 1 < self.allowed.len() {
            self.current += 1;
            self.previous = Some(measured);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_desktop_still_admits_four_proven_cuda_slots() {
        let hardware = SlotHardware {
            self_host: true,
            on_gpu: true,
            available_vram_bytes: Some(3 * GIB),
            total_ram_bytes: Some(91 * GIB),
            available_ram_bytes: Some(9 * GIB),
            latency_rising: false,
            vram_reserve_bytes: SHARED_VRAM_RESERVE,
        };
        let model = ModelSlots {
            kv_bytes_per_slot: 192 << 20,
            host_ram_bytes_per_slot: Some(108 << 20),
            proven_counts: &[1, 2, 4],
        };
        assert_eq!(parallel_slots(&hardware, &model), 4);
    }

    #[test]
    fn laptop_uses_absolute_reserve_and_picks_proven_counts() {
        let mut hardware = SlotHardware {
            self_host: true,
            on_gpu: true,
            available_vram_bytes: Some(3 * GIB),
            total_ram_bytes: Some(16 * GIB),
            available_ram_bytes: Some(6 * GIB),
            latency_rising: false,
            vram_reserve_bytes: SHARED_VRAM_RESERVE,
        };
        let mut model = ModelSlots {
            kv_bytes_per_slot: 192 << 20,
            host_ram_bytes_per_slot: None,
            proven_counts: &[1, 2, 4],
        };
        assert_eq!(parallel_slots(&hardware, &model), 4);
        hardware.available_ram_bytes = Some(RAM_FLOOR + 3 * DEFAULT_RAM_PER_SLOT);
        assert_eq!(parallel_slots(&hardware, &model), 4);
        hardware.available_ram_bytes = hardware.available_ram_bytes.map(|free| free - 1);
        assert_eq!(parallel_slots(&hardware, &model), 2);
        hardware.available_ram_bytes = Some(RAM_FLOOR + DEFAULT_RAM_PER_SLOT - 1);
        assert_eq!(parallel_slots(&hardware, &model), 1);

        hardware.available_ram_bytes = Some(RAM_FLOOR + 3 * (108 << 20));
        assert_eq!(parallel_slots(&hardware, &model), 2);
        model.host_ram_bytes_per_slot = Some(108 << 20);
        assert_eq!(parallel_slots(&hardware, &model), 4);

        hardware.available_ram_bytes = None;
        assert_eq!(parallel_slots(&hardware, &model), 1);
    }

    /// An 8 GB laptop GPU with the 9B model loaded on one slot has about
    /// 2.5 GB free. With the game on the iGPU the extra slots fit; with the
    /// game on the same GPU the game's reserve keeps one slot.
    #[test]
    fn a_game_on_another_gpu_leaves_the_translation_gpu_to_the_slots() {
        let mut hardware = SlotHardware {
            self_host: true,
            on_gpu: true,
            available_vram_bytes: Some(2559 << 20),
            total_ram_bytes: Some(23 * GIB),
            available_ram_bytes: Some(16 * GIB),
            latency_rising: false,
            vram_reserve_bytes: SEPARATE_VRAM_RESERVE,
        };
        let model = ModelSlots {
            kv_bytes_per_slot: 192 << 20,
            host_ram_bytes_per_slot: Some(109 << 20),
            proven_counts: &[1, 4],
        };
        assert_eq!(parallel_slots(&hardware, &model), 4);
        // Four slots leave about 2 GB free: no pressure release follows.
        hardware.available_vram_bytes = Some((2559 - 3 * 192) << 20);
        assert!(!hardware.below_vram_reserve());
        hardware.available_vram_bytes = Some(2559 << 20);
        hardware.vram_reserve_bytes = SHARED_VRAM_RESERVE;
        assert_eq!(parallel_slots(&hardware, &model), 1);
    }

    #[test]
    fn a_short_run_starts_at_the_widest_width() {
        let mut dispatch = DispatchWidth::new(vec![1, 4], false);
        assert_eq!(dispatch.width(), 1);
        dispatch.start_wide();
        assert_eq!(dispatch.width(), 4);
    }

    #[test]
    fn follows_live_resource_margins_and_model_evidence() {
        let mut hardware = SlotHardware {
            self_host: true,
            on_gpu: true,
            available_vram_bytes: Some(5 * GIB),
            available_ram_bytes: Some(8 * GIB),
            total_ram_bytes: Some(32 * GIB),
            latency_rising: false,
            vram_reserve_bytes: SHARED_VRAM_RESERVE,
        };
        let model = ModelSlots {
            kv_bytes_per_slot: GIB,
            host_ram_bytes_per_slot: None,
            proven_counts: &[2, 4],
        };
        assert_eq!(parallel_slots(&hardware, &model), 4);
        hardware.available_vram_bytes = Some(5 * GIB - 1);
        assert_eq!(parallel_slots(&hardware, &model), 2);
        hardware.latency_rising = true;
        assert_eq!(parallel_slots(&hardware, &model), 1);
        hardware.latency_rising = false;
        hardware.on_gpu = false;
        assert_eq!(parallel_slots(&hardware, &model), 1);
        hardware.on_gpu = true;
        hardware.self_host = false;
        assert_eq!(parallel_slots(&hardware, &model), 1);
    }

    #[test]
    fn ram_pressure_requires_two_consecutive_low_readings_at_the_current_width() {
        let model = ModelSlots {
            kv_bytes_per_slot: 192 << 20,
            host_ram_bytes_per_slot: Some(108 << 20),
            proven_counts: &[1, 2, 4],
        };
        let mut pressure = RamPressure::default();
        let reserve = model.ram_reserve(4);
        let low = Some(reserve - 1);
        assert_eq!(pressure.observe(low, reserve), None);
        assert_eq!(pressure.observe(Some(reserve), reserve), None);
        assert_eq!(pressure.observe(low, reserve), None);
        assert_eq!(pressure.observe(None, reserve), None);
        assert_eq!(pressure.observe(low, reserve), None);
        assert_eq!(pressure.observe(low, reserve), low);
        assert_eq!(pressure.observe(low, model.ram_reserve(2)), None);
    }

    #[test]
    fn one_slower_window_keeps_width_but_a_sustained_drop_backs_off() {
        let mut dispatch = DispatchWidth::new(vec![1, 2, 4, 5], true);
        dispatch.current = 2;
        let window = |dispatch: &mut DispatchWidth, width, lines_per_minute| {
            for _ in 0..3 {
                dispatch.observe(DispatchSample {
                    width,
                    rows: 30,
                    output_chars: 30 * 20,
                    failures: 0,
                    elapsed: 1800.0 / lines_per_minute,
                    request_seconds: 15.0,
                    pressure: false,
                });
            }
        };
        window(&mut dispatch, 4, 346.0);
        assert_eq!(dispatch.width(), 5);
        window(&mut dispatch, 5, 323.0);
        assert_eq!(dispatch.width(), 5);
        window(&mut dispatch, 5, 323.0);
        assert_eq!(dispatch.width(), 4);
    }

    #[test]
    fn width_rises_with_throughput_and_drops_with_pressure_or_latency() {
        let mut dispatch = DispatchWidth::new(vec![1, 2, 4], true);
        let sample = |width, elapsed, request_seconds, pressure| DispatchSample {
            width,
            rows: width * 10,
            output_chars: width * 10 * 20,
            failures: 0,
            elapsed,
            request_seconds,
            pressure,
        };
        for _ in 0..3 {
            dispatch.observe(sample(1, 1.0, 1.0, false));
        }
        assert_eq!(dispatch.width(), 2);
        for _ in 0..3 {
            dispatch.observe(sample(2, 1.1, 2.2, false));
        }
        assert_eq!(dispatch.width(), 4);
        for _ in 0..3 {
            dispatch.observe(sample(4, 1.8, 7.2, false));
        }
        assert_eq!(dispatch.width(), 2);
        dispatch.observe(sample(2, 0.5, 0.5, true));
        assert_eq!(dispatch.width(), 1);
    }

    #[test]
    fn self_host_starts_wide_holds_across_longer_text_and_steps_down_on_errors_or_pressure() {
        let mut dispatch = DispatchWidth::managed(vec![1, 2, 4, 8]);
        assert_eq!(
            dispatch.width(),
            8,
            "Self Host must start at its sized slot count"
        );
        // 12 short-line samples (fast lines/sec).
        for _ in 0..12 {
            dispatch.observe(DispatchSample {
                width: 8,
                rows: 8,
                output_chars: 80,
                failures: 0,
                elapsed: 0.2,
                request_seconds: 1.6,
                pressure: false,
            });
            assert_eq!(dispatch.width(), 8);
        }
        // 24 long-line samples (10x slower in lines/sec, 0 errors, 0 pressure).
        for _ in 0..24 {
            dispatch.observe(DispatchSample {
                width: 8,
                rows: 8,
                output_chars: 800,
                failures: 0,
                elapsed: 2.0,
                request_seconds: 16.0,
                pressure: false,
            });
            assert_eq!(
                dispatch.width(),
                8,
                "longer lines with no errors or pressure must not shrink Self Host width"
            );
        }
        // An error spike steps Self Host down.
        for _ in 0..3 {
            dispatch.observe(DispatchSample {
                width: 8,
                rows: 8,
                output_chars: 400,
                failures: 2,
                elapsed: 1.0,
                request_seconds: 8.0,
                pressure: false,
            });
        }
        assert_eq!(dispatch.width(), 4);
        // A pressure signal backs off immediately.
        dispatch.observe(DispatchSample {
            width: 4,
            rows: 4,
            output_chars: 200,
            failures: 0,
            elapsed: 0.5,
            request_seconds: 2.0,
            pressure: true,
        });
        assert_eq!(dispatch.width(), 2);
    }

    #[test]
    fn external_width_measures_output_chars_per_second_not_lines() {
        let mut dispatch = DispatchWidth::new(vec![1, 2, 4], false);
        // Width 1: 10 short lines (100 chars) in 1.0s => 100 chars/s, 10 lines/s.
        for _ in 0..3 {
            dispatch.observe(DispatchSample {
                width: 1,
                rows: 10,
                output_chars: 100,
                failures: 0,
                elapsed: 1.0,
                request_seconds: 1.0,
                pressure: false,
            });
        }
        assert_eq!(dispatch.width(), 2);
        // Width 2: 2 long lines (200 chars) in 1.0s => 200 chars/s (2x faster),
        // even though lines/s dropped from 10 to 2.
        for _ in 0..3 {
            dispatch.observe(DispatchSample {
                width: 2,
                rows: 2,
                output_chars: 200,
                failures: 0,
                elapsed: 1.0,
                request_seconds: 2.0,
                pressure: false,
            });
        }
        assert_eq!(
            dispatch.width(),
            4,
            "external probing must follow output chars/sec, not lines/sec"
        );
    }
}
