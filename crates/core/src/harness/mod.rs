//! Translation strategies for the benchmark, independent of the app pipeline.

mod client;
mod grammar;
mod pool;
mod prompt;
mod run;
mod scene;
mod slots;
mod tags;

pub use client::Harness;
pub(crate) use client::{count_source_tokens, output_limit};
pub use grammar::{grammar, source_exclusion};
pub(crate) use pool::{PoolItem, WorkPool};
pub use prompt::NativePrompt;
pub use run::{Attempt, Backend, GroupRun, HarnessOptions, Line, LineResult, Strategy};
pub use scene::{assemble_scenes, glossary_hits, scene_position, ScenePosition};
pub use slots::{
    parallel_slots, ModelSlots, SlotHardware, SEPARATE_VRAM_RESERVE, SHARED_VRAM_RESERVE,
};
pub(crate) use slots::{DispatchSample, DispatchWidth, RamPressure};
pub use tags::TaggedLine;
