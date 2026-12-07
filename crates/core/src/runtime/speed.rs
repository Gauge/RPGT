//! Local speed estimation, rolling measurement history, and model ranking.
//!
//! Owns `History`, `Resources`, `Speed`, `ModelRow`, `record_translation`,
//! `ranked_models`, and `best_for_pair`, persisting `<app dir>/model-speeds.json`.
//! Docs: `docs/model-catalogue.md`, `docs/local-hosting.md`.

use super::catalogue::MeasuredConcurrency;
use super::{
    catalogue_models, prompt_profile, Backend, CatalogueEntry, Device, DeviceKind, Fit, Gpu,
    Hardware, HardwareMatch, LanguagePair, PairEvidence,
};
use crate::harness::{parallel_slots, ModelSlots, SlotHardware};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;
const RTX_5080_GB_PER_SECOND: f64 = 960.0;
const HISTORY_FILE: &str = "model-speeds.json";
const HISTORY_VERSION: u32 = 1;
const MIN_SAMPLE_LINES: usize = 50;
const MIN_SAMPLE_SECONDS: f64 = 10.0;
const MAX_SAMPLE_WEIGHT: f64 = 2000.0;
const HALF_LIFE_SECONDS: f64 = 30.0 * 24.0 * 60.0 * 60.0;
const MIN_CORRECTION: f64 = 0.5;
const MAX_CORRECTION: f64 = 2.0;
pub const LOW_VRAM_WARNING: &str =
    "Low free GPU memory. Close GPU-heavy apps. The model may run slowly or fail to start.";

/// GPU baseline at the shipped profile's measured slot count. The one-slot
/// footprint includes weights, KV cache, and runtime overhead.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    pub gpu_lines_per_minute: f64,
    #[serde(default)]
    pub gpu_bandwidth_gb_per_second: Option<f64>,
    pub gpu_slots: usize,
    pub vram_mib_per_slot: u64,
    pub model_bytes: u64,
    /// Device allocations can be smaller than the GGUF when weights stay in host memory.
    pub one_slot_vram_mib: u64,
    #[serde(default)]
    pub gpu_one_slot_lines_per_minute: Option<f64>,
    #[serde(default)]
    pub cpu: Option<CpuReference>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CpuReference {
    pub lines_per_minute: f64,
    pub threads: usize,
    pub memory_channels: usize,
}

