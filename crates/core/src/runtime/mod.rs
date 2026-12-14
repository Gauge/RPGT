//! Managed local inference. The catalogue supplies pinned downloads, and a
//! job owns the server handle for as long as it needs its loopback endpoint.

mod catalogue;
pub(crate) mod ct2;
mod download;
mod gguf;
mod hardware;
mod platform;
mod release;
mod server;
pub mod speed;
mod translator;
#[cfg(target_os = "linux")]
mod unpack;
pub mod user_model;

pub use catalogue::{
    catalogue_models, ensure_supported, pair_chrf, parse_prompt_profiles, preflight_samples,
    prompt_profile, synthetic_reference, test_connection_pair, test_managed_pair,
    BenchmarkEvidence, CatalogueEntry, Fit, HardwareMatch, LanguagePair, Licence,
    LicenceAcceptance, ManagedModel, NativeRequest, OutputConstraint, PairEvidence,
    PairMeasurement, PairMetric, PairRating, PromptProfile, ReasoningOff, Tier, GENERIC_PROFILE,
    TESTED_LANGUAGES,
};
pub(crate) use catalogue::{
    endpoint_prompt_profile, endpoint_translation_only, gender_clues, GenderClues,
};
pub use download::{
    Download, DownloadProgress, DownloadStore, ModelState, Storage, VerifiedDownload,
};
pub use gguf::{GgufInfo, ThinkingSwitch};
pub use hardware::cpu_only;
pub use hardware::translation_preference;
pub(crate) use hardware::{pci_bus, uuid_hex};
pub use hardware::{Backend, Device, DeviceKind, Gpu, Hardware};
pub use release::{Build, ReleasePlatform, LLAMA_CPP_TAG};
pub(crate) use server::ManagedCapacity;
pub use server::{Server, ServerConfig};
pub use translator::{catalogue_model, recommendation, recommendation_for_pair, ManagedSession};

pub(crate) fn interface_ipv4() -> std::io::Result<Vec<std::net::Ipv4Addr>> {
    platform::interface_ipv4()
}

pub(crate) use catalogue::request_defaults;
pub use catalogue::{
    CodeMarkers, ContextPlacement, ImproveLayout, Instructions, RequestAnswer, RequestInput,
    RequestLayout, RequestServer, SingleContext, SingleInput,
};

#[cfg(test)]
pub(crate) use rpgt_test_support::test_home as tests;
