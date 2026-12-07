//! Bounded parallel container and bundle-entry scanning with deterministic
//! ordered merging on the caller thread.

use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use super::super::format::bundle::UnityFsBundle;
use super::super::format::file_type::is_serialized_file;
use super::super::format::monobehaviour::{
    read_mono_behaviour_with_script_data, read_mono_script, MonoScript, ObjectReference,
    MONO_BEHAVIOUR_CLASS_ID, MONO_SCRIPT_CLASS_ID,
};
use super::super::format::serialized::SerializedFile;
use super::super::format::source::Region;
use super::super::format::type_tree::{FileLayoutCache, TypeTreeLayoutCache, TypeValue};
use super::super::managed::Managed;
use super::super::strings::{technical_field, ObjectText};
use super::super::{FileLocation, IssueKind, Scan, Source};
use super::{
    display_field, error_kind, header, location, open_bundle, open_serialized, resource_name,
    scan_objects_serial, serialized_name, visit_serialized_serial, Candidate, ScanLimits, Scripts,
    MAX_OBJECT_BYTES, MAX_TEXT_ASSET_BYTES, MONO_LIMITS, TEXT_ASSET, TREE_LIMITS,
};

pub(super) enum CandidateOutcome<T> {
    Error(IssueKind),
    Loose { open_result: Result<T, IssueKind> },
    Bundle { entries: Vec<BundleEntryOutcome<T>> },
}

pub(super) enum BundleEntryOutcome<T> {
    SkippedNonSerialized,
    ErrorBeforeOpen {
        at: Arc<FileLocation>,
        kind: IssueKind,
    },
    Serialized {
        at: Arc<FileLocation>,
        result: Result<T, IssueKind>,
    },
}

pub(super) struct ExtractedScripts {
    pub items: Vec<Result<(i64, MonoScript), IssueKind>>,
    pub hit_local_limit: bool,
}