impl Reference {
    pub(super) fn validate(
        &self,
        pinned_bytes: u64,
        concurrency: Option<&MeasuredConcurrency>,
    ) -> Result<()> {
        let valid_rate = |rate: f64| rate.is_finite() && rate > 0.0;
        ensure!(
            valid_rate(self.gpu_lines_per_minute)
                && self.gpu_bandwidth_gb_per_second.is_none_or(valid_rate)
                && self.model_bytes == pinned_bytes
                && (1..=16 * 1024).contains(&self.one_slot_vram_mib)
                && self.vram_mib_per_slot <= self.one_slot_vram_mib
                && self.gpu_one_slot_lines_per_minute.is_none_or(valid_rate)
                && (self.gpu_slots == 1
                    || concurrency.is_some_and(|profile| {
                        self.vram_mib_per_slot == profile.kv_mib_per_slot
                            && profile.cuda_slots.contains(&self.gpu_slots)
                    }))
                && self.cpu.as_ref().is_none_or(|cpu| {
                    valid_rate(cpu.lines_per_minute) && cpu.threads > 0 && cpu.memory_channels > 0
                }),
            "reference timings or memory do not match the model pin and prompt profile"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
struct Identity {
    model: String,
    sha256: String,
    backend: String,
    processor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    device_id: Option<String>,
}

impl Identity {
    fn for_model(entry: &CatalogueEntry, hardware: &Hardware, device: &Device) -> Self {
        let processor = device.gpu_index.map_or_else(
            || hardware.cpu_model.as_deref().unwrap_or("CPU"),
            |index| hardware.gpus[index].name.as_str(),
        );
        let device_id = device
            .gpu_index
            .and_then(|index| hardware.gpus[index].identity());
        Self::new(entry, device.backend.to_string(), processor, device_id)
    }

    fn new(
        entry: &CatalogueEntry,
        backend: String,
        processor: &str,
        device_id: Option<String>,
    ) -> Self {
        Self {
            model: entry.id.clone(),
            sha256: entry.download.sha256.clone(),
            backend,
            processor: processor.to_owned(),
            device_id,
        }
    }

    fn same_device(&self, other: &Self) -> bool {
        self.backend == other.backend
            && match (&self.device_id, &other.device_id) {
                (Some(left), Some(right)) => left == right,
                (None, None) => self.processor == other.processor,
                _ => false,
            }
    }

    fn same_model(&self, other: &Self) -> bool {
        self.same_model_file(other) && self.same_device(other)
    }

    fn same_model_file(&self, other: &Self) -> bool {
        self.model == other.model && self.sha256 == other.sha256
    }

    fn matches_legacy_device(&self, other: &Self) -> bool {
        self.device_id.is_none()
            && self.backend == other.backend
            && self.processor == other.processor
    }

    fn can_use_legacy(&self, hardware: &Hardware) -> bool {
        // Existing CPU rows use the processor name. Old GPU rows can only be
        // assigned when that name identifies one of the detected boards.
        self.backend == "CPU"
            || hardware
                .gpus
                .iter()
                .filter(|gpu| gpu.name == self.processor)
                .take(2)
                .count()
                == 1
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct Measurement {
    identity: Identity,
    lines_per_minute: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    calibration: Option<Calibration>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
struct Calibration {
    ratio: f64,
    weight: f64,
    updated_at: i64,
}

impl Calibration {
    fn weight_at(self, now: i64) -> f64 {
        let age = now.saturating_sub(self.updated_at).max(0) as f64;
        self.weight * (-age / HALF_LIFE_SECONDS).exp2()
    }

    fn combine(self, sample: Self) -> Self {
        let previous = self
            .weight_at(sample.updated_at)
            .min(MAX_SAMPLE_WEIGHT - sample.weight);
        let weight = previous + sample.weight;
        Self {
            ratio: (self.ratio * previous + sample.ratio * sample.weight) / weight,
            weight,
            updated_at: sample.updated_at,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct History {
    version: u32,
    measurements: Vec<Measurement>,
}

impl Default for History {
    fn default() -> Self {
        Self {
            version: HISTORY_VERSION,
            measurements: Vec::new(),
        }
    }
}

impl History {
    pub fn load(home: &Path) -> Result<Self> {
        let path = home.join(HISTORY_FILE);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default())
            }
            Err(error) => {
                return Err(error).with_context(|| format!("could not read {}", path.display()))
            }
        };
        let history: Self = serde_json::from_slice(&bytes)
            .with_context(|| format!("could not read {}", path.display()))?;
        ensure!(
            history.version == HISTORY_VERSION,
            "unsupported speed history version {}",
            history.version
        );
        ensure!(
            history.measurements.iter().all(|row| {
                row.lines_per_minute.is_finite()
                    && row.lines_per_minute > 0.0
                    && row.calibration.is_none_or(|sample| {
                        (MIN_CORRECTION..=MAX_CORRECTION).contains(&sample.ratio)
                            && sample.weight > 0.0
                            && sample.weight <= MAX_SAMPLE_WEIGHT
                    })
            }),
            "invalid speed measurement in {}",
            path.display()
        );
        Ok(history)
    }

    fn model_index(&self, id: &Identity, allow_legacy: bool) -> Option<usize> {
        // A device-specific measurement takes priority if an earlier build
        // already added one alongside the name-only row.
        let exact = id.device_id.as_ref().and_then(|_| {
            self.measurements
                .iter()
                .position(|row| row.identity.same_model(id))
        });
        exact.or_else(|| {
            if !allow_legacy {
                return None;
            }
            self.measurements.iter().position(|row| {
                row.identity.same_model_file(id) && row.identity.matches_legacy_device(id)
            })
        })
    }

    fn measured(&self, id: &Identity, allow_legacy: bool) -> Option<f64> {
        self.model_index(id, allow_legacy)
            .map(|index| self.measurements[index].lines_per_minute)
    }

    fn correction(
        &self,
        id: &Identity,
        allow_legacy: bool,
        entries: &[&CatalogueEntry],
        now: i64,
    ) -> Option<f64> {
        let mut total = 0.0;
        let mut weight = 0.0;
        for row in &self.measurements {
            let matches = if row.identity.device_id.is_some() {
                row.identity.same_device(id)
            } else {
                allow_legacy && row.identity.matches_legacy_device(id)
            };
            if !matches {
                continue;
            }
            if let Some(sample) = row.calibration.filter(|_| {
                entries.iter().any(|entry| {
                    !entry.fixture
                        && entry.id == row.identity.model
                        && entry.download.sha256 == row.identity.sha256
                })
            }) {
                let sample_weight = sample.weight_at(now);
                total += sample.ratio * sample_weight;
                weight += sample_weight;
            }
        }
        (weight > 0.0).then(|| (total / weight).clamp(MIN_CORRECTION, MAX_CORRECTION))
    }

    fn record(
        home: &Path,
        hardware: &Hardware,
        identity: Identity,
        rate: f64,
        calibration: Option<Calibration>,
    ) -> Result<()> {
        ensure!(rate.is_finite() && rate > 0.0, "invalid measured line rate");
        fs::create_dir_all(home)?;
        let _lock = crate::config::lock_file(&home.join("model-speeds.json.lock"))?;
        let mut history = Self::load(home)?;
        if let Some(index) = history.model_index(&identity, identity.can_use_legacy(hardware)) {
            let row = &mut history.measurements[index];
            if row.identity.device_id.is_none() {
                row.identity.device_id = identity.device_id;
            }
            let previous = row.lines_per_minute;
            // Update by at most 12.5% down or 25% up even if a run is unusually
            // small, slow, or affected by unusual recovery.
            row.lines_per_minute =
                0.75 * previous + 0.25 * rate.clamp(0.5 * previous, 2.0 * previous);
            if let Some(sample) = calibration {
                row.calibration = Some(row.calibration.map_or(sample, |old| old.combine(sample)));
            }
        } else {
            history.measurements.push(Measurement {
                identity,
                lines_per_minute: rate,
                calibration,
            });
        }
        crate::config::atomic_write(
            &home.join(HISTORY_FILE),
            &serde_json::to_vec_pretty(&history)?,
        )
    }
}

pub(crate) fn record_translation(
    home: &Path,
    entry: &CatalogueEntry,
    hardware: &Hardware,
    device: &crate::activity::TranslatorDevice,
    evidence: Option<&PairEvidence>,
    summary: &crate::pipeline::TranslationSummary,
) -> Result<()> {
    let accepted = summary
        .lines
        .saturating_sub(summary.failed)
        .saturating_sub(summary.refused);
    if accepted == 0 || entry.fixture {
        return Ok(());
    }
    let seconds = summary.seconds
        - summary.scan_seconds
        - summary.connect_seconds
        - summary.preflight_seconds;
    if !seconds.is_finite() || seconds <= 0.0 {
        return Ok(());
    }
    let id = match device {
        crate::activity::TranslatorDevice::Cpu => {
            Identity::for_model(entry, hardware, &hardware.select(true))
        }
        crate::activity::TranslatorDevice::Gpu { name, backend, id } => {
            Identity::new(entry, backend.clone(), name, id.clone())
        }
    };
    let rate = 60.0 * summary.lines as f64 / seconds;
    let calibration = (accepted >= MIN_SAMPLE_LINES && seconds >= MIN_SAMPLE_SECONDS)
        .then(|| {
            let cpu = matches!(device, crate::activity::TranslatorDevice::Cpu);
            let (_, placement, _) = entry.placement(hardware, cpu);
            let resources = Resources::baseline(hardware);
            if !id.same_model(&Identity::for_model(entry, hardware, &placement)) {
                return None;
            }
            let baseline = estimate(entry, evidence, hardware, &placement, &resources)?;
            let ratio = rate / baseline.lines_per_minute;
            // The timing summary has no thermal counters. Treat severe CPU
            // slowdowns or a reduced CPU allocation as unreliable for calibration.
            if cpu
                && (ratio < MIN_CORRECTION
                    || std::thread::available_parallelism()
                        .is_ok_and(|cores| cores.get() < resources.cpu_cores))
            {
                return None;
            }
            Some(Calibration {
                ratio: ratio.clamp(MIN_CORRECTION, MAX_CORRECTION),
                weight: (accepted as f64).min(MAX_SAMPLE_WEIGHT),
                updated_at: chrono::Utc::now().timestamp(),
            })
        })
        .flatten();
    History::record(home, hardware, id, rate, calibration)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Resources {
    pub free_vram_bytes: Option<u64>,
    pub free_ram_bytes: Option<u64>,
    pub cpu_cores: usize,
}

impl Resources {
    fn baseline(hardware: &Hardware) -> Self {
        Self {
            free_vram_bytes: None,
            free_ram_bytes: hardware.ram_bytes,
            cpu_cores: hardware
                .cpu_cores
                .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, usize::from)),
        }
    }

    pub fn detect(hardware: &Hardware) -> Self {
        let gpu = hardware.select(false).gpu_index.map(|i| &hardware.gpus[i]);
        let free_vram_bytes = gpu.and_then(super::Gpu::available_vram);
        Self {
            free_vram_bytes,
            free_ram_bytes: super::platform::available_ram(),
            ..Self::baseline(hardware)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Speed {
    pub lines_per_minute: f64,
    pub measured: bool,
    pub low_vram: bool,
    description: &'static str,
}

impl Speed {
    pub fn absolute(self) -> String {
        format!(
            "{}{:.0}/min",
            if self.measured { "" } else { "~" },
            self.lines_per_minute.max(1.0)
        )
    }

    pub fn tooltip(self) -> &'static str {
        self.description
    }
}

pub struct ModelRow {
    pub entry: &'static CatalogueEntry,
    pub fit: HardwareMatch,
    pub evidence: Option<&'static PairEvidence>,
    pub speed: Option<Speed>,
    /// Why a pair-specific model cannot translate the selected pair
    /// ("Translates only Japanese → English"). Such a row is listed, last,
    /// with Download and Use disabled.
    pub unsupported: Option<String>,
}

impl ModelRow {
    pub fn quality_score(&self) -> Option<f64> {
        self.evidence.and_then(|evidence| evidence.quality_score)
    }
}

pub fn ranked_models(
    pair: Option<&LanguagePair>,
    hardware: &Hardware,
    cpu_only: bool,
    resources: &Resources,
    history: &History,
) -> Result<Vec<ModelRow>> {
    let entries: Vec<_> = catalogue_models()?.collect();
    let now = chrono::Utc::now().timestamp();
    let mut rows = Vec::new();
    for &entry in &entries {
        // A pair-specific model stays listed for other pairs, disabled.
        let profile = prompt_profile(&entry.prompt_profile)?;
        let unsupported = pair
            .filter(|pair| !pair.supported_by(profile))
            .and_then(|_| profile.only_label());
        let (fit, device, reason) = entry.placement(hardware, cpu_only);
        let evidence = pair.and_then(|pair| entry.evidence_for(pair));
        let speed = if fit == Fit::WontFit {
            None
        } else {
            let estimate = estimate(entry, evidence, hardware, &device, resources);
            let id = Identity::for_model(entry, hardware, &device);
            let allow_legacy = id.can_use_legacy(hardware);
            history
                .measured(&id, allow_legacy)
                .map(|rate| Speed {
                    lines_per_minute: rate,
                    measured: true,
                    low_vram: estimate.is_some_and(|speed| speed.low_vram),
                    description: "Measured on this PC from completed Translate runs with this model, device and backend.",
                })
                .or_else(|| {
                    let mut speed = estimate?;
                    if let Some(correction) = history.correction(&id, allow_legacy, &entries, now) {
                        speed.lines_per_minute *= correction;
                        speed.description = "Estimated from benchmarks and this PC's hardware, adjusted using local Translate runs on the same device and backend.";
                    }
                    Some(speed)
                })
        };
        rows.push(ModelRow {
            entry,
            fit: HardwareMatch { fit, reason },
            evidence,
            speed,
            unsupported,
        });
    }
    rows.sort_by(|left, right| {
        left.unsupported
            .is_some()
            .cmp(&right.unsupported.is_some())
            .then_with(|| (left.fit.fit == Fit::WontFit).cmp(&(right.fit.fit == Fit::WontFit)))
            // Scores are in 0..=100. Use -1 for sorting so even a zero ranks
            // ahead of a model without a composite score.
            .then_with(|| {
                right
                    .quality_score()
                    .unwrap_or(-1.0)
                    .total_cmp(&left.quality_score().unwrap_or(-1.0))
            })
            .then_with(|| {
                let rate = |row: &ModelRow| row.speed.map_or(0.0, |speed| speed.lines_per_minute);
                rate(right).total_cmp(&rate(left))
            })
            .then_with(|| left.entry.id.cmp(&right.entry.id))
    });
    Ok(rows)
}

pub fn best_for_pair(rows: &[ModelRow]) -> Option<&ModelRow> {
    rows.iter().find(|row| {
        row.fit.fit != Fit::WontFit
            && row.evidence.is_some()
            && row.unsupported.is_none()
            && !row.entry.cpu_only_option()
    })
}

fn estimate(
    entry: &CatalogueEntry,
    evidence: Option<&PairEvidence>,
    hardware: &Hardware,
    device: &Device,
    resources: &Resources,
) -> Option<Speed> {
    if entry.cpu_only_option() {
        return entry.benchmarks.first().map(|row| Speed {
            lines_per_minute: 60.0 / row.seconds_per_string,
            measured: false,
            low_vram: false,
            description: "Provisional speed from the four-thread CPU benchmark.",
        });
    }
    let reference = entry.speed.as_ref();
    let profile = prompt_profile(&entry.prompt_profile).ok()?;
    let gpu_rate = reference
        .map(|r| r.gpu_lines_per_minute)
        // Rates measured with the shipped output cap on the reference desktop.
        // Until an optimized per-model reference is supplied, use those rates.
        .or(match entry.id.as_str() {
            "index-translate-9b" => Some(380.0),
            "hunyuan-hy-mt2-1-8b" => Some(443.0),
            "index-translate-2b" => Some(432.0),
            _ => None,
        })
        .or_else(|| {
            evidence
                .or_else(|| entry.pair_evidence.first())
                .map(|row| row.synthetic.lines_per_minute)
        })?;
    if device.backend == Backend::Cpu {
        let legacy_cpu_rate = match entry.id.as_str() {
            // The 144 inbound synthetic lines on the 9950X, eight threads.
            "hunyuan-hy-mt2-1-8b" => Some(26.6),
            "index-translate-2b" => Some(38.1),
            _ => None,
        };
        let measured_cpu = reference.and_then(|r| r.cpu.as_ref());
        let (base, threads, channels) = measured_cpu
            .map_or((legacy_cpu_rate.unwrap_or(gpu_rate / 12.0), 8, 2), |cpu| {
                (cpu.lines_per_minute, cpu.threads, cpu.memory_channels)
            });
        let channel_ratio = cpu_channels(hardware) as f64 / channels as f64;
        let core_ratio = resources.cpu_cores.max(1) as f64 / threads as f64;
        return Some(Speed {
            lines_per_minute: base * core_ratio.powf(0.7).min(1.5) * channel_ratio,
            measured: false,
            low_vram: false,
            description: if measured_cpu.is_some() || legacy_cpu_rate.is_some() {
                "Estimated from a CPU benchmark, available cores and the processor's approximate memory channels."
            } else {
                "Rough CPU estimate from the catalogue GPU run and typical CPU memory bandwidth, adjusted for available cores and estimated memory channels."
            },
        });
    }

    let gpu = &hardware.gpus[device.gpu_index?];
    let one_slot_bytes =
        reference
            .map(|r| r.one_slot_vram_mib * MIB)
            .unwrap_or_else(|| match entry.id.as_str() {
                "index-translate-9b" => 5416 * MIB, // Measured on the reference desktop.
                _ => entry.minimum_vram_bytes.max(entry.download.bytes + GIB / 2),
            });
    let free = resources
        .free_vram_bytes
        .or_else(|| gpu.usable_vram().map(|total| total.saturating_sub(GIB)));
    let spare = free.map(|free| free.saturating_sub(one_slot_bytes));
    let concurrency = profile.concurrency.as_ref();
    let slots = if let Some(concurrency) = concurrency.filter(|_| device.backend == Backend::Cuda) {
        parallel_slots(
            &SlotHardware {
                self_host: true,
                on_gpu: true,
                available_vram_bytes: spare,
                available_ram_bytes: resources.free_ram_bytes,
                total_ram_bytes: hardware.ram_bytes,
                latency_rising: false,
                vram_reserve_bytes: crate::harness::SHARED_VRAM_RESERVE,
            },
            &ModelSlots {
                kv_bytes_per_slot: concurrency.kv_mib_per_slot * MIB,
                host_ram_bytes_per_slot: concurrency.host_ram_bytes_per_slot(),
                proven_counts: &concurrency.cuda_slots,
            },
        )
    } else {
        1
    };
    let reference_slots =
        reference
            .map(|r| r.gpu_slots)
            .unwrap_or(if entry.id == "index-translate-9b" {
                4
            } else {
                1
            });
    let one_slot_rate = reference
        .and_then(|r| r.gpu_one_slot_lines_per_minute)
        // A paired four-slot run saved 16% wall time, so one slot
        // supplies about 84% of four-slot throughput.
        .or_else(|| {
            (entry.id == "index-translate-9b" && reference_slots == 4).then_some(gpu_rate * 0.84)
        })
        .unwrap_or(gpu_rate / (reference_slots as f64).powf(0.20));
    let slot_rate = if reference_slots > 1 {
        let fraction = (slots as f64).ln() / (reference_slots as f64).ln();
        one_slot_rate * (gpu_rate / one_slot_rate).powf(fraction)
    } else {
        gpu_rate * (slots as f64).powf(0.20)
    };

    let low_vram = free.is_some_and(|free| free < one_slot_bytes);
    let memory_factor = if low_vram {
        // A partial offload crosses the CPU memory path, or this setup may
        // fail to start until enough VRAM has been freed.
        0.25
    } else if let Some(spare) = spare {
        // Below the same desktop reserve used by sizing, memory contention
        // also costs throughput. Smoothly approach the full rate at 2 GiB.
        0.72 + 0.28 * (spare as f64 / (2 * GIB) as f64).clamp(0.0, 1.0).powi(6)
    } else {
        1.0
    };
    let reference_bandwidth = reference
        .and_then(|r| r.gpu_bandwidth_gb_per_second)
        .unwrap_or(RTX_5080_GB_PER_SECOND);
    Some(Speed {
        lines_per_minute: slot_rate * gpu_bandwidth(gpu) / reference_bandwidth * memory_factor,
        measured: false,
        low_vram,
        description: if low_vram {
            "Estimated from GPU benchmarks with a penalty for insufficient free GPU memory."
        } else {
            "Estimated from GPU benchmarks, this GPU's memory bandwidth and the slots expected to fit in free memory."
        },
    })
}

fn gpu_bandwidth(gpu: &Gpu) -> f64 {
    let name = gpu.name.to_ascii_lowercase();
    let laptop = name.contains("laptop") || name.contains("mobile");
    let chip = name
        .split_whitespace()
        .find(|part| part.len() == 4 && part.bytes().all(|byte| byte.is_ascii_digit()));
    match (chip, laptop) {
        (Some("5090"), false) => 1792.0,
        (Some("5080"), false) => RTX_5080_GB_PER_SECOND,
        (Some("4090"), false) => 1008.0,
        (Some("4080"), false) if name.contains("super") => 736.0,
        (Some("4080"), false) => 717.0,
        (Some("4070"), false) if name.contains("ti super") => 672.0,
        (Some("4070"), false) => 504.0,
        (Some("3090"), false) => 936.0,
        (Some("3080"), false) => 760.0,
        (Some("3070"), _) => 448.0,
        (Some("3060"), false) => 360.0,
        (Some("7900"), false) if name.contains("xtx") => 960.0,
        (Some("7800"), false) => 624.0,
        _ if gpu.kind == DeviceKind::Integrated => 100.0,
        _ => match gpu.vram_bytes.map(|bytes| bytes / GIB) {
            Some(0..=5) => 180.0,
            Some(6..=9) => 360.0,
            Some(10..=15) => 540.0,
            Some(16..=20) => 720.0,
            Some(21..) => 900.0,
            None => 400.0,
        },
    }
}

fn cpu_channels(hardware: &Hardware) -> usize {
    let name = hardware
        .cpu_model
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    if name.contains("epyc") || name.contains("threadripper pro") {
        8
    } else if name.contains("threadripper") || name.contains("xeon") {
        4
    } else {
        2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quickmt_has_quality_evidence_and_stays_an_optional_pick() {
        let entry = crate::runtime::catalogue_model("quickmt-ja-en-v2").unwrap();
        let pair = crate::runtime::LanguagePair::new("japanese", "english").unwrap();
        let evidence = entry.evidence_for(&pair).unwrap();
        assert_eq!(evidence.quality_score, Some(83.5));
        let rows = [ModelRow {
            entry,
            fit: HardwareMatch {
                fit: Fit::Recommended,
                reason: String::new(),
            },
            evidence: Some(evidence),
            speed: None,
            unsupported: None,
        }];
        assert!(best_for_pair(&rows).is_none());
    }

    #[test]
    fn ranked_models_use_the_reported_quality_for_each_pair() {
        let hardware = Hardware::preview("midrange");
        let rows_for = |pair: &str| {
            ranked_models(
                Some(&LanguagePair::parse(pair).unwrap()),
                &hardware,
                false,
                &preview_resources(5),
                &History::default(),
            )
            .unwrap()
        };
        let japanese_english = rows_for("ja:en");
        let shown: Vec<_> = japanese_english
            .iter()
            .filter_map(|row| {
                let score = row.quality_score()?;
                Some((row.entry.id.as_str(), format!("{score:.1}")))
            })
            .collect();
        let mut expected = vec![
            ("gemma-4-12b", "87.4".into()),
            ("plamo-3-translate-2b", "86.0".into()),
            ("plamo-3-translate-0-8b", "85.9".into()),
            ("index-translate-9b", "85.7".into()),
            ("hunyuan-hy-mt3-1-8b", "83.6".into()),
            ("index-translate-2b", "83.6".into()),
            ("hunyuan-hy-mt2-1-8b", "81.7".into()),
        ];
        let quickmt = japanese_english
            .iter()
            .find(|row| row.entry.cpu_only_option())
            .unwrap();
        let index = if quickmt.fit.fit == Fit::WontFit {
            expected.len()
        } else {
            6
        };
        expected.insert(index, ("quickmt-ja-en-v2", "83.5".into()));
        assert_eq!(shown, expected);
        let japanese_french = rows_for("ja:fr");
        assert_eq!(japanese_french[0].entry.id, "hunyuan-hy-mt3-1-8b");
        for id in ["gemma-4-12b", "qwen3-8-27b"] {
            let row = japanese_french
                .iter()
                .find(|row| row.entry.id == id)
                .unwrap();
            assert!(row.evidence.is_some(), "{id} has older evidence");
            assert_eq!(row.quality_score(), None, "{id}");
        }
        let available: Vec<_> = japanese_french
            .iter()
            .filter(|row| row.unsupported.is_none() && row.fit.fit != Fit::WontFit)
            .collect();
        let (scored, unscored) = available.split_at(
            available
                .iter()
                .take_while(|row| row.quality_score().is_some())
                .count(),
        );
        assert!(!scored.is_empty() && !unscored.is_empty());
        assert!(unscored.iter().all(|row| row.quality_score().is_none()));
        assert!(unscored.windows(2).all(|pair| {
            let rate = |row: &ModelRow| row.speed.map_or(0.0, |speed| speed.lines_per_minute);
            rate(pair[0]) >= rate(pair[1])
        }));
    }

    fn preview_resources(free_vram_gib: u64) -> Resources {
        Resources {
            free_vram_bytes: Some(free_vram_gib * GIB),
            free_ram_bytes: Some(16 * GIB),
            cpu_cores: 8,
        }
    }

    #[test]
    fn plamo_estimates_use_the_measured_laptop_rates() {
        let hardware = Hardware::preview("laptop");
        let rows = ranked_models(
            Some(&LanguagePair::parse("ja:en").unwrap()),
            &hardware,
            false,
            &preview_resources(7),
            &History::default(),
        )
        .unwrap();
        for (id, expected) in [
            ("plamo-3-translate-0-8b", "~1862/min"),
            ("plamo-3-translate-2b", "~441/min"),
        ] {
            let speed = rows
                .iter()
                .find(|row| row.entry.id == id)
                .unwrap()
                .speed
                .unwrap();
            assert_eq!(speed.absolute(), expected);
            assert!(!speed.low_vram);
        }
    }

    #[test]
    fn desktop_reproduces_reference_and_laptop_slows_more_when_vram_is_tight() {
        let desktop = Hardware::preview("desktop");
        let laptop = Hardware::preview("laptop");
        let desktop_resources = preview_resources(15);
        // The 9950X reference had 91 GiB total RAM, with room for its slots.
        let desktop_resources = Resources {
            free_ram_bytes: Some(64 * GIB),
            ..desktop_resources
        };
        let laptop_resources = preview_resources(7);
        let rate = |id, hardware: &Hardware, resources| {
            let model = super::super::catalogue_model(id).unwrap();
            let (_, device, _) = model.placement(hardware, false);
            estimate(model, None, hardware, &device, resources)
                .unwrap()
                .lines_per_minute
        };
        for id in [
            "index-translate-2b",
            "hunyuan-hy-mt2-1-8b",
            "index-translate-9b",
        ] {
            let reference = match id {
                "index-translate-2b" => 432.0,
                "hunyuan-hy-mt2-1-8b" => 443.0,
                _ => 380.0,
            };
            let entry = super::super::catalogue_model(id).unwrap();
            let reference = entry
                .speed
                .as_ref()
                .map_or(reference, |r| r.gpu_lines_per_minute);
            let on_desktop = rate(id, &desktop, &desktop_resources);
            let on_laptop = rate(id, &laptop, &laptop_resources);
            let ratio = on_desktop / on_laptop;
            assert!(
                (on_desktop - reference).abs() < reference * 0.05,
                "{id}: {on_desktop}, reference {reference}"
            );
            let range = if id == "index-translate-9b" {
                3.0..=4.0
            } else {
                2.0..=2.5
            };
            assert!(range.contains(&ratio), "{id}: {ratio:.2}× slower");
        }
    }

    #[test]
    fn free_memory_and_cpu_cores_affect_speed() {
        let hardware = Hardware::preview("desktop");
        let entry = super::super::catalogue_model("index-translate-2b").unwrap();
        let rate = |cpu_only, resources| {
            let (_, device, _) = entry.placement(&hardware, cpu_only);
            estimate(entry, None, &hardware, &device, &resources).unwrap()
        };
        let ample = rate(false, preview_resources(15));
        let constrained = rate(false, preview_resources(1));
        assert!(
            constrained.low_vram && constrained.lines_per_minute < ample.lines_per_minute * 0.30
        );
        let cpu = rate(true, preview_resources(15));
        let fewer_cores = rate(
            true,
            Resources {
                cpu_cores: 4,
                ..preview_resources(15)
            },
        );
        assert!(fewer_cores.lines_per_minute < cpu.lines_per_minute);
    }

    #[test]
    fn catalogue_reference_supplies_gpu_and_cpu_baselines() {
        let mut entry: CatalogueEntry = serde_json::from_value(
            serde_json::from_str::<serde_json::Value>(include_str!(
                "../../../../catalogue/models.json"
            ))
            .unwrap()["models"]
                .as_array()
                .unwrap()
                .iter()
                .find(|model| model["id"] == "index-translate-2b")
                .unwrap()
                .clone(),
        )
        .unwrap();
        // Use a profile with a fixed single GPU slot for this reference test.
        entry.prompt_profile = "fixture-schema".to_owned();
        entry.download.bytes = 1400 * MIB;
        entry.speed = Some(Reference {
            gpu_lines_per_minute: 312.0,
            gpu_bandwidth_gb_per_second: None,
            gpu_slots: 1,
            vram_mib_per_slot: 100,
            model_bytes: entry.download.bytes,
            one_slot_vram_mib: 1200,
            gpu_one_slot_lines_per_minute: None,
            cpu: Some(CpuReference {
                lines_per_minute: 67.0,
                threads: 8,
                memory_channels: 2,
            }),
        });
        let reference = entry.speed.as_ref().unwrap();
        assert!(reference.one_slot_vram_mib * MIB < entry.download.bytes);
        let profile = prompt_profile(&entry.prompt_profile).unwrap();
        assert!(reference
            .validate(entry.download.bytes, profile.concurrency.as_ref())
            .is_ok());
        assert!(reference.validate(entry.download.bytes + 1, None).is_err());

        let desktop = Hardware::preview("desktop");
        let resources = Resources {
            free_ram_bytes: Some(64 * GIB),
            ..preview_resources(15)
        };
        for (cpu_only, expected) in [(false, 312.0), (true, 67.0)] {
            let rate = estimate(
                &entry,
                None,
                &desktop,
                &desktop.select(cpu_only),
                &resources,
            )
            .unwrap()
            .lines_per_minute;
            assert!((rate - expected).abs() < f64::EPSILON);
        }
    }

    fn write_legacy_gpu_measurement(home: &Path, id: &Identity, now: i64) {
        let legacy = serde_json::json!({
            "version": 1,
            "measurements": [{
                "identity": {
                    "model": id.model,
                    "sha256": id.sha256,
                    "backend": id.backend,
                    "processor": id.processor,
                },
                "lines_per_minute": 120.0,
                "calibration": {"ratio": 1.25, "weight": 100.0, "updated_at": now},
            }],
        });
        fs::write(
            home.join(HISTORY_FILE),
            serde_json::to_vec(&legacy).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn unique_legacy_gpu_rate_is_measured_and_upgrades_on_the_next_run() {
        let home = crate::runtime::tests::TestHome::new();
        let hardware = Hardware::preview("desktop");
        let entry = super::super::catalogue_model("index-translate-2b").unwrap();
        let id = Identity::for_model(entry, &hardware, &hardware.select(false));
        let now = chrono::Utc::now().timestamp();
        write_legacy_gpu_measurement(home.path(), &id, now);
        let history = History::load(home.path()).unwrap();
        assert_eq!(history.measurements[0].identity.device_id, None);
        let rows = ranked_models(None, &hardware, false, &preview_resources(15), &history).unwrap();
        let speed = rows
            .iter()
            .find(|row| row.entry.id == entry.id)
            .unwrap()
            .speed
            .unwrap();
        assert!(speed.measured);
        assert_eq!(speed.absolute(), "120/min");
        assert_eq!(
            history.correction(&id, id.can_use_legacy(&hardware), &[entry], now),
            Some(1.25)
        );

        History::record(home.path(), &hardware, id.clone(), 160.0, None).unwrap();
        let history = History::load(home.path()).unwrap();
        assert_eq!(history.measurements.len(), 1);
        let row = &history.measurements[0];
        assert_eq!(row.identity, id);
        assert_eq!(row.lines_per_minute, 130.0);
        assert_eq!(row.calibration.unwrap().ratio, 1.25);
    }

    #[test]
    fn legacy_gpu_history_stays_unused_when_boards_share_a_name() {
        let home = crate::runtime::tests::TestHome::new();
        let mut hardware = Hardware::preview("desktop");
        let entry = super::super::catalogue_model("index-translate-2b").unwrap();
        let first = Identity::for_model(entry, &hardware, &hardware.select(false));
        let mut other = hardware.gpus[0].clone();
        other.pci_bus = Some("0000:03:00.0".into());
        other.cuda_uuid = Some("GPU-second".into());
        hardware.gpu_preference = other.identity();
        hardware.gpus.push(other);
        let second = Identity::for_model(entry, &hardware, &hardware.select(false));
        let now = chrono::Utc::now().timestamp();
        write_legacy_gpu_measurement(home.path(), &first, now);

        let history = History::load(home.path()).unwrap();
        for id in [&first, &second] {
            let allow_legacy = id.can_use_legacy(&hardware);
            assert_eq!(history.measured(id, allow_legacy), None);
            assert_eq!(history.correction(id, allow_legacy, &[entry], now), None);
        }
        History::record(home.path(), &hardware, first.clone(), 200.0, None).unwrap();
        History::record(home.path(), &hardware, second.clone(), 300.0, None).unwrap();
        let history = History::load(home.path()).unwrap();
        assert_eq!(history.measurements.len(), 3);
        assert_eq!(history.measurements[0].identity.device_id, None);
        assert_eq!(history.measurements[0].lines_per_minute, 120.0);
        assert_eq!(
            history.measured(&first, first.can_use_legacy(&hardware)),
            Some(200.0)
        );
        assert_eq!(
            history.measured(&second, second.can_use_legacy(&hardware)),
            Some(300.0)
        );
    }

    #[test]
    fn selecting_another_board_uses_its_fit_and_keeps_measurements_separate() {
        let home = crate::runtime::tests::TestHome::new();
        let mut hardware = Hardware::preview("desktop");
        let mut other = hardware.gpus[0].clone();
        other.pci_bus = Some("0000:03:00.0".into());
        other.cuda_uuid = Some("GPU-second".into());
        let other_id = other.identity().unwrap();
        hardware.gpus.push(other);
        let entry = super::super::catalogue_model("index-translate-2b").unwrap();
        let initial = hardware.select(false);
        assert_eq!(initial.gpu_index, Some(0));
        let first = Identity::for_model(entry, &hardware, &initial);
        History::record(home.path(), &hardware, first, 1234.0, None).unwrap();

        let history = History::load(home.path()).unwrap();
        let rate = |hardware: &Hardware, history| {
            ranked_models(None, hardware, false, &preview_resources(15), history)
                .unwrap()
                .into_iter()
                .find(|row| row.entry.id == entry.id)
                .unwrap()
        };
        assert_eq!(
            rate(&hardware, &history).speed.unwrap().lines_per_minute,
            1234.0
        );

        hardware.gpu_preference = Some(other_id);
        assert_eq!(hardware.select(false).gpu_index, Some(1));
        assert!(!rate(&hardware, &history).speed.unwrap().measured);
        hardware.gpus[1].vram_bytes = Some(128 << 20);
        let row = rate(&hardware, &history);
        assert_eq!(row.fit.fit, Fit::WillBeSlow);
        assert!(!row.speed.unwrap().measured);
    }

    #[test]
    fn measured_rates_replace_estimates_by_model_backend_and_hardware() {
        let home = crate::runtime::tests::TestHome::new();
        let hardware = Hardware::preview("desktop");
        let entry = super::super::catalogue_model("index-translate-2b").unwrap();
        let cuda = Identity::for_model(entry, &hardware, &hardware.select(false));
        let cpu = Identity::for_model(entry, &hardware, &hardware.select(true));
        History::record(home.path(), &hardware, cuda.clone(), 100.0, None).unwrap();
        History::record(home.path(), &hardware, cuda, 10_000.0, None).unwrap();
        History::record(home.path(), &hardware, cpu, 22.0, None).unwrap();

        let speed = |hw, cpu_only| {
            let history = History::load(home.path()).unwrap();
            ranked_models(None, hw, cpu_only, &preview_resources(15), &history)
                .unwrap()
                .into_iter()
                .find(|row| row.entry.id == entry.id)
                .unwrap()
                .speed
                .unwrap()
        };
        let gpu = speed(&hardware, false);
        assert!(gpu.measured);
        assert_eq!(gpu.lines_per_minute, 125.0);
        assert_eq!(gpu.absolute(), "125/min");
        assert_eq!(speed(&hardware, true).lines_per_minute, 22.0);
        let estimated = speed(&Hardware::preview("laptop"), false);
        assert!(!estimated.measured);
        assert!(estimated.absolute().starts_with('~'));

        let path = home.path().join(HISTORY_FILE);
        let future = br#"{"version":2,"measurements":[]}"#;
        fs::write(&path, future).unwrap();
        let id = Identity::for_model(entry, &hardware, &hardware.select(true));
        assert!(History::record(home.path(), &hardware, id, 50.0, None).is_err());
        assert_eq!(fs::read(path).unwrap(), future);
    }

    #[test]
    fn one_completed_run_calibrates_other_models_on_its_backend() {
        use crate::activity::TranslatorDevice;
        let home = crate::runtime::tests::TestHome::new();
        let hardware = Hardware::preview("desktop");
        let resources = Resources {
            free_ram_bytes: hardware.ram_bytes,
            ..preview_resources(15)
        };
        let entry = super::super::catalogue_model("index-translate-2b").unwrap();
        let device = TranslatorDevice::Gpu {
            name: hardware.gpus[0].name.clone(),
            backend: Backend::Cuda.to_string(),
            id: hardware.gpus[0].identity(),
        };
        let rate = |history: &History, hw, cpu_only, model: &str| {
            ranked_models(None, hw, cpu_only, &resources, history)
                .unwrap()
                .into_iter()
                .find(|row| row.entry.id == model)
                .unwrap()
                .speed
                .unwrap()
                .lines_per_minute
        };
        let empty = History::default();
        let baseline = rate(&empty, &hardware, false, &entry.id);
        let target = "hunyuan-hy-mt2-1-8b";
        let mut summary: crate::pipeline::TranslationSummary =
            serde_json::from_value(serde_json::json!({
                "lines": 40, "failed": 0, "refused": 0, "partial": 0,
                "seconds": 60.0 * 400.0 / (1.5 * baseline) + 9.0,
                "scan_seconds": 3.0, "connect_seconds": 2.0, "preflight_seconds": 4.0,
                "calls": 20, "preflight_calls": 3, "prompt_tokens": 0, "cached_prompt_tokens": 0,
                "completion_tokens": 0, "prompt_seconds": 0.0, "completion_seconds": 0.0,
                "http_retries": 0, "numbered_retries": 0, "tail_retries": 0, "splits": 0,
                "single_requests": 0, "loop_guard_retries": 0, "tokenizer_requests": 0,
                "tokenizer_seconds": 0.0
            }))
            .unwrap();
        record_translation(home.path(), entry, &hardware, &device, None, &summary).unwrap();
        let uncalibrated = || {
            let history = History::load(home.path()).unwrap();
            assert!(history
                .measurements
                .iter()
                .all(|row| row.calibration.is_none()));
            assert_eq!(
                rate(&history, &hardware, false, target),
                rate(&empty, &hardware, false, target)
            );
        };
        uncalibrated();
        summary.lines = 400;
        let seconds = summary.seconds;
        summary.seconds = 15.0;
        record_translation(home.path(), entry, &hardware, &device, None, &summary).unwrap();
        uncalibrated();
        summary.seconds = 3_600.0;
        record_translation(
            home.path(),
            entry,
            &hardware,
            &TranslatorDevice::Cpu,
            None,
            &summary,
        )
        .unwrap();
        uncalibrated();
        fs::remove_file(home.path().join(HISTORY_FILE)).unwrap();
        summary.seconds = seconds;
        record_translation(home.path(), entry, &hardware, &device, None, &summary).unwrap();
        let history = History::load(home.path()).unwrap();
        assert!((rate(&history, &hardware, false, &entry.id) - baseline * 1.5).abs() < 1e-9);
        let expected = rate(&empty, &hardware, false, target) * 1.5;
        assert!((rate(&history, &hardware, false, target) - expected).abs() < 1e-9);
        assert_eq!(
            rate(&history, &hardware, true, target),
            rate(&empty, &hardware, true, target)
        );
        let mut vulkan = Hardware::preview("desktop");
        vulkan.gpus[0].cuda_uuid = None;
        vulkan.gpus[0].vulkan_index = Some(0);
        assert_eq!(vulkan.select(false).backend, Backend::Vulkan);
        assert_eq!(
            rate(&history, &vulkan, false, target),
            rate(&empty, &vulkan, false, target)
        );
    }

    #[test]
    fn multiple_models_weight_calibration_by_accepted_lines_and_recency() {
        let home = crate::runtime::tests::TestHome::new();
        let hardware = Hardware::preview("desktop");
        let device = hardware.select(false);
        let entries: Vec<_> = catalogue_models().unwrap().collect();
        let now = chrono::Utc::now().timestamp();
        for (model, ratio, weight, age) in [
            ("index-translate-2b", 1.75, 100.0, 0),
            ("hunyuan-hy-mt2-1-8b", 1.0, 400.0, HALF_LIFE_SECONDS as i64),
        ] {
            let entry = super::super::catalogue_model(model).unwrap();
            History::record(
                home.path(),
                &hardware,
                Identity::for_model(entry, &hardware, &device),
                100.0,
                Some(Calibration {
                    ratio,
                    weight,
                    updated_at: now - age,
                }),
            )
            .unwrap();
        }
        let id = Identity::for_model(
            super::super::catalogue_model("index-translate-9b").unwrap(),
            &hardware,
            &device,
        );
        let history = History::load(home.path()).unwrap();
        assert_eq!(
            history.correction(&id, id.can_use_legacy(&hardware), &entries, now),
            Some(1.25)
        );
        let laptop = Hardware::preview("laptop");
        assert_eq!(
            history.correction(
                &Identity::for_model(entries[0], &laptop, &laptop.select(false)),
                true,
                &entries,
                now,
            ),
            None
        );
    }
}
