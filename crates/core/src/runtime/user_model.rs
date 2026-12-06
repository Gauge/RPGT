//! Bring your own model: a GGUF file the user picks for Self Host.
//!
//! A file is checked once when it is added: its GGUF header is read, its
//! SHA-256 is computed, it is recognised against the embedded catalogue
//! (never over the network, CONTRIBUTING H1), and llama-server must load it
//! within a bounded start. The record lives in `<app dir>/user-models.json`.
//! The file itself is never copied, moved or changed.

use super::gguf::{self, GgufInfo};
use super::{catalogue_models, CatalogueEntry, Device, Fit, Hardware, Server, ServerConfig};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub const REGISTRY: &str = "user-models.json";
const REGISTRY_VERSION: u32 = 1;
pub const ID_PREFIX: &str = "user-";
const RECOGNITION: &str = include_str!("../../../../catalogue/recognition.json");
// The generic llama.cpp profiles for added GGUF files use 4,096 tokens.
const MINIMUM_CONTEXT: u64 = 4096;
// Long enough for a cold 14 GB file on a SATA SSD; short enough that a file
// llama.cpp cannot run fails the check instead of hanging the app.
const LOAD_TIMEOUT: Duration = Duration::from_secs(90);
const GIB: u64 = 1 << 30;

/// How RPGT knows this file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Recognition {
    /// Byte-identical to a catalogue file (same SHA-256).
    Tested { model: String },
    /// Same model as a catalogue entry by GGUF metadata, but a different file.
    BasedOn { model: String },
    /// Not a catalogue model: the generic profile.
    Untested,
}

impl Recognition {
    fn base(&self) -> Option<&'static CatalogueEntry> {
        match self {
            Self::Tested { model } | Self::BasedOn { model } => super::catalogue_model(model).ok(),
            Self::Untested => None,
        }
    }

    /// The badge shown next to the model everywhere it appears.
    pub fn label(&self) -> String {
        match (self, self.base()) {
            (Self::Tested { .. }, _) => "RPGT-tested".into(),
            (Self::BasedOn { model }, base) => format!(
                "based on {}, this file not tested",
                base.map_or(model.as_str(), |base| base.display_name.as_str())
            ),
            _ => "not tested by RPGT".into(),
        }
    }

    /// The badge's tooltip, in plain words.
    pub fn explanation(&self) -> String {
        match (self, self.base()) {
            (Self::Tested { .. }, Some(base)) => format!(
                "This file is identical to the catalogue's {}. RPGT uses its tested settings, prompt profile and ratings.",
                base.display_name
            ),
            (Self::BasedOn { .. }, Some(base)) => format!(
                "Recognised as a different file of {} (another quantization or upload). RPGT uses that model's tested settings and sizes memory from this file, but this exact file was not measured. Test it on your language pair before relying on it.",
                base.display_name
            ),
            _ => "RPGT has not measured this model. It uses a generic prompt profile (JSON answers, glossary only, thinking off). Test it on your language pair before relying on it.".into(),
        }
    }

    pub fn tested(&self) -> bool {
        matches!(self, Self::Tested { .. })
    }
}

/// The part of a record a running model needs.
#[derive(Clone, Debug)]
pub struct UserFile {
    pub path: PathBuf,
    pub bytes: u64,
    modified_ms: Option<i64>,
    pub recognition: Recognition,
    pub gguf: GgufInfo,
    pub loaded_on: String,
    pub cpu_fallback: Option<String>,
}

/// Structured user-model errors so the GUI can localize them while the CLI
/// prints the exact English message via `Display`.
#[derive(Debug)]
pub enum UserModelError {
    Missing { path: PathBuf },
    Changed { path: PathBuf },
    NotFound { id: String },
    Removed { id: String },
    NotAFile { path: PathBuf },
    ContextTooSmall { context: u64, minimum: u64 },
    Cancelled,
}

impl std::fmt::Display for UserModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing { path } => write!(
                f,
                "{} is missing. Add it again under Translator → Self Host → Your models.",
                path.display()
            ),
            Self::Changed { path } => write!(
                f,
                "{} changed after it was added. Add it again so RPGT can check it.",
                path.display()
            ),
            Self::NotFound { id } => write!(f, "No added model has the ID {id}"),
            Self::Removed { id } => write!(
                f,
                "The added model {id} was removed from Your models. Choose another translator."
            ),
            Self::NotAFile { path } => write!(f, "{} is not a file", path.display()),
            Self::ContextTooSmall { context, minimum } => write!(
                f,
                "This model has a context of {context} tokens. RPGT needs at least {minimum}."
            ),
            Self::Cancelled => f.write_str("Adding the model was cancelled"),
        }
    }
}

