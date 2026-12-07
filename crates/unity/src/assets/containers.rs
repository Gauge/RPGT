#[path = "parallel.rs"]
mod parallel;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use super::format::bundle::{BundleParseLimits, UnityFsBundle};
use super::format::file_type::is_serialized_file;
use super::format::monobehaviour::{
    read_mono_behaviour_with_script_data, read_mono_script, MonoBehaviourReadLimits, MonoScript,
    ObjectReference, MONO_BEHAVIOUR_CLASS_ID, MONO_SCRIPT_CLASS_ID,
};
use super::format::serialized::{SerializedFile, SerializedOpenOptions, SerializedParseLimits};
use super::format::source::{Region, Source as ByteSource};
use super::format::type_tree::{FileLayoutCache, TypeTreeLayoutCache, TypeTreeReadLimits};
use super::format::{unity_version::UnityVersion, Error};

use super::managed::Managed;
use super::strings::{technical_field, ObjectText};
use super::{FileLocation, IssueKind, Scan, Source};
use parallel::{run_pass1_parallel, run_pass2_parallel, ExtractedScripts};

const MIB: usize = 1024 * 1024;
pub(super) const TEXT_ASSET: i32 = 49;
const MAX_DISCOVERY_ENTRIES: usize = 32_768;
const MAX_CONTAINERS: usize = 4096;
const MAX_SERIALIZED_FILES: usize = 8192;
const MAX_BUNDLE_ENTRIES: usize = 24_576;
const MAX_SCRIPT_COUNT: usize = 40_000;
const MAX_PATH_BYTES: usize = 2048;
pub(super) const MAX_TEXT_ASSET_BYTES: usize = 4 * MIB;
pub(super) const MAX_OBJECT_BYTES: u64 = 64 * MIB as u64;

pub(super) const TREE_LIMITS: TypeTreeReadLimits = TypeTreeReadLimits {
    maximum_depth: 48,
    maximum_values: 400_000,
    maximum_array_elements: 200_000,
    maximum_string_bytes: super::MAX_LINE_BYTES,
    maximum_typeless_bytes: 48 * MIB,
    maximum_byte_array_bytes: 48 * MIB,
    maximum_materialized_bytes: 64 * MIB,
};

pub(super) const MONO_LIMITS: MonoBehaviourReadLimits = MonoBehaviourReadLimits {
    maximum_string_bytes: 512,
    maximum_total_string_bytes: 2048,
};

pub(super) fn location(root: &Path, path: &Path) -> Arc<FileLocation> {
    Arc::new(FileLocation {
        file: path.strip_prefix(root).unwrap_or(path).to_owned(),
        entry: None,
    })
}

#[derive(Clone, Copy)]
pub(super) struct ScanLimits {
    pub max_serialized_files: usize,
    pub max_bundle_entries: usize,
    pub max_script_count: usize,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            max_serialized_files: MAX_SERIALIZED_FILES,
            max_bundle_entries: MAX_BUNDLE_ENTRIES,
            max_script_count: MAX_SCRIPT_COUNT,
        }
    }
}

fn default_workers() -> usize {
    std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
}

fn shared_pool() -> Option<&'static rayon::ThreadPool> {
    static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(default_workers())
            .thread_name(|idx| format!("rpgt-unity-scan-{idx}"))
            .build()
            .ok()
    })
    .as_ref()
}

pub(super) fn scan_game(root: &Path, scan: &mut Scan<'_>) {
    let _ = scan_game_configured(root, scan, default_workers(), ScanLimits::default());
}

#[cfg(test)]
pub(super) fn scan_game_configured_for_test(
    root: &Path,
    scan: &mut Scan<'_>,
    workers: usize,
    limits: ScanLimits,
) -> usize {
    scan_game_configured(root, scan, workers, limits)
}