/// Runs `total` indexed tasks on `pool` with at most `workers` tasks in flight
/// plus buffered outputs waiting to merge in deterministic order.
/// Keeps peak memory bounded and cancellation responsive on the caller thread.
fn run_ordered_parallel<T: Send + 'static>(
    pool: &rayon::ThreadPool,
    workers: usize,
    total: usize,
    cancelled: &dyn Fn() -> bool,
    cancel_flag: &Arc<AtomicBool>,
    mut submit: impl FnMut(usize, mpsc::Sender<(usize, T)>),
    mut merge: impl FnMut(usize, T) -> ControlFlow<()>,
) {
    if total == 0 {
        return;
    }
    let (tx, rx) = mpsc::channel::<(usize, T)>();
    let mut next_submit = 0usize;
    let mut next_merge = 0usize;
    let mut in_flight = 0usize;
    let mut ready: BTreeMap<usize, T> = BTreeMap::new();
    let window = workers.max(1);

    let mut stopped = false;
    while !stopped {
        if cancelled() {
            cancel_flag.store(true, Ordering::Relaxed);
            break;
        }
        while next_submit < total
            && in_flight + ready.len() < window
            && !cancel_flag.load(Ordering::Relaxed)
        {
            submit(next_submit, tx.clone());
            next_submit += 1;
            in_flight += 1;
        }
        if in_flight == 0 {
            break;
        }
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok((idx, out)) => {
                in_flight -= 1;
                ready.insert(idx, out);
                while let Ok((idx, out)) = rx.try_recv() {
                    in_flight -= 1;
                    ready.insert(idx, out);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        while let Some(out) = ready.remove(&next_merge) {
            if cancelled() {
                cancel_flag.store(true, Ordering::Relaxed);
                stopped = true;
                break;
            }
            if merge(next_merge, out).is_break() {
                cancel_flag.store(true, Ordering::Relaxed);
                stopped = true;
                break;
            }
            next_merge += 1;
        }
    }

    // Wait for any in-flight workers to observe `cancel_flag` and exit before
    // returning so no background task holds open file handles afterwards.
    cancel_flag.store(true, Ordering::Relaxed);
    drop(tx);
    while in_flight > 0 {
        if rx.recv().is_ok() {
            in_flight -= 1;
        } else {
            break;
        }
    }
    let _ = pool;
}

fn process_bundle_entry<T>(
    bundle: &UnityFsBundle,
    index: usize,
    at: &Arc<FileLocation>,
    extract: &impl Fn(&SerializedFile, &Arc<FileLocation>) -> T,
) -> BundleEntryOutcome<T> {
    let entry = &bundle.entries[index];
    let entry_at = Arc::new(FileLocation {
        file: at.file.clone(),
        entry: Some(entry.path.clone()),
    });
    let region = match bundle.entry_region(index) {
        Ok(region) => region,
        Err(error) => {
            return BundleEntryOutcome::ErrorBeforeOpen {
                at: entry_at,
                kind: error_kind(&error),
            };
        }
    };
    if entry.flags & 4 == 0 {
        match header(&region) {
            Ok(bytes) if !is_serialized_file(&bytes, region.len()) => {
                return BundleEntryOutcome::SkippedNonSerialized;
            }
            Ok(_) => {}
            Err(error) => {
                return BundleEntryOutcome::ErrorBeforeOpen {
                    at: entry_at,
                    kind: error_kind(&error),
                };
            }
        }
    }
    let result = open_serialized(region, Some(bundle.revision.clone()))
        .map(|file| extract(&file, &entry_at))
        .map_err(|error| error_kind(&error));
    BundleEntryOutcome::Serialized {
        at: entry_at,
        result,
    }
}

fn process_candidate<T>(
    root: &Path,
    candidate: &Candidate,
    limits: ScanLimits,
    cancel_flag: &AtomicBool,
    extract: impl Fn(&SerializedFile, &Arc<FileLocation>) -> T,
) -> CandidateOutcome<T> {
    if cancel_flag.load(Ordering::Relaxed) {
        return CandidateOutcome::Bundle {
            entries: Vec::new(),
        };
    }
    let at = location(root, &candidate.path);
    let region = match Region::from_file(&candidate.path) {
        Ok(region) => region,
        Err(error) => return CandidateOutcome::Error(error_kind(&error)),
    };
    let signature = match header(&region) {
        Ok(sig) => sig,
        Err(error) => return CandidateOutcome::Error(error_kind(&error)),
    };
    if signature.starts_with(b"UnityFS\0") {
        let bundle = match open_bundle(&region) {
            Ok(bundle) => bundle,
            Err(error) => return CandidateOutcome::Error(error_kind(&error)),
        };
        let mut entries = Vec::new();
        let mut local_entries = 0usize;
        let mut local_serialized = 0usize;
        for (index, entry) in bundle.entries.iter().enumerate() {
            if cancel_flag.load(Ordering::Relaxed) {
                break;
            }
            if resource_name(&entry.path.to_ascii_lowercase()) {
                continue;
            }
            if local_entries >= limits.max_bundle_entries
                || local_serialized >= limits.max_serialized_files
            {
                entries.push(BundleEntryOutcome::SkippedNonSerialized);
                break;
            }
            local_entries += 1;
            let outcome = process_bundle_entry(&bundle, index, &at, &extract);
            if matches!(outcome, BundleEntryOutcome::Serialized { .. }) {
                local_serialized += 1;
            }
            entries.push(outcome);
        }
        CandidateOutcome::Bundle { entries }
    } else if candidate.bundle {
        CandidateOutcome::Error(IssueKind::Unsupported)
    } else {
        let open_result = open_serialized(region, None)
            .map(|file| extract(&file, &at))
            .map_err(|error| error_kind(&error));
        CandidateOutcome::Loose { open_result }
    }
}

fn merge_candidate_outcome<T>(
    at: &Arc<FileLocation>,
    outcome: CandidateOutcome<T>,
    remaining: &mut usize,
    remaining_entries: &mut usize,
    report_errors: bool,
    scan: &mut Scan<'_>,
    mut on_serialized: impl FnMut(&Arc<FileLocation>, T, &mut Scan<'_>),
) -> ControlFlow<()> {
    if *remaining == 0 {
        if report_errors {
            scan.issue(at, IssueKind::Limit);
        }
        return ControlFlow::Break(());
    }
    match outcome {
        CandidateOutcome::Error(kind) => {
            if report_errors {
                scan.issue(at, kind);
            }
        }
        CandidateOutcome::Loose { open_result } => {
            *remaining -= 1;
            match open_result {
                Ok(payload) => on_serialized(at, payload, scan),
                Err(kind) => {
                    if report_errors {
                        scan.issue(at, kind);
                    }
                }
            }
        }
        CandidateOutcome::Bundle { entries } => {
            for entry in entries {
                if (scan.cancelled)() {
                    return ControlFlow::Break(());
                }
                if *remaining_entries == 0 {
                    if report_errors {
                        scan.issue(at, IssueKind::Limit);
                    }
                    break;
                }
                *remaining_entries -= 1;
                if *remaining == 0 {
                    if report_errors {
                        scan.issue(at, IssueKind::Limit);
                    }
                    break;
                }
                match entry {
                    BundleEntryOutcome::SkippedNonSerialized => {}
                    BundleEntryOutcome::ErrorBeforeOpen { at: entry_at, kind } => {
                        if report_errors {
                            scan.issue(&entry_at, kind);
                        }
                    }
                    BundleEntryOutcome::Serialized {
                        at: entry_at,
                        result,
                    } => {
                        *remaining -= 1;
                        match result {
                            Ok(payload) => on_serialized(&entry_at, payload, scan),
                            Err(kind) => {
                                if report_errors {
                                    scan.issue(&entry_at, kind);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    ControlFlow::Continue(())
}

/// Parallelises a single multi-entry UnityFS bundle (such as `data.unity3d`)
/// across its entries when there is only one container candidate.
#[allow(clippy::too_many_arguments)]
fn run_single_bundle_parallel<T: Send + 'static>(
    pool: &rayon::ThreadPool,
    workers: usize,
    root: &Path,
    candidate: &Candidate,
    limits: ScanLimits,
    report_errors: bool,
    scan: &mut Scan<'_>,
    extract: impl Fn(&SerializedFile, &Arc<FileLocation>) -> T + Send + Sync + 'static,
    mut on_serialized: impl FnMut(&Arc<FileLocation>, T, &mut Scan<'_>),
) -> bool {
    let at = location(root, &candidate.path);
    let Ok(region) = Region::from_file(&candidate.path) else {
        return false;
    };
    let Ok(signature) = header(&region) else {
        return false;
    };
    if !signature.starts_with(b"UnityFS\0") {
        return false;
    }
    let Ok(bundle) = open_bundle(&region) else {
        return false;
    };
    let entry_indices: Vec<usize> = bundle
        .entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| !resource_name(&entry.path.to_ascii_lowercase()))
        .map(|(index, _)| index)
        .collect();
    if entry_indices.len() <= 1 {
        return false;
    }
    let bundle = Arc::new(bundle);
    let extract = Arc::new(extract);
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let mut remaining = limits.max_serialized_files;
    let mut remaining_entries = limits.max_bundle_entries;
    let cancelled = scan.cancelled;

    run_ordered_parallel(
        pool,
        workers,
        entry_indices.len(),
        cancelled,
        &cancel_flag,
        |pos, tx| {
            let entry_index = entry_indices[pos];
            let bundle = Arc::clone(&bundle);
            let at = Arc::clone(&at);
            let extract = Arc::clone(&extract);
            let cancel_flag = Arc::clone(&cancel_flag);
            pool.spawn(move || {
                let out = if cancel_flag.load(Ordering::Relaxed) {
                    BundleEntryOutcome::SkippedNonSerialized
                } else {
                    process_bundle_entry(&bundle, entry_index, &at, extract.as_ref())
                };
                let _ = tx.send((pos, out));
            });
        },
        |_pos, entry| {
            if remaining_entries == 0 {
                if report_errors {
                    scan.issue(&at, IssueKind::Limit);
                }
                return ControlFlow::Break(());
            }
            remaining_entries -= 1;
            if remaining == 0 {
                if report_errors {
                    scan.issue(&at, IssueKind::Limit);
                }
                return ControlFlow::Break(());
            }
            match entry {
                BundleEntryOutcome::SkippedNonSerialized => {}
                BundleEntryOutcome::ErrorBeforeOpen { at: entry_at, kind } => {
                    if report_errors {
                        scan.issue(&entry_at, kind);
                    }
                }
                BundleEntryOutcome::Serialized {
                    at: entry_at,
                    result,
                } => {
                    remaining -= 1;
                    match result {
                        Ok(payload) => on_serialized(&entry_at, payload, scan),
                        Err(kind) => {
                            if report_errors {
                                scan.issue(&entry_at, kind);
                            }
                        }
                    }
                }
            }
            ControlFlow::Continue(())
        },
    );
    true
}

fn extract_scripts_from_file(
    file: &SerializedFile,
    at: &FileLocation,
    max_scripts: usize,
    cancel_flag: &AtomicBool,
) -> ExtractedScripts {
    if serialized_name(at).is_none() {
        return ExtractedScripts {
            items: Vec::new(),
            hit_local_limit: false,
        };
    }
    let mut items = Vec::new();
    let mut ok_count = 0usize;
    let mut hit_local_limit = false;
    for (index, object) in file.objects.iter().enumerate() {
        if cancel_flag.load(Ordering::Relaxed) {
            break;
        }
        if object.class_id != MONO_SCRIPT_CLASS_ID {
            continue;
        }
        if ok_count == max_scripts {
            hit_local_limit = true;
            break;
        }
        match read_mono_script(file, index, MONO_LIMITS) {
            Ok(script) => {
                items.push(Ok((object.path_id, script)));
                ok_count += 1;
            }
            Err(error) => items.push(Err(error_kind(&error))),
        }
    }
    ExtractedScripts {
        items,
        hit_local_limit,
    }
}

pub(super) fn run_pass1_parallel(
    pool: &rayon::ThreadPool,
    workers: usize,
    root: &Arc<PathBuf>,
    candidates: &Arc<Vec<Candidate>>,
    limits: ScanLimits,
    scripts: &mut Scripts,
    scan: &mut Scan<'_>,
) {
    if candidates.len() == 1 {
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cf = Arc::clone(&cancel_flag);
        let handled = run_single_bundle_parallel(
            pool,
            workers,
            root,
            &candidates[0],
            limits,
            false,
            scan,
            move |file, at| extract_scripts_from_file(file, at, limits.max_script_count, &cf),
            |at, extracted, scan| {
                scripts.merge_extracted(at, extracted, scan, limits.max_script_count);
            },
        );
        if handled {
            return;
        }
        visit_serialized_serial(
            root,
            candidates,
            scan,
            limits,
            |file, at, scan| {
                scripts.index(file, at, scan, limits.max_script_count);
            },
            false,
        );
        return;
    }

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let mut remaining = limits.max_serialized_files;
    let mut remaining_entries = limits.max_bundle_entries;
    let cancelled = scan.cancelled;

    run_ordered_parallel(
        pool,
        workers,
        candidates.len(),
        cancelled,
        &cancel_flag,
        |idx, tx| {
            let root = Arc::clone(root);
            let candidates = Arc::clone(candidates);
            let cancel_flag = Arc::clone(&cancel_flag);
            pool.spawn(move || {
                let out =
                    process_candidate(&root, &candidates[idx], limits, &cancel_flag, |f, at| {
                        extract_scripts_from_file(f, at, limits.max_script_count, &cancel_flag)
                    });
                let _ = tx.send((idx, out));
            });
        },
        |idx, outcome| {
            let at = location(root, &candidates[idx].path);
            merge_candidate_outcome(
                &at,
                outcome,
                &mut remaining,
                &mut remaining_entries,
                false,
                scan,
                |entry_at, extracted, scan| {
                    scripts.merge_extracted(entry_at, extracted, scan, limits.max_script_count);
                },
            )
        },
    );
}

enum DecodedObject {
    Issue(IssueKind),
    TextAsset {
        path_id: i64,
        name: String,
        script: Vec<u8>,
    },
    Display {
        path_id: i64,
        field: &'static str,
        source: Source,
        result: Result<Option<TypeValue>, IssueKind>,
    },
    Script {
        path_id: i64,
        value: TypeValue,
        identity: Option<(String, String)>,
    },
}

fn can_hold_text(value: &TypeValue) -> bool {
    matches!(
        value,
        TypeValue::String(_) | TypeValue::Object(_) | TypeValue::Array(_) | TypeValue::Map(_)
    )
}

/// Drops heavy binary/numeric payloads (`ByteArray`, purely numeric `Array`s)
/// that `strings.rs` never inspects, without altering any array or map indices
/// that lead to strings.
fn prune_type_value(value: &mut TypeValue, keep_zero_scalars: bool) {
    match value {
        TypeValue::ByteArray { bytes, .. } => {
            *bytes = Vec::new();
        }
        TypeValue::Array(items) => {
            let has_useful = items.iter().any(|item| {
                can_hold_text(item)
                    || (keep_zero_scalars
                        && matches!(item, TypeValue::Signed(0) | TypeValue::Unsigned(0)))
            });
            if !has_useful {
                *items = Vec::new();
            } else {
                for item in items {
                    prune_type_value(item, keep_zero_scalars);
                }
            }
        }
        TypeValue::Object(fields) => {
            for field in fields {
                prune_type_value(&mut field.value, keep_zero_scalars);
            }
        }
        TypeValue::Map(entries) => {
            let has_useful = entries.iter().any(|entry| can_hold_text(&entry.value));
            if !has_useful {
                *entries = Vec::new();
            } else {
                for entry in entries {
                    prune_type_value(&mut entry.value, keep_zero_scalars);
                }
            }
        }
        _ => {}
    }
}

fn decode_objects_from_file(
    file: &SerializedFile,
    at: &FileLocation,
    scripts: &Scripts,
    managed: &Mutex<Managed>,
    layout_cache: &TypeTreeLayoutCache,
    cancel_flag: &AtomicBool,
) -> Vec<DecodedObject> {
    let mut file_cache = FileLayoutCache::new(layout_cache, file.types.len());
    let mut items = Vec::new();
    for (index, object) in file.objects.iter().enumerate() {
        if cancel_flag.load(Ordering::Relaxed) {
            break;
        }
        if !matches!(object.class_id, TEXT_ASSET | MONO_BEHAVIOUR_CLASS_ID) {
            continue;
        }
        if object.byte_size > MAX_OBJECT_BYTES {
            items.push(DecodedObject::Issue(IssueKind::Limit));
            continue;
        }
        if object.class_id == TEXT_ASSET {
            match file.read_text_asset(index, MAX_TEXT_ASSET_BYTES) {
                Ok(asset) => items.push(DecodedObject::TextAsset {
                    path_id: object.path_id,
                    name: asset.name,
                    script: asset.script,
                }),
                Err(error) => items.push(DecodedObject::Issue(error_kind(&error))),
            }
            continue;
        }
        let tree = file.object_type_tree(index).ok();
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
                    (Some(script), Ok((_, region))) => Managed::read_locked(
                        managed,
                        script,
                        region,
                        file.header.endianness != 0,
                        Some(field),
                    )
                    .map(Some),
                    (_, Err(error)) => Err(error_kind(&error)),
                    _ => Err(IssueKind::MissingScript),
                }
            };
            items.push(DecodedObject::Display {
                path_id: object.path_id,
                field,
                source,
                result,
            });
            continue;
        }
        if let Some(tree) = tree {
            if !tree.nodes.iter().any(|node| {
                node.type_name == "string" && node.level > 0 && !technical_field(&node.field_name)
            }) {
                continue;
            }
            match file.read_type_tree_value_with_cache(index, TREE_LIMITS, &mut file_cache) {
                Ok(mut value) => {
                    prune_type_value(&mut value, true);
                    items.push(DecodedObject::Script {
                        path_id: object.path_id,
                        value,
                        identity: identity.map(|(ns, cls)| (ns.to_owned(), cls.to_owned())),
                    });
                }
                Err(error) => items.push(DecodedObject::Issue(error_kind(&error))),
            }
        } else if let Some(script) = script {
            match prefix {
                Ok((_, region)) => match Managed::read_locked(
                    managed,
                    script,
                    region,
                    file.header.endianness != 0,
                    None,
                ) {
                    Ok(mut value) => {
                        prune_type_value(&mut value, true);
                        items.push(DecodedObject::Script {
                            path_id: object.path_id,
                            value,
                            identity: identity.map(|(ns, cls)| (ns.to_owned(), cls.to_owned())),
                        });
                    }
                    Err(kind) => items.push(DecodedObject::Issue(kind)),
                },
                Err(error) => items.push(DecodedObject::Issue(error_kind(&error))),
            }
        } else {
            let kind = prefix
                .as_ref()
                .err()
                .map_or(IssueKind::MissingScript, error_kind);
            items.push(DecodedObject::Issue(kind));
        }
    }
    items
}

fn apply_decoded_objects(at: &Arc<FileLocation>, items: Vec<DecodedObject>, scan: &mut Scan<'_>) {
    scan.report.serialized_files += 1;
    for item in items {
        if (scan.cancelled)() {
            return;
        }
        match item {
            DecodedObject::Issue(kind) => scan.issue(at, kind),
            DecodedObject::TextAsset {
                path_id,
                name,
                script,
            } => {
                let mut text = ObjectText {
                    scan,
                    file: at,
                    id: path_id,
                };
                text.text_asset(&name, &script);
            }
            DecodedObject::Display {
                path_id,
                field,
                source,
                result,
            } => {
                let mut text = ObjectText {
                    scan,
                    file: at,
                    id: path_id,
                };
                text.display(field, source, result);
            }
            DecodedObject::Script {
                path_id,
                value,
                identity,
            } => {
                let mut text = ObjectText {
                    scan,
                    file: at,
                    id: path_id,
                };
                let id_ref = identity
                    .as_ref()
                    .map(|(ns, cls)| (ns.as_str(), cls.as_str()));
                text.script(&value, id_ref);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_pass2_parallel(
    pool: &rayon::ThreadPool,
    workers: usize,
    root: &Arc<PathBuf>,
    candidates: &Arc<Vec<Candidate>>,
    limits: ScanLimits,
    scripts: &Arc<Scripts>,
    managed: &Arc<Mutex<Managed>>,
    layout_cache: &Arc<TypeTreeLayoutCache>,
    scan: &mut Scan<'_>,
) {
    if candidates.len() == 1 {
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cf = Arc::clone(&cancel_flag);
        let scripts_c = Arc::clone(scripts);
        let managed_c = Arc::clone(managed);
        let layout_c = Arc::clone(layout_cache);
        let handled = run_single_bundle_parallel(
            pool,
            workers,
            root,
            &candidates[0],
            limits,
            true,
            scan,
            move |file, at| {
                decode_objects_from_file(file, at, &scripts_c, &managed_c, &layout_c, &cf)
            },
            |at, items, scan| {
                apply_decoded_objects(at, items, scan);
            },
        );
        if handled {
            return;
        }
        let mut managed_guard = managed.lock().expect("managed mutex poisoned");
        visit_serialized_serial(
            root,
            candidates,
            scan,
            limits,
            |file, at, scan| {
                scan.report.serialized_files += 1;
                scan_objects_serial(file, at, scripts, &mut managed_guard, layout_cache, scan);
            },
            true,
        );
        return;
    }

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let mut remaining = limits.max_serialized_files;
    let mut remaining_entries = limits.max_bundle_entries;
    let cancelled = scan.cancelled;

    run_ordered_parallel(
        pool,
        workers,
        candidates.len(),
        cancelled,
        &cancel_flag,
        |idx, tx| {
            let root = Arc::clone(root);
            let candidates = Arc::clone(candidates);
            let scripts = Arc::clone(scripts);
            let managed = Arc::clone(managed);
            let layout_cache = Arc::clone(layout_cache);
            let cancel_flag = Arc::clone(&cancel_flag);
            pool.spawn(move || {
                let out =
                    process_candidate(&root, &candidates[idx], limits, &cancel_flag, |f, at| {
                        decode_objects_from_file(
                            f,
                            at,
                            &scripts,
                            &managed,
                            &layout_cache,
                            &cancel_flag,
                        )
                    });
                let _ = tx.send((idx, out));
            });
        },
        |idx, outcome| {
            let at = location(root, &candidates[idx].path);
            merge_candidate_outcome(
                &at,
                outcome,
                &mut remaining,
                &mut remaining_entries,
                true,
                scan,
                |entry_at, items, scan| {
                    apply_decoded_objects(entry_at, items, scan);
                },
            )
        },
    );
}
