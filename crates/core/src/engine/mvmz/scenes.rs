//! Read-only scene metadata for fields the MV/MZ scanner already approved.

use super::{
    data::{load_data_value_shared, SharedValue},
    plugins_meta, text_codes,
};
use crate::{detect::Game, extract::Seg};
use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    io::ErrorKind,
    path::Path,
};

#[derive(Clone, Debug, Default, Serialize)]
pub struct Speaker {
    pub name: Option<String>,
    pub actor_id: Option<usize>,
    pub face: Option<(String, u64)>,
}

#[derive(Clone, Default, Serialize)]
pub struct ContextInfo {
    pub map: Option<String>,
    pub branches: Vec<String>,
}

#[derive(Clone)]
pub struct Group {
    pub key: String,
    pub kind: String,
    pub context: ContextInfo,
    pub speaker: Option<Speaker>,
    pub name: bool,
    pub command_code: Option<u64>,
    pub(crate) message_row: Option<MessageRow>,
    pub page: Option<usize>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct MessageRow {
    pub(crate) start: usize,
    pub(crate) first: bool,
    pub(crate) more_text: bool,
}

struct Command {
    code: u64,
    group: usize,
    branches: Vec<String>,
    cues: Cues,
    name: bool,
    message_row: Option<MessageRow>,
}

pub struct SceneIndex<'a> {
    game: &'a Game,
    file: String,
    data: Option<SharedValue>,
    maps: SharedValue,
    portraits: Portraits,
    common: CommonStaging,
    lists: HashMap<String, Vec<Command>>,
    csv: super::datafiles::Scenes,
    plugins: SpeakerPlugins,
}

fn optional_data(game: &Game, file: &str) -> Result<SharedValue> {
    let path = game.path.join(&game.data_base).join(file);
    match load_data_value_shared(&path) {
        Ok(value) => Ok(value),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == ErrorKind::NotFound) =>
        {
            Ok(SharedValue::Null)
        }
        Err(error) => Err(error).with_context(|| format!("Reading {}", path.display())),
    }
}

fn optional_database(game: &Game, stem: &str) -> Result<SharedValue> {
    let data = optional_data(game, &format!("{stem}.json"))?;
    if data.is_null() && matches!(game.engine, crate::engine::EngineKind::Mv) {
        return optional_data(game, &format!("{stem}.js"));
    }
    Ok(data)
}

fn at<'a>(mut value: &'a Value, path: &[Seg]) -> Option<&'a Value> {
    for seg in path {
        value = match seg {
            Seg::Idx(i) => value.get(*i)?,
            Seg::Key(key) => value.get(key)?,
            Seg::Json | Seg::Word(_) | Seg::CommentTag(..) => return None,
        };
    }
    Some(value)
}

fn actor_code(text: &str) -> Option<(usize, &str)> {
    // The MV/MZ convertEscapeCharacters actor-name substitution.
    let text = text.trim_start();
    if !text.starts_with("\\N[") && !text.starts_with("\\n[") {
        return None;
    }
    let (id, rest) = text[3..].split_once(']')?;
    Some((id.parse().ok()?, rest.trim_start()))
}

pub(crate) struct Actor {
    pub id: usize,
    pub name: String,
    pub nickname: String,
    pub profile: String,
}

pub(crate) fn actors(game: &Game) -> Result<Vec<Actor>> {
    let data = optional_database(game, "Actors")?;
    Ok(data
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(id, actor)| {
            Some(Actor {
                id,
                name: speaker_name(&actor["name"])?,
                nickname: speaker_name(&actor["nickname"]).unwrap_or_default(),
                profile: speaker_name(&actor["profile"]).unwrap_or_default(),
            })
        })
        .collect())
}

type Face = (String, u64);

fn actors_by_face(actors: &Value) -> HashMap<Face, Option<usize>> {
    let mut by_face = HashMap::new();
    if let Some(actors) = actors.as_array() {
        for (id, actor) in actors.iter().enumerate() {
            if let (Some(face), Some(index)) = (
                actor["faceName"].as_str().filter(|face| !face.is_empty()),
                actor["faceIndex"].as_u64(),
            ) {
                by_face
                    .entry((face.to_owned(), index))
                    .and_modify(|id| *id = None)
                    .or_insert(Some(id));
            }
        }
    }
    by_face
}

fn speaker_name(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}

#[derive(Default)]
struct SpeakerPlugins {
    commands: Vec<(
        String,
        std::collections::BTreeMap<String, plugins_meta::Command>,
    )>,
    dispatch: plugins_meta::Dispatch,
    portrait: Option<plugins_meta::PortraitSelector>,
    unresolved_getter: bool,
    name_boxes: bool,
}