fn scan_game_configured(
    root: &Path,
    scan: &mut Scan<'_>,
    workers: usize,
    limits: ScanLimits,
) -> usize {
    let mut dirs = HashSet::new();
    let mut discovery = Discovery {
        root,
        scan,
        files: Vec::new(),
        remaining: MAX_DISCOVERY_ENTRIES,
    };
    // A caller may pass either the install or its _Data folder. The latter
    // is also useful when a player lacks its executable.
    discovery.visit(root, 0, Folder::Root, &mut dirs);
    discovery.files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    let files = discovery.files;
    let game_location = location(root, root);
    if files.is_empty() {
        scan.issue(&game_location, IssueKind::NoContainers);
        return 0;
    }

    let layout_cache = Arc::new(TypeTreeLayoutCache::default());
    let workers = workers.max(1);
    let mut scripts = Scripts::default();

    if workers == 1 {
        visit_serialized_serial(
            root,
            &files,
            scan,
            limits,
            |file, at, scan| {
                scripts.index(file, at, scan, limits.max_script_count);
            },
            false,
        );
        let mut managed = Managed::new(dirs.into_iter().map(|path| path.join("Managed")));
        visit_serialized_serial(
            root,
            &files,
            scan,
            limits,
            |file, at, scan| {
                scan.report.serialized_files += 1;
                scan_objects_serial(file, at, &scripts, &mut managed, &layout_cache, scan);
            },
            true,
        );
    } else {
        let root_arc = Arc::new(root.to_owned());
        let files_arc = Arc::new(files);
        let local_pool;
        let pool: Option<&rayon::ThreadPool> = if workers == default_workers() {
            shared_pool()
        } else {
            local_pool = rayon::ThreadPoolBuilder::new()
                .num_threads(workers)
                .thread_name(|idx| format!("rpgt-unity-test-{idx}"))
                .build()
                .ok();
            local_pool.as_ref()
        };
        if let Some(pool) = pool {
            run_pass1_parallel(
                pool,
                workers,
                &root_arc,
                &files_arc,
                limits,
                &mut scripts,
                scan,
            );
            let scripts = Arc::new(scripts);
            let managed = Arc::new(Mutex::new(Managed::new(
                dirs.into_iter().map(|path| path.join("Managed")),
            )));
            run_pass2_parallel(
                pool,
                workers,
                &root_arc,
                &files_arc,
                limits,
                &scripts,
                &managed,
                &layout_cache,
                scan,
            );
        } else {
            visit_serialized_serial(
                root,
                &files_arc,
                scan,
                limits,
                |file, at, scan| {
                    scripts.index(file, at, scan, limits.max_script_count);
                },
                false,
            );
            let mut managed = Managed::new(dirs.into_iter().map(|path| path.join("Managed")));
            visit_serialized_serial(
                root,
                &files_arc,
                scan,
                limits,
                |file, at, scan| {
                    scan.report.serialized_files += 1;
                    scan_objects_serial(file, at, &scripts, &mut managed, &layout_cache, scan);
                },
                true,
            );
        }
    }

    if scan.report.serialized_files == 0 && scan.report.issues.is_empty() {
        scan.issue(&game_location, IssueKind::NoContainers);
    }

    #[cfg(test)]
    {
        layout_cache.build_count()
    }
    #[cfg(not(test))]
    {
        0
    }
}

