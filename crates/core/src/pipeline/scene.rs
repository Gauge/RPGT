use crate::{
    cache::{location_key, TranslationCache},
    detect::Game,
    engine::mvmz::scenes::{ContextInfo, MessageRow, SceneIndex, Speaker},
    extract::{format_location, Extraction, Seg},
};
use anyhow::Result;
use std::collections::HashMap;

pub(crate) struct Line {
    pub source: String,
    pub file: String,
    pub path: Vec<Seg>,
    pub offset: Option<usize>,
    pub key: String,
    pub command: Option<(usize, usize)>,
    pub message_row: Option<MessageRow>,
    pub speaker: Option<Speaker>,
    pub name: bool,
    pub page: Option<usize>,
}

impl Line {
    pub fn answer<'a>(&self, cache: &'a TranslationCache) -> Option<&'a str> {
        cache.get_at(&self.file, &self.path, self.offset, &self.source)
    }

    pub fn location(&self) -> crate::activity::Location {
        crate::activity::Location {
            file: self.file.clone(),
            path: format_location(&self.path, self.command),
            script_offset: self.offset.filter(|_| self.command.is_none()),
        }
    }
}

pub(crate) struct Scene {
    pub kind: String,
    pub context: ContextInfo,
    pub lines: Vec<Line>,
}

pub(crate) fn assemble(game: &Game, ex: &Extraction<'_>) -> Result<Vec<Scene>> {
    Ok(assemble_from(ex, &groups(game, ex)?))
}

/// Every location's scene group, in extraction order. Reading them opens the
/// game's data files, so a play session keeps them with its scan.
pub(crate) fn groups(
    game: &Game,
    ex: &Extraction<'_>,
) -> Result<Vec<crate::engine::mvmz::scenes::Group>> {
    let mut index = SceneIndex::new(game)?;
    fields(ex)
        .map(|(file, path, ..)| index.classify(file, path))
        .collect()
}

#[allow(clippy::type_complexity)]
fn fields<'a>(
    ex: &'a Extraction<'_>,
) -> impl Iterator<
    Item = (
        &'a String,
        &'a Vec<Seg>,
        Option<usize>,
        Option<(usize, usize)>,
        &'a String,
    ),
> {
    ex.locations
        .iter()
        .map(|(file, path, source)| (file, path, None, None, source))
        .chain(ex.script_lits.iter().map(|lit| {
            (
                &lit.relfile,
                &lit.path,
                Some(lit.start),
                lit.command,
                &lit.value,
            )
        }))
}

/// Scenes from groups read earlier for the same extraction.
pub(crate) fn assemble_from(
    ex: &Extraction<'_>,
    groups: &[crate::engine::mvmz::scenes::Group],
) -> Vec<Scene> {
    let threads = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);
    assemble_from_with_threads(ex, groups, threads)
}

pub(crate) fn assemble_from_with_threads(
    ex: &Extraction<'_>,
    groups: &[crate::engine::mvmz::scenes::Group],
    threads: usize,
) -> Vec<Scene> {
    let workers = threads.clamp(1, 16);
    let items: Vec<_> = fields(ex).collect();
    let keys: Vec<String> = if workers <= 1 || items.len() < 1024 {
        items
            .iter()
            .map(|&(file, path, offset, ..)| location_key(file, path, offset))
            .collect()
    } else {
        let chunk_size = items.len().div_ceil(workers);
        let parts: Vec<Vec<String>> = std::thread::scope(|scope| {
            let handles: Vec<_> = items
                .chunks(chunk_size)
                .map(|chunk| {
                    scope.spawn(move || {
                        chunk
                            .iter()
                            .map(|&(file, path, offset, ..)| location_key(file, path, offset))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("scene location_key worker"))
                .collect()
        });
        let mut keys = Vec::with_capacity(items.len());
        for part in parts {
            keys.extend(part);
        }
        keys
    };
    let mut lookup = HashMap::new();
    let mut scenes = Vec::<Scene>::new();
    for (((file, path, offset, command, source), group), key) in
        items.into_iter().zip(groups.iter().cloned()).zip(keys)
    {
        let position = *lookup.entry(group.key).or_insert_with(|| {
            let position = scenes.len();
            scenes.push(Scene {
                kind: group.kind,
                context: group.context,
                lines: Vec::new(),
            });
            position
        });
        scenes[position].lines.push(Line {
            key,
            file: file.clone(),
            path: path.clone(),
            offset,
            source: source.clone(),
            command,
            message_row: group.message_row,
            speaker: group.speaker,
            name: group.name,
            page: group.page,
        });
    }
    // Literals were appended by the scanner. Put them back at their event's
    // command position using typed path segments so index 10 follows 9.
    if workers <= 1 || scenes.len() < 64 {
        for scene in &mut scenes {
            scene.lines.sort_by(|a, b| {
                a.file
                    .cmp(&b.file)
                    .then_with(|| a.path.cmp(&b.path))
                    .then(a.offset.cmp(&b.offset))
            });
        }
    } else {
        let chunk_size = scenes.len().div_ceil(workers);
        std::thread::scope(|scope| {
            for chunk in scenes.chunks_mut(chunk_size) {
                scope.spawn(move || {
                    for scene in chunk {
                        scene.lines.sort_by(|a, b| {
                            a.file
                                .cmp(&b.file)
                                .then_with(|| a.path.cmp(&b.path))
                                .then(a.offset.cmp(&b.offset))
                        });
                    }
                });
            }
        });
    }
    scenes
}