impl SpeakerPlugins {
    fn load(game: &Game) -> Self {
        let js = super::layout::js_path(game, "");
        let mut result = Self {
            dispatch: plugins_meta::Dispatch::load(&js, game.engine.as_str()),
            name_boxes: text_codes::has_name_boxes(game),
            ..Self::default()
        };
        let mut getters = Vec::new();
        let mut custom_draw = false;
        for (entry, plugin) in super::scan::load_plugins(game).iter() {
            if !plugins_meta::enabled(entry) {
                continue;
            }
            let Some(plugin) = plugin.as_deref() else {
                continue;
            };
            getters.extend(plugin.portrait_getter());
            custom_draw |= plugin.changes_face_draw();
            if !plugin.meta.commands.is_empty() {
                result
                    .commands
                    .push((plugin.name.clone(), plugin.meta.commands.clone()));
            }
        }
        if !custom_draw && getters.len() == 1 {
            result.portrait = getters.pop().flatten();
            result.unresolved_getter = result.portrait.is_none();
        } else {
            result.unresolved_getter = !getters.is_empty();
        }
        result
    }

    fn named(&self, name: &str, command: &str, args: &Value, basename: bool) -> Option<Speaker> {
        fn basename_of(name: &str) -> &str {
            name.rsplit('/').next().unwrap_or(name)
        }
        let same_name = |plugin: &str| {
            if basename {
                basename_of(plugin) == basename_of(name)
            } else {
                plugin == name
            }
        };
        let mut plugins = self.commands.iter().filter(|(name, _)| same_name(name));
        let (_, commands) = plugins.next()?;
        if plugins.next().is_some() {
            return None;
        }
        let spec = commands.get(command)?;
        plugin_speaker(
            spec.args
                .iter()
                .map(|(key, field)| (key.as_str(), field, &args[key])),
        )
    }

    fn positional(&self, command: &str, args: &[Value]) -> Option<Speaker> {
        let mut specs = self
            .commands
            .iter()
            .filter_map(|(_, commands)| commands.get(command));
        let spec = specs.next()?;
        if specs.next().is_some() {
            return None;
        }
        plugin_speaker(spec.order.iter().enumerate().map(|(i, key)| {
            (
                key.as_str(),
                &spec.args[key],
                args.get(i).unwrap_or(&Value::Null),
            )
        }))
    }

    fn speaker(&self, code: u64, params: &Value) -> Option<Speaker> {
        match code {
            356 if self.dispatch.positional => {
                let mut words = params[0].as_str()?.split(' ');
                let command = words.next()?;
                let args: Vec<_> = words.map(Value::from).collect();
                self.positional(command, &args)
            }
            357 if self.dispatch.named || self.dispatch.named_basename => self.named(
                params[0].as_str()?,
                params[1].as_str()?,
                &params[3],
                self.dispatch.named_basename,
            ),
            355 => match plugins_meta::speaker_script(params[0].as_str()?)? {
                plugins_meta::SpeakerCall::Positional(command, args) => {
                    self.positional(&command, &args)
                }
                plugins_meta::SpeakerCall::Named(plugin, command, args) => {
                    self.named(&plugin, &command, &args, false)
                }
            },
            _ => None,
        }
    }

    fn name_box(&self, continuations: &[Value]) -> Option<Speaker> {
        if !self.name_boxes {
            return None;
        }
        let name_box = continuations
            .iter()
            .take_while(|command| command["code"] == 401)
            .filter_map(|command| command["parameters"][0].as_str())
            .flat_map(text_codes::name_boxes)
            .max_by_key(text_codes::NameBox::precedence)?;
        let name = if name_box.has_dynamic_text() {
            name_box.subject().map(str::to_owned)
        } else {
            Some(name_box.literal())
        };
        Some(Speaker {
            name,
            ..Speaker::default()
        })
    }
}

fn plugin_speaker<'a>(
    args: impl Iterator<Item = (&'a str, &'a plugins_meta::Field, &'a Value)>,
) -> Option<Speaker> {
    use plugins_meta::SpeakerRole;
    let mut speaker = Speaker::default();
    let mut face = None;
    let mut index = None;
    for (key, field, value) in args {
        let integer = || value.as_u64().or_else(|| value.as_str()?.parse().ok());
        match field.speaker_role(key) {
            Some(SpeakerRole::Name) => {
                if speaker.name.is_some() || speaker.actor_id.is_some() {
                    return None;
                }
                speaker.name = speaker_name(value);
            }
            Some(SpeakerRole::ActorId) => {
                if speaker.name.is_some() || speaker.actor_id.is_some() {
                    return None;
                }
                speaker.actor_id = integer().and_then(|id| usize::try_from(id).ok());
            }
            Some(SpeakerRole::FaceAsset) if face.is_none() => face = speaker_name(value),
            Some(SpeakerRole::FaceIndex) if index.is_none() => index = integer(),
            Some(SpeakerRole::FaceAsset | SpeakerRole::FaceIndex) => return None,
            None => {}
        }
    }
    speaker.face = face.zip(index);
    (speaker.name.is_some() || speaker.actor_id.is_some() || speaker.face.is_some())
        .then_some(speaker)
}