pub(super) fn input_stamp(root: &Path) -> io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut scan = Scan {
        options: super::Options {
            source_locale: None,
            locale_key: None,
            is_translatable: &|_| false,
        },
        cancelled: &|| false,
        lines: Default::default(),
        rejected: Default::default(),
        report: Default::default(),
        remaining: [0; 5],
        next_order: 0,
        staging: None,
    };
    let mut dirs = HashSet::new();
    let mut discovery = Discovery {
        root,
        scan: &mut scan,
        files: Vec::new(),
        remaining: MAX_DISCOVERY_ENTRIES,
    };
    discovery.visit(root, 0, Folder::Root, &mut dirs);
    let mut paths: Vec<_> = discovery
        .files
        .into_iter()
        .map(|candidate| candidate.path)
        .collect();
    for dir in dirs {
        let managed = dir.join("Managed");
        if let Ok(entries) = fs::read_dir(managed) {
            for entry in entries.take(MAX_DISCOVERY_ENTRIES) {
                let entry = entry?;
                let path = entry.path();
                if entry.file_type()?.is_file()
                    && path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
                {
                    paths.push(path);
                }
            }
        }
    }
    paths.sort_unstable();
    let mut hash = Sha256::new();
    // Re-extract snapshots made before origin groups were recorded.
    hash.update(b"translation sections and JSON numeric sentinels\0");
    for path in paths {
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .as_os_str()
            .as_encoded_bytes();
        let meta = fs::symlink_metadata(&path)?;
        let time = meta
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        hash.update(relative.len().to_le_bytes());
        hash.update(relative);
        hash.update(meta.len().to_le_bytes());
        hash.update(time.as_nanos().to_le_bytes());
    }
    Ok(format!("{:x}", hash.finalize()))
}

#[derive(Clone, Copy)]
enum Folder {
    Root,
    Data,
    Streaming,
}

pub(super) struct Candidate {
    pub path: PathBuf,
    pub bundle: bool,
}

struct Discovery<'a, 'b> {
    root: &'a Path,
    scan: &'a mut Scan<'b>,
    files: Vec<Candidate>,
    remaining: usize,
}

impl Discovery<'_, '_> {
    fn visit(&mut self, dir: &Path, depth: usize, folder: Folder, data: &mut HashSet<PathBuf>) {
        match folder {
            Folder::Root | Folder::Data => {
                data.insert(dir.to_owned());
            }
            Folder::Streaming => {}
        }
        let Ok(entries) = fs::read_dir(dir) else {
            self.scan.issue(&location(self.root, dir), IssueKind::Io);
            return;
        };
        for entry in entries {
            if (self.scan.cancelled)() {
                return;
            }
            if self.remaining == 0 || self.files.len() == MAX_CONTAINERS {
                self.scan.issue(&location(self.root, dir), IssueKind::Limit);
                return;
            }
            self.remaining -= 1;
            let Ok(entry) = entry else {
                self.scan.issue(&location(self.root, dir), IssueKind::Io);
                continue;
            };
            let path = entry.path();
            let relative = path.strip_prefix(self.root).unwrap_or(&path);
            if relative.as_os_str().len() > MAX_PATH_BYTES {
                self.scan.issue(&location(self.root, dir), IssueKind::Limit);
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                self.scan.issue(&location(self.root, &path), IssueKind::Io);
                continue;
            };
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if kind.is_dir() {
                let next = match folder {
                    Folder::Root if name.ends_with("_data") => Some(Folder::Data),
                    Folder::Root | Folder::Data if name == "streamingassets" => {
                        Some(Folder::Streaming)
                    }
                    Folder::Streaming => Some(Folder::Streaming),
                    _ => None,
                };
                if let Some(next) = next {
                    if depth == 16 {
                        self.scan
                            .issue(&location(self.root, &path), IssueKind::Limit);
                    } else {
                        self.visit(&path, depth + 1, next, data);
                    }
                }
            } else if kind.is_file() {
                let bundle = name == "data.unity3d"
                    || name.ends_with(".bundle")
                    || name.ends_with(".unity3d");
                if bundle || loose_candidate(&name) {
                    self.files.push(Candidate { path, bundle });
                } else if !resource_name(&name)
                    && (matches!(folder, Folder::Streaming) || possible_loose_name(&name))
                {
                    match Region::from_file(&path).and_then(|region| {
                        let bytes = header(&region)?;
                        Ok(if bytes.starts_with(b"UnityFS\0") {
                            Some(true)
                        } else if possible_loose_name(&name)
                            && is_serialized_file(&bytes, region.len())
                        {
                            Some(false)
                        } else {
                            None
                        })
                    }) {
                        Ok(Some(bundle)) => self.files.push(Candidate { path, bundle }),
                        Ok(None) => {}
                        Err(error) => self
                            .scan
                            .issue(&location(self.root, &path), error_kind(&error)),
                    }
                }
            }
        }
    }
}