impl std::error::Error for UserModelError {}

impl UserFile {
    /// Refuse a file that changed after it was checked: its settings and
    /// recognition belong to the bytes that were hashed.
    pub(super) fn verify(&self) -> Result<()> {
        let metadata = std::fs::metadata(&self.path).with_context(|| UserModelError::Missing {
            path: self.path.clone(),
        })?;
        if !(metadata.is_file()
            && metadata.len() == self.bytes
            && modified_ms(&metadata) == self.modified_ms)
        {
            return Err(UserModelError::Changed {
                path: self.path.clone(),
            }
            .into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UserModel {
    pub id: String,
    pub path: PathBuf,
    pub bytes: u64,
    #[serde(default)]
    pub modified_ms: Option<i64>,
    pub sha256: String,
    pub gguf: GgufInfo,
    pub recognition: Recognition,
    /// The device the load check passed on, as shown to the user.
    pub loaded_on: String,
    /// Why the selected GPU did not load it, when the CPU was used instead.
    #[serde(default)]
    pub cpu_fallback: Option<String>,
    pub added: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Registry {
    version: u32,
    models: Vec<UserModel>,
}

fn registry_path(app_dir: &Path) -> PathBuf {
    app_dir.join(REGISTRY)
}

fn load(app_dir: &Path) -> Result<Registry> {
    let path = registry_path(app_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Registry {
                version: REGISTRY_VERSION,
                models: Vec::new(),
            })
        }
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let registry: Registry =
        serde_json::from_str(&text).with_context(|| format!("read {}", path.display()))?;
    ensure!(
        registry.version == REGISTRY_VERSION,
        "{} has unsupported version {}",
        path.display(),
        registry.version
    );
    Ok(registry)
}

/// Read, change and write the registry under its lock.
fn update<T>(app_dir: &Path, change: impl FnOnce(&mut Registry) -> Result<T>) -> Result<T> {
    std::fs::create_dir_all(app_dir)?;
    let path = registry_path(app_dir);
    let _lock = crate::config::lock_file(&path.with_extension("json.lock"))?;
    let mut registry = load(app_dir)?;
    let result = change(&mut registry)?;
    registry.version = REGISTRY_VERSION;
    crate::config::atomic_write(&path, &serde_json::to_vec_pretty(&registry)?)?;
    forget(app_dir);
    Ok(result)
}

pub fn list(app_dir: &Path) -> Result<Vec<UserModel>> {
    Ok(load(app_dir)?.models)
}

/// Forget a model. The file stays where it is.
pub fn remove(app_dir: &Path, id: &str) -> Result<UserModel> {
    update(app_dir, |registry| {
        let index = registry
            .models
            .iter()
            .position(|model| model.id == id)
            .ok_or_else(|| UserModelError::NotFound { id: id.to_owned() })?;
        Ok(registry.models.remove(index))
    })
}

type Cache = Mutex<HashMap<(PathBuf, String), &'static CatalogueEntry>>;

fn cache() -> &'static Cache {
    static CACHE: OnceLock<Cache> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn forget(app_dir: &Path) {
    cache()
        .lock()
        .expect("user model cache")
        .retain(|(home, _), _| home != app_dir);
}

/// Resolve an added model as a catalogue-shaped entry. Entries are leaked
/// once per ID and home and cached, because the GUI asks every frame.
pub(super) fn entry(app_dir: &Path, id: &str) -> Result<&'static CatalogueEntry> {
    let key = (app_dir.to_owned(), id.to_owned());
    if let Some(entry) = cache().lock().expect("user model cache").get(&key) {
        return Ok(entry);
    }
    let model = load(app_dir)?
        .models
        .into_iter()
        .find(|model| model.id == id)
        .ok_or_else(|| UserModelError::Removed { id: id.to_owned() })?;
    let entry: &'static CatalogueEntry = Box::leak(Box::new(model.entry()));
    cache().lock().expect("user model cache").insert(key, entry);
    Ok(entry)
}

impl UserModel {
    /// The catalogue name for a recognised file. Otherwise the GGUF name,
    /// unless it is only a size such as "2b", then the file name.
    pub fn display_name(&self) -> String {
        if let Some(base) = self.recognition.base() {
            return base.display_name.clone();
        }
        let stem = || {
            self.path.file_stem().map_or_else(
                || self.id.clone(),
                |stem| stem.to_string_lossy().into_owned(),
            )
        };
        match self.gguf.label() {
            Some(label) if label.chars().filter(char::is_ascii_alphabetic).count() > 1 => {
                label.to_owned()
            }
            _ => stem(),
        }
    }

    fn file_name(&self) -> String {
        self.path.file_name().map_or_else(
            || self.id.clone(),
            |name| name.to_string_lossy().into_owned(),
        )
    }

    /// Build the entry the managed runtime runs. Memory comes from this file's
    /// own size; profile and context come from the recognised model.
    pub(super) fn entry(&self) -> CatalogueEntry {
        let base = self.recognition.base();
        let extra = |base: &CatalogueEntry, bytes: u64| {
            bytes
                .saturating_add(self.bytes)
                .saturating_sub(base.download.bytes)
        };
        let (tier, minimum_ram_bytes, minimum_vram_bytes, recommended_vram_bytes) = match base {
            Some(base) => (
                base.tier,
                extra(base, base.minimum_ram_bytes),
                if base.minimum_vram_bytes == 0 {
                    0
                } else {
                    extra(base, base.minimum_vram_bytes)
                },
                extra(base, base.recommended_vram_bytes),
            ),
            // About 2 GiB covers the 4,096-token KV cache, the 256 MiB prompt
            // cache and runtime buffers for models up to roughly 30B.
            None => (
                super::Tier::AnyDevice,
                self.bytes + 2 * GIB,
                0,
                self.bytes + 2 * GIB,
            ),
        };
        let tested = self.recognition.tested();
        CatalogueEntry {
            id: self.id.clone(),
            display_name: self.display_name(),
            endpoint_aliases: Vec::new(),
            replaced_by: None,
            tier,
            fixture: false,
            download: super::catalogue::PinnedModel {
                file_name: self.file_name(),
                url: String::new(),
                revision: String::new(),
                bytes: self.bytes,
                sha256: self.sha256.clone(),
            },
            additional_files: Vec::new(),
            licence: super::catalogue::Licence {
                id: "user-supplied".into(),
                reason: "Supplied by the user from their own files".into(),
                terms: None,
                url: None,
            },
            minimum_ram_bytes,
            minimum_vram_bytes,
            recommended_vram_bytes,
            context_length: base.map_or_else(
                || {
                    u32::try_from(self.gguf.context_length.unwrap_or(MINIMUM_CONTEXT))
                        .unwrap_or(u32::MAX)
                },
                |base| base.context_length,
            ),
            prompt_profile: base.map_or_else(
                || super::catalogue::generic_profile_id(self.gguf.thinking).to_owned(),
                |base| base.prompt_profile.clone(),
            ),
            benchmarks: Vec::new(),
            // Ratings and reference speeds belong to the measured file only.
            pair_evidence: base
                .filter(|_| tested)
                .map(|base| base.pair_evidence.clone())
                .unwrap_or_default(),
            speed: base.filter(|_| tested).and_then(|base| base.speed.clone()),
            user: Some(UserFile {
                path: self.path.clone(),
                bytes: self.bytes,
                modified_ms: self.modified_ms,
                recognition: self.recognition.clone(),
                gguf: self.gguf.clone(),
                loaded_on: self.loaded_on.clone(),
                cpu_fallback: self.cpu_fallback.clone(),
            }),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fingerprints {
    version: u32,
    models: Vec<Fingerprint>,
}

/// GGUF metadata of a released catalogue file, read from that file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fingerprint {
    id: String,
    architecture: String,
    /// The file's own `general.name` and `general.basename` values.
    names: Vec<String>,
    /// Family names other uploads use, such as "index-translate".
    #[serde(default)]
    name_markers: Vec<String>,
    parameters: u64,
    tokenizer: FingerprintTokenizer,
    /// Where the values were read, for review.
    #[allow(dead_code)]
    read_from: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FingerprintTokenizer {
    model: String,
    tokens: u64,
    sha256: String,
}

fn fingerprints() -> Result<&'static [Fingerprint]> {
    static DATA: OnceLock<Result<Fingerprints, String>> = OnceLock::new();
    let data = DATA
        .get_or_init(|| {
            serde_json::from_str::<Fingerprints>(RECOGNITION).map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(|error| anyhow::anyhow!("read catalogue recognition data: {error}"))?;
    ensure!(data.version == 1, "unsupported recognition data version");
    Ok(&data.models)
}

fn normalized(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Recognise a file: first byte-identical catalogue files, then the same
/// model by architecture, tokenizer, parameter count and name.
pub fn recognise(sha256: &str, info: &GgufInfo) -> Result<Recognition> {
    if let Some(model) = catalogue_models()?.find(|model| model.download.sha256 == sha256) {
        return Ok(Recognition::Tested {
            model: model.id.clone(),
        });
    }
    let names: Vec<_> = [&info.name, &info.basename]
        .into_iter()
        .flatten()
        .map(|name| normalized(name))
        .filter(|name| !name.is_empty())
        .collect();
    let Some(tokenizer) = &info.tokenizer else {
        return Ok(Recognition::Untested);
    };
    let best = fingerprints()?
        .iter()
        .filter(|known| {
            // Quantization never changes tensor shapes; 5% allows an upload
            // that drops an auxiliary head. Qwen3.5's MTP layer is 3.2% of
            // Index-Translate 2B (1,942,653,248 against 1,881,825,088).
            let close = info.parameters.abs_diff(known.parameters) <= known.parameters / 20;
            let named = names.iter().any(|name| {
                known.names.iter().any(|known| normalized(known) == *name)
                    || known
                        .name_markers
                        .iter()
                        .any(|marker| name.contains(&normalized(marker)))
            });
            known.architecture == info.architecture
                && known.tokenizer.model == tokenizer.model
                && known.tokenizer.tokens == tokenizer.tokens
                && known.tokenizer.sha256 == tokenizer.sha256
                && close
                && named
        })
        .min_by_key(|known| info.parameters.abs_diff(known.parameters));
    Ok(match best {
        Some(known) => Recognition::BasedOn {
            model: known.id.clone(),
        },
        None => Recognition::Untested,
    })
}

fn modified_ms(metadata: &std::fs::Metadata) -> Option<i64> {
    let modified = metadata.modified().ok()?;
    let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since.as_millis()).ok()
}

/// What `rpgt models inspect` prints: the header, hash and recognition.
#[derive(Debug, Serialize)]
pub struct Inspection {
    pub path: PathBuf,
    pub bytes: u64,
    pub sha256: String,
    pub gguf: GgufInfo,
    pub recognition: Recognition,
    pub recognition_label: String,
}

/// Read and recognise a file without starting a server.
pub fn inspect(path: &Path) -> Result<Inspection> {
    let path = crate::library::expand_tilde(&path.to_string_lossy());
    let bytes = std::fs::metadata(&path)
        .with_context(|| format!("Could not open {}", path.display()))?
        .len();
    let gguf = gguf::read(&path)?;
    let sha256 =
        hash(&path, bytes, &mut |_| ControlFlow::Continue(()))?.context("hashing was cancelled")?;
    let recognition = recognise(&sha256, &gguf)?;
    Ok(Inspection {
        recognition_label: recognition.label(),
        path,
        bytes,
        sha256,
        gguf,
        recognition,
    })
}

/// One step of adding a file, for progress display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddStep {
    Reading,
    Hashing { done: u64, total: u64 },
    Loading { device: String },
    LoadingOnCpu { reason: String },
}

/// Starts llama-server on a device and stops it once it passed /health.
pub type LoadCheck<'a> = dyn FnMut(&Path, &Device, ServerConfig) -> Result<()> + 'a;

/// Check and record a user GGUF with the real managed server.
pub fn add(
    app_dir: &Path,
    path: &Path,
    hardware: &Hardware,
    cpu_only: bool,
    progress: &mut dyn FnMut(AddStep) -> ControlFlow<()>,
) -> Result<UserModel> {
    let mut load = |model: &Path, device: &Device, config: ServerConfig| {
        Server::start_user_sized(
            app_dir,
            model,
            device.clone(),
            config,
            None,
            &std::sync::atomic::AtomicBool::new(false),
            |_| ControlFlow::Continue(()),
        )?
        .stop()
    };
    add_with(app_dir, path, hardware, cpu_only, progress, &mut load)
}

pub fn add_with(
    app_dir: &Path,
    path: &Path,
    hardware: &Hardware,
    cpu_only: bool,
    progress: &mut dyn FnMut(AddStep) -> ControlFlow<()>,
    load: &mut LoadCheck<'_>,
) -> Result<UserModel> {
    let cancelled = || anyhow::Error::new(UserModelError::Cancelled);
    let path = crate::library::expand_tilde(&path.to_string_lossy());
    let path = path
        .canonicalize()
        .with_context(|| format!("Could not open {}", path.display()))?;
    let metadata = std::fs::metadata(&path)?;
    if !metadata.is_file() {
        return Err(UserModelError::NotAFile { path }.into());
    }
    if progress(AddStep::Reading).is_break() {
        return Err(cancelled());
    }
    let info = gguf::read(&path)?;
    let context = info.context_length.unwrap_or(MINIMUM_CONTEXT);
    if context < MINIMUM_CONTEXT {
        return Err(UserModelError::ContextTooSmall {
            context,
            minimum: MINIMUM_CONTEXT,
        }
        .into());
    }
    let sha256 = hash(&path, metadata.len(), progress)?.ok_or_else(cancelled)?;
    let recognition = recognise(&sha256, &info)?;
    let mut model = UserModel {
        id: format!("{ID_PREFIX}{}", &sha256[..16]),
        path: path.clone(),
        bytes: metadata.len(),
        modified_ms: modified_ms(&metadata),
        sha256,
        gguf: info,
        recognition,
        loaded_on: String::new(),
        cpu_fallback: None,
        added: chrono::Utc::now().timestamp(),
    };
    let entry = model.entry();
    let (fit, device, reason) = entry.placement(hardware, cpu_only);
    ensure!(
        fit != Fit::WontFit,
        "Can't run {} on this PC. {reason}",
        entry.display_name
    );
    let profile = super::prompt_profile(&entry.prompt_profile)?;
    let config = ServerConfig {
        context: profile.context_budget_tokens,
        no_context_shift: profile.no_context_shift,
        kv_unified: profile.kv_unified,
        parallel: 1,
        max_restarts: 0,
        startup_timeout: LOAD_TIMEOUT,
        ..ServerConfig::default()
    };
    if progress(AddStep::Loading {
        device: device.label(hardware),
    })
    .is_break()
    {
        return Err(cancelled());
    }
    model.loaded_on = device.label(hardware);
    if let Err(error) = load(&path, &device, config.clone()) {
        let cpu = hardware.select(true);
        let cpu_fits = hardware
            .ram_bytes
            .is_none_or(|ram| ram >= entry.minimum_ram_bytes);
        if device.gpu_index.is_none() || !cpu_fits {
            return Err(error.context(format!(
                "llama.cpp could not load {} on {}",
                model.file_name(),
                device.label(hardware)
            )));
        }
        let reason = format!("{error:#}");
        if progress(AddStep::LoadingOnCpu {
            reason: reason.clone(),
        })
        .is_break()
        {
            return Err(cancelled());
        }
        load(&path, &cpu, config).with_context(|| {
            format!(
                "llama.cpp could not load {} on {} or on the CPU",
                model.file_name(),
                device.label(hardware)
            )
        })?;
        model.loaded_on = cpu.label(hardware);
        model.cpu_fallback = Some(reason);
    }
    update(app_dir, |registry| {
        registry.models.retain(|known| known.id != model.id);
        registry.models.push(model.clone());
        Ok(())
    })?;
    Ok(model)
}

fn hash(
    path: &Path,
    total: u64,
    progress: &mut dyn FnMut(AddStep) -> ControlFlow<()>,
) -> Result<Option<String>> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    let mut done = 0u64;
    let mut reported = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        done += read as u64;
        if done - reported >= 64 << 20 || done == total {
            reported = done;
            if progress(AddStep::Hashing { done, total }).is_break() {
                return Ok(None);
            }
        }
    }
    if done != total {
        bail!("{} changed while it was being read", path.display());
    }
    Ok(Some(format!("{:x}", hasher.finalize())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::tests::TestHome;
    use crate::runtime::{prompt_profile, OutputConstraint, ReasoningOff};

    /// `user-models.json` version 1 reads (an absent file is an
    /// empty registry), and a newer version is refused, not rewritten.
    #[test]
    fn the_registry_reads_version_one_and_refuses_a_newer_one() {
        let home = TestHome::new();
        assert!(load(home.path()).unwrap().models.is_empty());
        let path = registry_path(home.path());
        std::fs::write(&path, r#"{"version": 1, "models": []}"#).unwrap();
        assert_eq!(load(home.path()).unwrap().version, 1);
        std::fs::write(&path, r#"{"version": 2, "models": []}"#).unwrap();
        let error = load(home.path()).unwrap_err().to_string();
        assert!(error.contains("unsupported version 2"), "{error}");
        assert!(update(home.path(), |_| Ok(())).is_err());
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("\"version\": 2"));
    }

    fn info_like(id: &str) -> GgufInfo {
        let known = fingerprints().unwrap().iter().find(|f| f.id == id).unwrap();
        GgufInfo {
            version: 3,
            architecture: known.architecture.clone(),
            name: known.names.first().cloned(),
            basename: None,
            size_label: None,
            parameters: known.parameters,
            context_length: Some(262_144),
            tokenizer: Some(gguf::Tokenizer {
                model: known.tokenizer.model.clone(),
                pre: None,
                tokens: known.tokenizer.tokens,
                sha256: known.tokenizer.sha256.clone(),
            }),
            chat_template: true,
            thinking: gguf::ThinkingSwitch::Template,
        }
    }

    #[test]
    fn every_release_gguf_model_has_one_fingerprint() {
        let ids: Vec<_> = fingerprints()
            .unwrap()
            .iter()
            .map(|f| f.id.as_str())
            .collect();
        for model in catalogue_models()
            .unwrap()
            .filter(|model| !model.cpu_only_option())
        {
            assert_eq!(
                ids.iter().filter(|id| **id == model.id).count(),
                1,
                "{}",
                model.id
            );
        }
        assert_eq!(
            ids.len(),
            catalogue_models()
                .unwrap()
                .filter(|model| !model.cpu_only_option())
                .count()
        );
    }

    #[test]
    fn recognises_exact_files_by_sha256() {
        let entry = super::super::catalogue_model("index-translate-2b").unwrap();
        // Even metadata that matches nothing: the hash decides.
        let mut info = info_like("index-translate-2b");
        info.architecture = "unknown".into();
        assert_eq!(
            recognise(&entry.download.sha256, &info).unwrap(),
            Recognition::Tested {
                model: "index-translate-2b".into()
            }
        );
        assert_eq!(
            Recognition::Tested {
                model: "index-translate-2b".into()
            }
            .label(),
            "RPGT-tested"
        );
    }

    #[test]
    fn recognises_another_file_of_a_catalogue_model_from_metadata() {
        let other_hash = "f".repeat(64);
        for id in catalogue_models()
            .unwrap()
            .filter(|model| !model.cpu_only_option())
            .map(|model| model.id.as_str())
        {
            let info = info_like(id);
            assert_eq!(
                recognise(&other_hash, &info).unwrap(),
                Recognition::BasedOn { model: id.into() },
                "{id}"
            );
        }
        // Another upload names the family and drops Qwen's MTP head (−3.2%).
        let mut info = info_like("index-translate-2b");
        info.name = Some("Index-Translate-2B".into());
        info.parameters = 1_881_825_088;
        let based = recognise(&other_hash, &info).unwrap();
        assert_eq!(
            based,
            Recognition::BasedOn {
                model: "index-translate-2b".into()
            }
        );
        assert_eq!(
            based.label(),
            "based on Index-Translate 2B, this file not tested"
        );
    }

    #[test]
    fn a_base_model_or_changed_tokenizer_is_unknown() {
        let other_hash = "e".repeat(64);
        // Qwen3.5 2B shares Index-Translate 2B's architecture and tokenizer
        // but is a different model.
        let mut info = info_like("index-translate-2b");
        info.name = Some("Qwen3.5-2B".into());
        info.basename = Some("Qwen3.5-2B".into());
        assert_eq!(
            recognise(&other_hash, &info).unwrap(),
            Recognition::Untested
        );
        let mut info = info_like("index-translate-2b");
        info.tokenizer.as_mut().unwrap().sha256 = "0".repeat(64);
        assert_eq!(
            recognise(&other_hash, &info).unwrap(),
            Recognition::Untested
        );
        let mut info = info_like("index-translate-2b");
        info.parameters = info.parameters * 6 / 5;
        assert_eq!(
            recognise(&other_hash, &info).unwrap(),
            Recognition::Untested
        );
        let mut info = info_like("index-translate-2b");
        info.tokenizer = None;
        assert_eq!(
            recognise(&other_hash, &info).unwrap(),
            Recognition::Untested
        );
        assert_eq!(Recognition::Untested.label(), "not tested by RPGT");
    }

    #[test]
    fn a_large_gguf_tensor_count_does_not_overflow_recognition() {
        let home = TestHome::new();
        let path = home.path().join("fixture.gguf");
        std::fs::write(
            &path,
            gguf::synthetic("llama", "Fixture", &["a", "b"], "", &[&[u64::MAX]]),
        )
        .unwrap();
        let inspected = inspect(&path).unwrap();
        assert_eq!(inspected.gguf.parameters, u64::MAX);
        assert_eq!(inspected.recognition, Recognition::Untested);
    }

    #[test]
    fn generic_profile_follows_the_calibration_lessons() {
        for (switch, off) in [
            (gguf::ThinkingSwitch::None, ReasoningOff::None),
            (gguf::ThinkingSwitch::Template, ReasoningOff::Template),
            (gguf::ThinkingSwitch::Tags, ReasoningOff::Budget),
        ] {
            let profile =
                prompt_profile(super::super::catalogue::generic_profile_id(switch)).unwrap();
            super::super::catalogue::validate_profile(profile, crate::runtime::request_defaults())
                .unwrap();
            // Lesson 2: JSON strings carry line breaks.
            assert_eq!(profile.output_constraint, OutputConstraint::ExactArray);
            assert!(profile.system_prompt.contains("JSON array"));
            // Lesson 3: no per-line neighbour objects beside the exact count.
            assert_eq!(profile.context.adjacent_chars_per_string, 0);
            // Lessons 4 and 7: minimal English prompt, no examples.
            assert_eq!(profile.context.accepted_translations, 0);
            assert!(profile.system_prompt.is_ascii() || profile.system_prompt.contains('§'));
            assert!(profile.native_prompt.is_none());
            // Lesson 8: numbered markers.
            assert!(profile.system_prompt.contains("§1§"));
            // Lesson 7: thinking off, through whichever switch the template has.
            assert!(!profile.reasoning_used);
            assert_eq!(profile.reasoning_off, off);
            // Moderate batch, existing caps, no unmeasured parallel slots.
            assert!((4..=16).contains(&profile.batch_strings));
            assert_eq!(profile.batch_output_multiplier, Some(4));
            assert!(profile.single_output_guard);
            assert!(profile.concurrency.is_none());
        }
    }

    fn write_model(home: &TestHome, name: &str, model: &str) -> PathBuf {
        let path = home.path().join(name);
        std::fs::write(
            &path,
            gguf::synthetic(
                "llama",
                model,
                &["a", "b"],
                "{% if enable_thinking %}{% endif %}",
                &[&[64, 64]],
            ),
        )
        .unwrap();
        path
    }

    #[test]
    fn add_checks_the_load_records_the_file_and_sizes_memory_from_it() {
        let home = TestHome::new();
        let path = write_model(&home, "mine.gguf", "My-Model-3B");
        let hardware = Hardware::preview("cpu");
        let mut devices = Vec::new();
        let model = add_with(
            home.path(),
            &path,
            &hardware,
            false,
            &mut |_| ControlFlow::Continue(()),
            &mut |file, device, config| {
                assert_eq!(file, path.canonicalize().unwrap());
                assert_eq!((config.parallel, config.max_restarts), (1, 0));
                assert_eq!(config.startup_timeout, LOAD_TIMEOUT);
                devices.push(device.label(&hardware));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(devices, ["CPU"]);
        assert!(model.id.starts_with(ID_PREFIX));
        assert_eq!(model.recognition, Recognition::Untested);
        assert_eq!(model.display_name(), "My-Model-3B");
        assert_eq!(model.loaded_on, "CPU");
        let listed = list(home.path()).unwrap();
        assert_eq!(listed.len(), 1);
        let entry = entry(home.path(), &model.id).unwrap();
        assert_eq!(entry.prompt_profile, "generic-untested-template");
        assert_eq!(entry.minimum_ram_bytes, model.bytes + 2 * GIB);
        assert!(entry.pair_evidence.is_empty() && entry.speed.is_none());
        assert_eq!(entry.download.file_name, "mine.gguf");
        let store = super::super::DownloadStore::new(home.path());
        assert_eq!(
            store.model_state(entry).unwrap(),
            super::super::ModelState::Downloaded
        );
        // A changed file is refused rather than run with stale settings.
        std::fs::write(&path, b"GGUF changed").unwrap();
        assert_eq!(
            store.model_state(entry).unwrap(),
            super::super::ModelState::Invalid
        );
        assert!(entry.user.as_ref().unwrap().verify().is_err());
        // Removing forgets the record but never touches the file.
        remove(home.path(), &model.id).unwrap();
        assert!(list(home.path()).unwrap().is_empty());
        assert!(path.exists());
        assert!(super::entry(home.path(), &model.id).is_err());
    }

    #[test]
    fn a_gpu_load_failure_falls_back_to_the_cpu_and_says_why() {
        let home = TestHome::new();
        let path = write_model(&home, "mine.gguf", "My-Model-3B");
        let hardware = Hardware::preview("laptop");
        let mut steps = Vec::new();
        let mut devices = Vec::new();
        let model = add_with(
            home.path(),
            &path,
            &hardware,
            false,
            &mut |step| {
                steps.push(step);
                ControlFlow::Continue(())
            },
            &mut |_, device, _| {
                devices.push(device.gpu_index.is_some());
                if device.gpu_index.is_some() {
                    bail!("CUDA out of memory")
                }
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(devices, [true, false]);
        assert_eq!(model.loaded_on, "CPU");
        assert!(model.cpu_fallback.unwrap().contains("CUDA out of memory"));
        assert!(steps.contains(&AddStep::LoadingOnCpu {
            reason: "CUDA out of memory".into()
        }));
    }

    #[test]
    fn a_file_that_does_not_load_or_is_not_gguf_is_not_added() {
        let home = TestHome::new();
        let hardware = Hardware::preview("cpu");
        let path = write_model(&home, "broken.gguf", "Broken");
        let error = add_with(
            home.path(),
            &path,
            &hardware,
            false,
            &mut |_| ControlFlow::Continue(()),
            &mut |_, _, _| bail!("unknown model architecture: 'llama9'"),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("could not load broken.gguf on CPU"));
        assert!(format!("{error:#}").contains("unknown model architecture"));
        let other = home.path().join("model.safetensors");
        std::fs::write(&other, b"{\"__metadata__\":{}}").unwrap();
        let error = add_with(
            home.path(),
            &other,
            &hardware,
            false,
            &mut |_| ControlFlow::Continue(()),
            &mut |_, _, _| panic!("a non-GGUF file must not be started"),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("not a GGUF file"));
        let cancelled = add_with(
            home.path(),
            &path,
            &hardware,
            false,
            &mut |_| ControlFlow::Break(()),
            &mut |_, _, _| panic!("a cancelled check must not start a server"),
        );
        assert!(cancelled.is_err());
        assert!(list(home.path()).unwrap().is_empty());
    }

    #[test]
    fn based_on_entries_use_the_catalogue_profile_with_this_files_size() {
        let base = super::super::catalogue_model("index-translate-9b").unwrap();
        let model = UserModel {
            id: "user-0000000000000000".into(),
            path: "/models/Index-Translate-9B.Q8_0.gguf".into(),
            bytes: base.download.bytes + 4 * GIB,
            modified_ms: None,
            sha256: "a".repeat(64),
            gguf: info_like("index-translate-9b"),
            recognition: Recognition::BasedOn {
                model: base.id.clone(),
            },
            loaded_on: "CPU".into(),
            cpu_fallback: None,
            added: 0,
        };
        let entry = model.entry();
        assert_eq!(entry.prompt_profile, base.prompt_profile);
        assert_eq!(entry.context_length, base.context_length);
        assert_eq!(entry.minimum_ram_bytes, base.minimum_ram_bytes + 4 * GIB);
        assert_eq!(
            entry.recommended_vram_bytes,
            base.recommended_vram_bytes + 4 * GIB
        );
        // The ratings and speeds were measured on the catalogue file only.
        assert!(entry.pair_evidence.is_empty() && entry.speed.is_none());
        let tested = UserModel {
            bytes: base.download.bytes,
            recognition: Recognition::Tested {
                model: base.id.clone(),
            },
            ..model
        }
        .entry();
        assert_eq!(tested.pair_evidence.len(), base.pair_evidence.len());
        assert_eq!(tested.minimum_ram_bytes, base.minimum_ram_bytes);
    }
}