struct Portraits {
    actors: SharedValue,
    by_face: HashMap<Face, Option<usize>>,
    face_labels: HashMap<Face, Option<String>>,
    dynamic_faces: HashSet<Face>,
    picture_aliases: Vec<(usize, Vec<String>)>,
    picture_labels: HashMap<String, Option<String>>,
    mention_labels: HashMap<usize, Option<String>>,
}

#[derive(Clone, Default)]
struct Cues {
    explicit: Option<Speaker>,
    face: Option<Face>,
    pictures: std::sync::Arc<[String]>,
    mention: Option<usize>,
    unresolved: bool,
    dynamic: bool,
}

fn asset_tokens(asset: &str) -> Vec<String> {
    let stem = asset.rsplit(['/', '\\']).next().unwrap_or(asset);
    name_tokens(stem.strip_suffix(".png").unwrap_or(stem))
}

fn name_tokens(name: &str) -> Vec<String> {
    name.split(|ch: char| !ch.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn record_label<K: Eq + std::hash::Hash>(
    labels: &mut HashMap<K, Option<String>>,
    key: K,
    name: &str,
) {
    let name = name.trim();
    labels
        .entry(key)
        .and_modify(|existing| {
            if existing.as_deref() != Some(name) {
                *existing = None;
            }
        })
        .or_insert_with(|| Some(name.to_owned()));
}

impl Portraits {
    fn new(actors: impl Into<SharedValue>) -> Self {
        let actors = actors.into();
        let picture_aliases = actors
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .filter(|(_, actor)| speaker_name(&actor["name"]).is_some())
            .flat_map(|(id, actor)| {
                ["name", "nickname", "faceName"]
                    .into_iter()
                    .filter_map(move |key| {
                        let text = actor[key].as_str()?;
                        let tokens = if key == "faceName" {
                            asset_tokens(text)
                        } else {
                            name_tokens(text)
                        };
                        (!tokens.is_empty()).then_some((id, tokens))
                    })
            })
            .collect();
        Self {
            by_face: actors_by_face(&actors),
            actors,
            face_labels: HashMap::new(),
            dynamic_faces: HashSet::new(),
            picture_aliases,
            picture_labels: HashMap::new(),
            mention_labels: HashMap::new(),
        }
    }

    fn actor_name(&self, id: usize) -> Option<String> {
        speaker_name(&self.actors[id]["name"])
    }

    fn resolve(&self, mut speaker: Speaker) -> Option<Speaker> {
        let actor_id = speaker.actor_id.or_else(|| {
            let (id, rest) = actor_code(speaker.name.as_deref()?)?;
            rest.is_empty().then_some(id)
        });
        speaker.name = if let Some(id) = actor_id {
            self.actor_name(id)
        } else if let Some(name) = speaker.name {
            let display = crate::codes::display_text(&name);
            // An unresolved actor, party, or variable reference may point to
            // different characters at runtime.
            (!name.contains('\\') && crate::rpgmaker::has_letter(&display)).then_some(name)
        } else {
            None
        };
        speaker.actor_id = actor_id;
        speaker.name.is_some().then_some(speaker)
    }

    // Only authored identities can corroborate a fallback. Inferred names
    // never become evidence for another page.
    fn observe(&mut self, cues: &Cues) {
        if let Some(face) = &cues.face {
            if cues.dynamic {
                self.dynamic_faces.insert(face.clone());
            }
            if let Some(name) = cues.explicit.as_ref().and_then(|s| s.name.as_deref()) {
                record_label(&mut self.face_labels, face.clone(), name);
            }
        }
        let Some(name) = cues.explicit.as_ref().and_then(|s| s.name.as_deref()) else {
            return;
        };
        for picture in cues.pictures.iter() {
            record_label(&mut self.picture_labels, picture.clone(), name);
        }
        if let Some(id) = cues.mention {
            record_label(&mut self.mention_labels, id, name);
        }
    }

    fn ambiguous_face(&self, face: &Face) -> bool {
        self.dynamic_faces.contains(face)
            || self.by_face.get(face).is_some_and(Option::is_none)
            || self.face_labels.get(face).is_some_and(Option::is_none)
            || self
                .by_face
                .get(face)
                .copied()
                .flatten()
                .and_then(|id| self.actor_name(id))
                .zip(self.face_labels.get(face).and_then(Option::as_ref))
                .is_some_and(|(actor, label)| actor.trim() != label)
    }

    fn face_speaker(&self, face: &Face) -> Option<Speaker> {
        if self.ambiguous_face(face) {
            return None;
        }
        let id = self.by_face.get(face).copied().flatten();
        let actor = id.and_then(|id| self.actor_name(id));
        let label = self.face_labels.get(face).and_then(Option::as_ref);
        Some(Speaker {
            name: Some(actor.or_else(|| label.cloned())?),
            actor_id: id,
            face: Some(face.clone()),
        })
    }

    // An existing but ambiguous alias must not be rescued by one labeled use.
    fn picture_actor(&self, tokens: &[String]) -> Option<Option<usize>> {
        let mut candidates = self.picture_aliases.iter().filter_map(|(id, alias)| {
            tokens
                .windows(alias.len())
                .any(|part| part == alias)
                .then_some(*id)
        });
        let id = candidates.next()?;
        Some(candidates.all(|other| other == id).then_some(id))
    }

    fn picture_speaker(&self, asset: &str) -> Option<(String, Option<usize>)> {
        let tokens = asset_tokens(asset);
        let label = self.picture_labels.get(asset);
        if let Some(actor) = self.picture_actor(&tokens) {
            let id = actor?;
            let name = self.actor_name(id)?;
            let exact = self
                .picture_aliases
                .iter()
                .any(|(owner, alias)| *owner == id && *alias == tokens);
            let agreed = label.map_or(exact, |label| label.as_deref() == Some(name.trim()));
            return agreed.then_some((name, Some(id)));
        }
        let name = label?.as_ref()?;
        let alias = name_tokens(name);
        (!alias.is_empty() && tokens.windows(alias.len()).any(|tokens| tokens == alias))
            .then(|| (name.clone(), None))
    }

    fn speaker(&self, cues: &Cues) -> Option<Speaker> {
        if cues.explicit.is_some() {
            return cues.explicit.clone();
        }
        if cues.unresolved
            || cues.dynamic
            || cues
                .face
                .as_ref()
                .is_some_and(|face| self.ambiguous_face(face))
        {
            return None;
        }
        let face = cues.face.as_ref().and_then(|face| self.face_speaker(face));
        let pictures = cues
            .pictures
            .iter()
            .filter_map(|asset| self.picture_speaker(asset));
        let mention = cues.mention.and_then(|id| {
            let name = self.actor_name(id)?;
            (self.mention_labels.get(&id)?.as_deref() == Some(name.trim()))
                .then_some((name, Some(id)))
        });
        let mut candidates = face
            .into_iter()
            .filter_map(|s| Some((s.name?, s.actor_id)))
            .chain(pictures)
            .chain(mention);
        let (name, actor_id) = candidates.next()?;
        candidates
            .all(|(other, _)| other.trim() == name.trim())
            .then(|| Speaker {
                name: Some(name),
                actor_id,
                face: cues.face.clone(),
            })
    }
}

#[derive(Default)]
struct Staging {
    plugin: Option<Speaker>,
    portrait_value: Option<i64>,
    pictures: HashMap<u64, String>,
    dynamic: bool,
    controlled_picture: bool,
    common_portrait: bool,
}

impl Staging {
    fn portrait_assignment(
        &mut self,
        code: u64,
        params: &Value,
        selector: &plugins_meta::PortraitSelector,
    ) {
        let (Some(first), Some(last)) = (params[0].as_u64(), params[1].as_u64()) else {
            self.portrait_value = None;
            return;
        };
        if !(first..=last).contains(&selector.id) {
            return;
        }
        // MV 1.6.1/MZ 1.3.3 command121 uses 0 for ON. command122
        // uses operation 0 for assignment and operand type 0 for constants.
        self.portrait_value = match (code, params[2].as_u64(), params[3].as_u64()) {
            (121, Some(value @ 0..=1), _) => Some(i64::from(value == 0)),
            (122, Some(0), Some(0)) => params[4].as_i64(),
            _ => None,
        };
    }
}

// MV 1.6.1 and MZ 1.3.3 Game_Interpreter's switch/variable, wait,
// picture, screen effect and audio commands can stage the next message in
// the same conversation. An operand of type 4 in command122 evaluates JS.
fn presentation_command(command: &Value) -> bool {
    match command["code"].as_u64() {
        Some(121 | 123 | 224 | 225 | 230 | 231..=235 | 241..=251) => true,
        Some(122) => command["parameters"][3]
            .as_u64()
            .is_some_and(|operand| operand < 4),
        _ => false,
    }
}

// Resolve common events that only stage a conversation. Branches internal
// to these events do not branch the caller. An unknown command, a message,
// a transfer or a cyclic call keeps the common event as a scene boundary.
fn presentation_events(events: &Value) -> HashSet<usize> {
    let mut proven = HashSet::new();
    let lists: Vec<_> = events
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(id, event)| Some((id, event["list"].as_array()?)))
        .collect();
    loop {
        let next: Vec<_> = lists
            .iter()
            .filter(|(id, list)| {
                !proven.contains(id)
                    && list.iter().all(|command| match command["code"].as_u64() {
                        Some(0 | 411 | 412) => true,
                        Some(111) => command["parameters"][0]
                            .as_u64()
                            .is_some_and(|kind| kind != 12),
                        Some(117) => {
                            common_event_id(command).is_some_and(|id| proven.contains(&id))
                        }
                        _ => presentation_command(command),
                    })
            })
            .map(|(id, _)| *id)
            .collect();
        if next.is_empty() {
            return proven;
        }
        proven.extend(next);
    }
}

fn common_event_id(command: &Value) -> Option<usize> {
    usize::try_from(command["parameters"][0].as_u64()?).ok()
}

fn picture_operation(command: &Value) -> bool {
    matches!(command["code"].as_u64(), Some(231 | 232))
}

fn variable_condition(command: &Value) -> bool {
    command["code"] == 111 && matches!(command["parameters"][0].as_u64(), Some(0 | 1))
}

fn variable_branch(stack: &mut Vec<u64>, command: &Value, code: u64, indent: u64) -> bool {
    while stack
        .last()
        .is_some_and(|depth| *depth > indent || (*depth == indent && code != 411))
    {
        stack.pop();
    }
    if variable_condition(command) {
        stack.push(indent);
    }
    !stack.is_empty()
}

#[derive(Default)]
struct CommonStaging {
    presentation: HashSet<usize>,
    pictures: HashSet<usize>,
    dynamic: HashSet<usize>,
    portraits: HashSet<usize>,
}

impl CommonStaging {
    fn new(events: &Value, portraits: &Portraits) -> Self {
        let mut result = Self {
            presentation: presentation_events(events),
            ..Self::default()
        };
        loop {
            let old = (
                result.pictures.len(),
                result.dynamic.len(),
                result.portraits.len(),
            );
            for (id, event) in events.as_array().into_iter().flatten().enumerate() {
                let mut branches = Vec::new();
                for command in event["list"].as_array().into_iter().flatten() {
                    let code = command["code"].as_u64().unwrap_or_default();
                    let indent = command["indent"].as_u64().unwrap_or_default();
                    let conditional = variable_branch(&mut branches, command, code, indent);
                    let call = (code == 117).then(|| common_event_id(command)).flatten();
                    let picture = picture_operation(command);
                    if (code == 231
                        && command["parameters"][1].as_str().is_some_and(|asset| {
                            portraits
                                .picture_actor(&asset_tokens(asset))
                                .flatten()
                                .is_some()
                        }))
                        || call.is_some_and(|id| result.portraits.contains(&id))
                    {
                        result.portraits.insert(id);
                    }
                    if picture || call.is_some_and(|id| result.pictures.contains(&id)) {
                        result.pictures.insert(id);
                        if conditional
                            || (picture && command["parameters"][3] == 1)
                            || call.is_some_and(|id| result.dynamic.contains(&id))
                        {
                            result.dynamic.insert(id);
                        }
                    }
                }
            }
            if old
                == (
                    result.pictures.len(),
                    result.dynamic.len(),
                    result.portraits.len(),
                )
            {
                return result;
            }
        }
    }
}

fn commands(
    list: &[Value],
    portraits: &Portraits,
    common_event: bool,
    mz: bool,
    common: &CommonStaging,
    plugins: &SpeakerPlugins,
) -> Vec<Command> {
    let mut group = 0;
    let mut branch_stack: Vec<(u64, usize, String)> = Vec::new();
    let mut message = Cues::default();
    let mut conversation = false;
    let mut staging = Staging::default();
    let mut last_indent = 0;
    let mut variable_branches = Vec::new();
    let mut message_start = 0;
    list.iter()
        .enumerate()
        .map(|(index, command)| {
            // MV/MZ Game_Interpreter.command101 consumes 401 continuations and
            // can consume 102. command402/403 select a branch, and 404 ends it.
            let code = command["code"].as_u64().unwrap_or_default();
            let message_row = matches!(code, 401 | 405).then(|| {
                let embedded = |row: &Value| {
                    row["parameters"][0]
                        .as_str()
                        .is_some_and(|text| text.contains('\n'))
                };
                let standalone = embedded(command);
                let first = standalone
                    || index == 0
                    || list[index - 1]["code"] != code
                    || embedded(&list[index - 1]);
                if first {
                    message_start = index;
                }
                let more_text = first
                    && !standalone
                    && list[index + 1..]
                        .iter()
                        .take_while(|row| row["code"] == code && !embedded(row))
                        .filter_map(|row| row["parameters"][0].as_str())
                        .any(|text| !crate::codes::display_text(text).trim().is_empty());
                MessageRow {
                    start: message_start,
                    first,
                    more_text,
                }
            });
            let indent = command["indent"].as_u64().unwrap_or_default();
            let params = &command["parameters"];
            let conditional = variable_branch(&mut variable_branches, command, code, indent);
            if indent != last_indent {
                staging = Staging::default();
                last_indent = indent;
            }
            if let Some(selector) = &plugins.portrait {
                if (code == 121 && selector.switch) || (code == 122 && !selector.switch) {
                    staging.portrait_assignment(code, params, selector);
                }
            }
            let staged_common = (code == 117).then(|| common_event_id(command)).flatten();
            let dynamic_call = staged_common.is_some_and(|id| {
                common.dynamic.contains(&id) || (conditional && common.pictures.contains(&id))
            });
            let common_portrait = staged_common.is_some_and(|id| common.portraits.contains(&id));
            if staged_common.is_some_and(|id| common.pictures.contains(&id)) {
                staging.pictures.clear();
                staging.dynamic |= dynamic_call;
                staging.common_portrait |= common_portrait;
            }
            if picture_operation(command) {
                staging.controlled_picture |= conditional || params[3] == 1;
            }
            if matches!(code, 231 | 235) {
                if let Some(slot) = params[0].as_u64() {
                    staging.pictures.remove(&slot);
                    if let Some(asset) = speaker_name(&params[1]).filter(|_| code == 231) {
                        staging.pictures.insert(slot, asset);
                    }
                } else {
                    staging.pictures.clear();
                }
            }
            let plugin =
                if code == 355 && list.get(index + 1).is_some_and(|next| next["code"] == 655) {
                    None
                } else {
                    plugins.speaker(code, params)
                };
            let sets_speaker = plugin.is_some();
            if sets_speaker {
                staging.plugin = plugin;
            }
            while branch_stack.last().is_some_and(|entry| entry.0 >= indent) {
                branch_stack.pop();
                group = index;
                conversation = false;
                message = Cues::default();
            }
            if matches!(code, 402 | 403) {
                let label = speaker_name(&params[1]).unwrap_or_default();
                branch_stack.push((indent, index, label));
            }
            let is_dialogue = matches!(code, 101 | 102 | 401 | 105 | 405);
            if code == 101 {
                let name = mz.then(|| speaker_name(&params[4])).flatten();
                let face_index = params[1].as_u64().unwrap_or_default();
                let face = match &plugins.portrait {
                    Some(selector) => staging
                        .portrait_value
                        .map(|value| {
                            let asset = if value == selector.expected {
                                &selector.matched
                            } else {
                                &selector.otherwise
                            };
                            (asset.clone(), face_index)
                        })
                        .filter(|(asset, _)| !asset.is_empty()),
                    None if plugins.unresolved_getter => None,
                    None => speaker_name(&params[0]).map(|asset| (asset, face_index)),
                };
                let box_cue = plugins.name_box(&list[index + 1..]);
                let has_label = box_cue.is_some() || name.is_some();
                let plugin = staging.plugin.take();
                let face = face.or_else(|| plugin.as_ref()?.face.clone());
                let explicit = box_cue
                    .or_else(|| {
                        name.map(|name| Speaker {
                            name: Some(name),
                            ..Speaker::default()
                        })
                    })
                    .or(plugin)
                    .and_then(|cue| portraits.resolve(cue));
                let unresolved = has_label && explicit.is_none();
                let mut pictures: Vec<_> =
                    staging.pictures.drain().map(|(_, asset)| asset).collect();
                pictures.sort_unstable();
                pictures.dedup();
                // Inline pictures also stage scenery. Variable control only
                // disqualifies the face when an actor asset or positioned
                // message text ties the effect to the conversation.
                let dynamic = staging.common_portrait
                    || ((staging.dynamic || staging.controlled_picture)
                        && (pictures
                            .iter()
                            .any(|asset| portraits.picture_actor(&asset_tokens(asset)).is_some())
                            || list[index + 1..]
                                .iter()
                                .take_while(|command| command["code"] == 401)
                                .filter_map(|command| command["parameters"][0].as_str())
                                .flat_map(crate::codes::matches)
                                .any(|code| {
                                    crate::engine::text_codes().is_position(code.as_str())
                                })));
                message = Cues {
                    explicit,
                    face,
                    pictures: pictures.into(),
                    unresolved,
                    dynamic,
                    ..Cues::default()
                };
                if let Some(explicit) = &mut message.explicit {
                    explicit.face = explicit.face.take().or_else(|| message.face.clone());
                }
                staging = Staging::default();
            } else if !is_dialogue || code == 105 {
                message = Cues::default();
            }
            if is_dialogue && !conversation {
                group = index;
            }
            let staged = presentation_command(command)
                || (code == 117
                    && common_event_id(command)
                        .is_some_and(|id| common.presentation.contains(&id)));
            if code == 102 || (!staged && !sets_speaker && !is_dialogue) {
                staging = Staging {
                    dynamic: dynamic_call,
                    common_portrait,
                    ..Staging::default()
                };
            } else if code == 117 {
                staging.plugin = None;
                staging.portrait_value = None;
                staging.pictures.clear();
                staging.controlled_picture = false;
            }
            conversation = is_dialogue || (conversation && (staged || sets_speaker));
            let mut cues = if code != 102 {
                message.clone()
            } else {
                Cues::default()
            };
            if let Some((id, rest)) = params[0]
                .as_str()
                .filter(|_| code == 401)
                .and_then(actor_code)
            {
                if rest.starts_with([':', '：']) {
                    if let Some(name) = portraits.actor_name(id) {
                        cues.explicit = Some(Speaker {
                            name: Some(name),
                            actor_id: Some(id),
                            face: cues.face.clone(),
                        });
                    }
                } else {
                    cues.mention = Some(id);
                }
            }
            Command {
                code,
                group: branch_stack
                    .last()
                    .map(|entry| entry.1)
                    .unwrap_or(if common_event {
                        0
                    } else if is_dialogue {
                        group
                    } else {
                        index
                    }),
                branches: branch_stack.iter().map(|entry| entry.2.clone()).collect(),
                cues,
                name: code == 101,
                message_row,
            }
        })
        .collect()
}

impl<'a> SceneIndex<'a> {
    pub fn new(game: &'a Game) -> Result<Self> {
        let events = optional_database(game, "CommonEvents")?;
        let plugins = SpeakerPlugins::load(game);
        let mut portraits = Portraits::new(optional_database(game, "Actors")?);
        let common = CommonStaging::new(&events, &portraits);
        let csv = super::datafiles::scenes(game);
        for entry in csv.values().flat_map(|file| file.values()) {
            let cues = csv_cues(&portraits, entry);
            portraits.observe(&cues);
        }
        // Index corroboration before classifying any location. A later map
        // can disqualify a face used on the first map.
        let mut observe = |data: &Value, file_kind: &str| {
            for_event_lists(data, file_kind, |list| {
                for command in commands(
                    list,
                    &portraits,
                    file_kind == "CommonEvents",
                    matches!(game.engine, crate::engine::EngineKind::Mz),
                    &common,
                    &plugins,
                ) {
                    portraits.observe(&command.cues);
                }
            });
        };
        observe(&events, "CommonEvents");
        for file in super::layout::data_files(game) {
            let Some(file_kind) = Path::new(&file).file_stem().and_then(|name| name.to_str())
            else {
                continue;
            };
            if file_kind == "Troops"
                || file_kind
                    .strip_prefix("Map")
                    .is_some_and(|id| id.parse::<usize>().is_ok())
            {
                if let Ok(data) = load_data_value_shared(&super::layout::data_path(game, &file)) {
                    observe(&data, file_kind);
                }
            }
        }
        Ok(Self {
            game,
            maps: optional_database(game, "MapInfos")?,
            portraits,
            common,
            data: None,
            file: String::new(),
            lists: HashMap::new(),
            csv,
            plugins,
        })
    }

    pub fn classify(&mut self, file: &str, path: &[Seg]) -> Result<Group> {
        if let [Seg::Idx(row), Seg::Idx(column), Seg::Idx(line)] = path {
            if super::datafiles::is_data_file(file) {
                if let Some(entry) = self
                    .csv
                    .get(file)
                    .and_then(|entries| entries.get(&(*row, *column, *line)))
                {
                    let speaker = self.portraits.speaker(&csv_cues(&self.portraits, entry));
                    return Ok(Group {
                        key: format!("{file}/{row}/{column}/{}", entry.page),
                        kind: "Plugin dialogue".into(),
                        context: ContextInfo::default(),
                        speaker,
                        name: entry.name,
                        command_code: None,
                        message_row: None,
                        page: Some(entry.page),
                    });
                }
            }
        }
        let file_kind = Path::new(file)
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or(file);
        let leaf = path
            .iter()
            .rev()
            .find_map(|p| match p {
                Seg::Key(key) => Some(key.as_str()),
                Seg::Idx(_) | Seg::Json | Seg::Word(_) | Seg::CommentTag(..) => None,
            })
            .unwrap_or("text");
        let map_id = file_kind
            .strip_prefix("Map")
            .and_then(|id| id.parse::<usize>().ok());
        let name = matches!(
            (file_kind, leaf),
            ("Actors" | "Classes" | "Enemies" | "States", "name")
                | ("Items" | "Weapons" | "Armors" | "Skills", "name")
                | ("MapInfos", "name")
                | (_, "displayName")
        );
        if let Some((prefix, index)) = event_location(path) {
            if self.file != file {
                self.data = Some(optional_data(self.game, file)?);
                self.lists.clear();
                self.file = file.into();
            }
            let list_id = crate::cache::location_key(file, prefix, None);
            let info = self.lists.entry(list_id.clone()).or_insert_with(|| {
                self.data
                    .as_ref()
                    .and_then(|data| at(data, prefix))
                    .and_then(Value::as_array)
                    .map(|list| {
                        commands(
                            list,
                            &self.portraits,
                            file_kind == "CommonEvents",
                            matches!(self.game.engine, crate::engine::EngineKind::Mz),
                            &self.common,
                            &self.plugins,
                        )
                    })
                    .unwrap_or_default()
            });
            if let Some(command) = info.get(index) {
                let map = self
                    .data
                    .as_ref()
                    .and_then(|data| speaker_name(&data["displayName"]))
                    .or_else(|| map_id.and_then(|id| speaker_name(&self.maps[id]["name"])));
                let kind = if !command.branches.is_empty() {
                    "Choice branch"
                } else if file_kind == "CommonEvents" {
                    "Common event"
                } else {
                    "Conversation"
                };
                return Ok(Group {
                    key: format!("{list_id}/{}", command.group),
                    kind: kind.into(),
                    context: ContextInfo {
                        map,
                        branches: command.branches.clone(),
                    },
                    speaker: self.portraits.speaker(&command.cues),
                    name: command.name,
                    command_code: Some(command.code),
                    message_row: command.message_row.filter(|_| {
                        matches!(
                            self.game.engine,
                            crate::engine::EngineKind::Mv | crate::engine::EngineKind::Mz
                        ) && matches!(
                            &path[prefix.len()..],
                            [Seg::Idx(_), Seg::Key(_), Seg::Idx(0)]
                        )
                    }),
                    page: None,
                });
            }
        }
        Ok(Group {
            key: format!("{file_kind}/{leaf}"),
            kind: format!("{file_kind} · {leaf}"),
            context: ContextInfo::default(),
            speaker: None,
            name,
            command_code: None,
            message_row: None,
            page: None,
        })
    }
}

fn csv_cues(portraits: &Portraits, entry: &super::datafiles::Scene) -> Cues {
    let face = entry.speaker.face.clone();
    let explicit = portraits.resolve(Speaker {
        name: entry.speaker.name.clone(),
        face: face.clone(),
        actor_id: None,
    });
    let unresolved = entry.speaker.name.is_some() && explicit.is_none();
    Cues {
        explicit,
        face,
        unresolved,
        ..Cues::default()
    }
}

fn for_event_lists(data: &Value, file_kind: &str, mut visit: impl FnMut(&[Value])) {
    let entries = if file_kind.starts_with("Map") {
        &data["events"]
    } else {
        data
    };
    for event in entries.as_array().into_iter().flatten() {
        if file_kind == "CommonEvents" {
            if let Some(list) = event["list"].as_array() {
                visit(list);
            }
        } else {
            for page in event["pages"].as_array().into_iter().flatten() {
                if let Some(list) = page["list"].as_array() {
                    visit(list);
                }
            }
        }
    }
}

fn event_location(path: &[Seg]) -> Option<(&[Seg], usize)> {
    let param = path
        .iter()
        .position(|seg| matches!(seg, Seg::Key(name) if name == "parameters"))?;
    let (Seg::Idx(index), prefix) = path.get(..param)?.split_last()? else {
        return None;
    };
    Some((prefix, *index))
}

#[cfg(test)]
mod tests;