fn loose_candidate(name: &str) -> bool {
    !resource_name(name)
        && !name.ends_with(".xml")
        && (name.ends_with(".assets")
            || name == "globalgamemanagers"
            || name.starts_with("globalgamemanagers.")
            || name.strip_prefix("level").is_some_and(|suffix| {
                !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit())
            }))
}

fn possible_loose_name(name: &str) -> bool {
    !name.ends_with(".xml") && (name.starts_with("globalgamemanagers") || name.starts_with("level"))
}

pub(super) fn resource_name(name: &str) -> bool {
    name.ends_with(".ress") || name.ends_with(".resource") || name.ends_with(".manifest")
}

pub(super) fn header(region: &Region) -> super::format::Result<Vec<u8>> {
    region.subregion(0, region.len().min(48))?.read_to_vec(48)
}

// Unity metadata decoding performs many adjacent single-word reads. Keep
// just one fixed page per open serialized file, including a lazy bundle entry.
const PAGE_BYTES: usize = 32 * 1024;

struct CachedRegion {
    inner: Region,
    page: Mutex<(Option<u64>, Box<[u8]>)>,
}

impl CachedRegion {
    fn wrap(inner: Region) -> super::format::Result<Region> {
        let len = inner.len();
        Region::new(
            Arc::new(Self {
                inner,
                page: Mutex::new((None, vec![0; PAGE_BYTES].into_boxed_slice())),
            }),
            0,
            len,
        )
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> io::Result<()> {
        self.inner
            .read_exact_at(offset, output)
            .map_err(|error| match error {
                Error::Io(error) => error,
                Error::InvalidData(_) => io::Error::from(io::ErrorKind::InvalidData),
                Error::Unsupported(_) => io::Error::from(io::ErrorKind::Unsupported),
            })
    }
}

impl ByteSource for CachedRegion {
    fn len(&self) -> u64 {
        self.inner.len()
    }

    fn read_exact_at(&self, offset: u64, output: &mut [u8]) -> io::Result<()> {
        let base = offset / PAGE_BYTES as u64 * PAGE_BYTES as u64;
        let start = (offset - base) as usize;
        if output.len() > PAGE_BYTES - start {
            return self.read_at(offset, output);
        }
        let page_len = (self.len().saturating_sub(base)).min(PAGE_BYTES as u64) as usize;
        if start + output.len() > page_len {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        let mut page = self
            .page
            .lock()
            .map_err(|_| io::Error::other("serialized region cache poisoned"))?;
        if page.0 != Some(base) {
            page.0 = None;
            self.read_at(base, &mut page.1[..page_len])?;
            page.0 = Some(base);
        }
        output.copy_from_slice(&page.1[start..start + output.len()]);
        Ok(())
    }
}

pub(super) fn open_serialized(
    region: Region,
    hint: Option<UnityVersion>,
) -> super::format::Result<SerializedFile> {
    SerializedFile::open_with_options(
        CachedRegion::wrap(region)?,
        SerializedOpenOptions {
            bundle_version_hint: hint,
            limits: SerializedParseLimits {
                maximum_metadata_bytes: 64 * MIB as u64,
                maximum_types: 40_000,
                maximum_objects: 750_000,
                maximum_script_types: 40_000,
                maximum_externals: 4096,
                maximum_reference_types: 10_000,
                maximum_type_tree_nodes: 20_000,
                maximum_total_type_tree_nodes: 350_000,
                maximum_type_tree_depth: 48,
                maximum_string_buffer_bytes: MIB,
                maximum_total_string_buffer_bytes: 12 * MIB,
                maximum_string_bytes: MAX_PATH_BYTES,
                maximum_materialized_metadata_string_bytes: 24 * MIB,
                maximum_resolved_type_tree_string_bytes: 24 * MIB,
                maximum_type_dependencies: 350_000,
            },
        },
    )
}

pub(super) fn open_bundle(region: &Region) -> super::format::Result<UnityFsBundle> {
    UnityFsBundle::open_with_limits(
        region,
        BundleParseLimits {
            max_blocks_info_size: 8 * MIB as u64,
            max_blocks: 150_000,
            max_entries: 8192,
            max_path_length: MAX_PATH_BYTES,
            max_compressed_block_size: 72 * MIB as u64,
            max_uncompressed_block_size: 64 * MIB as u64,
            max_lzma_memory_kib: 64 * 1024,
        },
    )
}

pub(super) fn visit_serialized_serial(
    root: &Path,
    candidates: &[Candidate],
    scan: &mut Scan<'_>,
    limits: ScanLimits,
    mut visit: impl FnMut(&SerializedFile, &Arc<FileLocation>, &mut Scan<'_>),
    report_errors: bool,
) {
    let mut remaining = limits.max_serialized_files;
    let mut remaining_entries = limits.max_bundle_entries;
    for candidate in candidates {
        if (scan.cancelled)() {
            return;
        }
        let at = location(root, &candidate.path);
        if remaining == 0 {
            if report_errors {
                scan.issue(&at, IssueKind::Limit);
            }
            break;
        }
        let result = Region::from_file(&candidate.path).and_then(|region| {
            let signature = header(&region)?;
            if signature.starts_with(b"UnityFS\0") {
                let bundle = open_bundle(&region)?;
                for (index, entry) in bundle.entries.iter().enumerate() {
                    if (scan.cancelled)() {
                        return Ok(());
                    }
                    if resource_name(&entry.path.to_ascii_lowercase()) {
                        continue;
                    }
                    if remaining_entries == 0 {
                        if report_errors {
                            scan.issue(&at, IssueKind::Limit);
                        }
                        break;
                    }
                    remaining_entries -= 1;
                    let entry_at = Arc::new(FileLocation {
                        file: at.file.clone(),
                        entry: Some(entry.path.clone()),
                    });
                    if remaining == 0 {
                        if report_errors {
                            scan.issue(&at, IssueKind::Limit);
                        }
                        return Ok(());
                    }
                    let result = bundle.entry_region(index).and_then(|region| {
                        if entry.flags & 4 == 0
                            && !is_serialized_file(&header(&region)?, region.len())
                        {
                            return Ok(());
                        }
                        remaining -= 1;
                        let file = open_serialized(region, Some(bundle.revision.clone()))?;
                        visit(&file, &entry_at, scan);
                        Ok(())
                    });
                    if let Err(error) = result {
                        if report_errors {
                            scan.issue(&entry_at, error_kind(&error));
                        }
                    }
                }
            } else if candidate.bundle {
                return Err(Error::unsupported("expected UnityFS"));
            } else {
                remaining -= 1;
                let file = open_serialized(region, None)?;
                visit(&file, &at, scan);
            }
            Ok(())
        });
        if let Err(error) = result {
            if report_errors {
                scan.issue(&at, error_kind(&error));
            }
        }
    }
}

pub(super) fn error_kind(error: &Error) -> IssueKind {
    match error {
        Error::Io(error) => match error.kind() {
            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => IssueKind::InvalidData,
            io::ErrorKind::Unsupported => IssueKind::Unsupported,
            _ => IssueKind::Io,
        },
        Error::InvalidData(message) if message.contains("limit") || message.contains("budget") => {
            IssueKind::Limit
        }
        Error::InvalidData(_) => IssueKind::InvalidData,
        Error::Unsupported(_) => IssueKind::Unsupported,
    }
}

#[derive(Default)]
pub(super) struct Scripts {
    files: HashMap<String, Vec<ScriptFile>>,
    count: usize,
}

struct ScriptFile {
    location: Arc<FileLocation>,
    by_id: HashMap<i64, MonoScript>,
}

fn basename(name: &str) -> &str {
    name.rsplit(['/', '\\']).next().unwrap_or(name)
}

pub(super) fn serialized_name(at: &FileLocation) -> Option<&str> {
    at.entry
        .as_deref()
        .map(basename)
        .or_else(|| at.file.file_name()?.to_str())
}

impl Scripts {
    pub(super) fn index(
        &mut self,
        file: &SerializedFile,
        at: &Arc<FileLocation>,
        scan: &mut Scan<'_>,
        max_script_count: usize,
    ) {
        let Some(name) = serialized_name(at) else {
            return;
        };
        let mut by_id = HashMap::new();
        for (index, object) in file.objects.iter().enumerate() {
            if object.class_id != MONO_SCRIPT_CLASS_ID {
                continue;
            }
            if self.count == max_script_count {
                scan.issue(at, IssueKind::Limit);
                break;
            }
            match read_mono_script(file, index, MONO_LIMITS) {
                Ok(script) => {
                    by_id.insert(object.path_id, script);
                    self.count += 1;
                }
                Err(error) => scan.issue(at, error_kind(&error)),
            }
        }
        if !by_id.is_empty() {
            self.files
                .entry(name.to_ascii_lowercase())
                .or_default()
                .push(ScriptFile {
                    location: at.clone(),
                    by_id,
                });
        }
    }

    fn merge_extracted(
        &mut self,
        at: &Arc<FileLocation>,
        extracted: ExtractedScripts,
        scan: &mut Scan<'_>,
        max_script_count: usize,
    ) {
        let Some(name) = serialized_name(at) else {
            return;
        };
        let mut by_id = HashMap::new();
        let mut hit_limit = false;
        for item in extracted.items {
            if self.count == max_script_count {
                scan.issue(at, IssueKind::Limit);
                hit_limit = true;
                break;
            }
            match item {
                Ok((path_id, script)) => {
                    by_id.insert(path_id, script);
                    self.count += 1;
                }
                Err(kind) => scan.issue(at, kind),
            }
        }
        if !hit_limit && extracted.hit_local_limit {
            scan.issue(at, IssueKind::Limit);
        }
        if !by_id.is_empty() {
            self.files
                .entry(name.to_ascii_lowercase())
                .or_default()
                .push(ScriptFile {
                    location: at.clone(),
                    by_id,
                });
        }
    }

    pub(super) fn resolve(
        &self,
        file: &SerializedFile,
        at: &FileLocation,
        reference: ObjectReference,
    ) -> Option<&MonoScript> {
        if reference.is_null() {
            return None;
        }
        if reference.file_id == 0 {
            let name = serialized_name(at)?.to_ascii_lowercase();
            return self
                .files
                .get(&name)?
                .iter()
                .find(|f| f.location.as_ref() == at)?
                .by_id
                .get(&reference.path_id);
        }
        let external = file
            .externals
            .get(usize::try_from(reference.file_id - 1).ok()?)?;
        let name = basename(&external.path).to_ascii_lowercase();
        let files = self.files.get(&name)?;
        // Prefer the same bundle or sibling data file. A path ID is only
        // meaningful inside the file it references.
        let nearby = |f: &&ScriptFile| {
            if at.entry.is_some() {
                f.location.file == at.file
            } else {
                f.location.entry.is_none() && f.location.file.parent() == at.file.parent()
            }
        };
        let mut nearby_files = files.iter().filter(nearby);
        let found = match (nearby_files.next(), nearby_files.next(), files.as_slice()) {
            (Some(found), None, _) | (None, None, [found]) => found,
            _ => return None,
        };
        found.by_id.get(&reference.path_id)
    }
}

pub(super) fn scan_objects_serial(
    file: &SerializedFile,
    at: &Arc<FileLocation>,
    scripts: &Scripts,
    managed: &mut Managed,
    layout_cache: &TypeTreeLayoutCache,
    scan: &mut Scan<'_>,
) {
    let mut file_cache = FileLayoutCache::new(layout_cache, file.types.len());
    for (index, object) in file.objects.iter().enumerate() {
        if (scan.cancelled)() {
            return;
        }
        if !matches!(object.class_id, TEXT_ASSET | MONO_BEHAVIOUR_CLASS_ID) {
            continue;
        }
        if object.byte_size > MAX_OBJECT_BYTES {
            scan.issue(at, IssueKind::Limit);
            continue;
        }
        let mut text = ObjectText {
            scan,
            file: at,
            id: object.path_id,
        };
        if object.class_id == TEXT_ASSET {
            match file.read_text_asset(index, MAX_TEXT_ASSET_BYTES) {
                Ok(asset) => text.text_asset(&asset.name, &asset.script),
                Err(error) => text.scan.issue(at, error_kind(&error)),
            }
            continue;
        }
        let tree = file.object_type_tree(index).ok();
        // The serialized type table can carry the script reference even if
        // the object payload is stripped; use it when the prefix is absent.
        let prefix = read_mono_behaviour_with_script_data(file, index, MONO_LIMITS);
        let reference = prefix
            .as_ref()
            .ok()
            .map(|(object, _)| object.script)
            .filter(|reference| !reference.is_null())
            .or_else(|| {
                let ty = file.types.get(object.serialized_type_index?)?;
                let index = object.script_type_index.unwrap_or(ty.script_type_index);
                let script = file.script_types.get(usize::try_from(index).ok()?)?;
                Some(ObjectReference {
                    file_id: script.local_serialized_file_index,
                    path_id: script.local_identifier_in_file,
                })
            });
        let script = reference.and_then(|reference| scripts.resolve(file, at, reference));
        let identity = script.map(|script| (script.namespace.as_str(), script.class_name.as_str()));
        if let Some((source, field)) = display_field(identity, tree) {
            let result = if tree.is_some() {
                file.read_type_tree_root_field_with_cache(
                    index,
                    field,
                    TREE_LIMITS,
                    &mut file_cache,
                )
                .map_err(|error| error_kind(&error))
            } else {
                match (script, prefix) {
                    (Some(script), Ok((_, region))) => managed
                        .read(script, region, file.header.endianness != 0, Some(field))
                        .map(Some),
                    (_, Err(error)) => Err(error_kind(&error)),
                    _ => Err(IssueKind::MissingScript),
                }
            };
            text.display(field, source, result);
            continue;
        }
        if let Some(tree) = tree {
            if !tree.nodes.iter().any(|node| {
                node.type_name == "string" && node.level > 0 && !technical_field(&node.field_name)
            }) {
                continue;
            }
            match file.read_type_tree_value_with_cache(index, TREE_LIMITS, &mut file_cache) {
                Ok(value) => text.script(&value, identity),
                Err(error) => text.scan.issue(at, error_kind(&error)),
            }
        } else if let Some(script) = script {
            match prefix {
                Ok((_, region)) => {
                    match managed.read(script, region, file.header.endianness != 0, None) {
                        Ok(value) => text.script(&value, identity),
                        Err(kind) => text.scan.issue(at, kind),
                    }
                }
                Err(error) => text.scan.issue(at, error_kind(&error)),
            }
        } else {
            let kind = prefix
                .as_ref()
                .err()
                .map_or(IssueKind::MissingScript, error_kind);
            text.scan.issue(at, kind);
        }
    }
}

pub(super) fn display_field(
    identity: Option<(&str, &str)>,
    tree: Option<&super::format::serialized::TypeTree>,
) -> Option<(Source, &'static str)> {
    let has = |field| {
        tree.is_some_and(|tree| {
            tree.nodes
                .iter()
                .any(|node| node.level == 1 && node.field_name == field)
        })
    };
    match identity {
        Some(("UnityEngine.UI", "Text")) => Some((Source::Ugui, "m_Text")),
        Some(("TMPro", "TextMeshPro" | "TextMeshProUGUI" | "TMP_Text")) => {
            Some((Source::TextMeshPro, "m_text"))
        }
        _ if has("m_Text") && has("m_FontData") => Some((Source::Ugui, "m_Text")),
        _ if has("m_text") && has("m_fontAsset") && has("m_fontSize") => {
            Some((Source::TextMeshPro, "m_text"))
        }
        _ => None,
    }
}
