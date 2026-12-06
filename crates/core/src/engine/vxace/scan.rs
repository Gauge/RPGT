//! What VX Ace shows on screen, by data file. Every field here is one the
//! stock RGSS3 scripts draw; anything else (notes, file names, editor names,
//! Ruby in Script commands) is never offered.

use super::marshal::{Doc, Id};
use crate::detect::Game;
use crate::extract::{Extraction, Seg};
use std::collections::BTreeMap;

pub(super) struct Scan;

fn is_map(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower
        .strip_prefix("map")
        .and_then(|rest| rest.strip_suffix(".rvdata2"))
        .is_some_and(|digits| !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()))
}

/// Database records and the fields of each the stock windows draw.
fn database_fields(name: &str) -> &'static [&'static str] {
    match name.to_ascii_lowercase().as_str() {
        "actors.rvdata2" => &["name", "nickname", "description"],
        "classes.rvdata2" | "enemies.rvdata2" => &["name"],
        "armors.rvdata2" | "items.rvdata2" | "weapons.rvdata2" => &["name", "description"],
        "skills.rvdata2" => &["name", "description", "message1", "message2"],
        "states.rvdata2" => &["name", "message1", "message2", "message3", "message4"],
        _ => &[],
    }
}

pub(super) fn wanted(name: &str) -> bool {
    is_map(name)
        || !database_fields(name).is_empty()
        || ["commonevents.rvdata2", "troops.rvdata2", "system.rvdata2"]
            .contains(&name.to_ascii_lowercase().as_str())
}

/// The kind of text at one location, for reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Category {
    Message,
    Choice,
    ScrollText,
    ActorRename,
    Database,
    SystemTerm,
    MapName,
}

impl Category {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Category::Message => "messages (401)",
            Category::Choice => "choices (102)",
            Category::ScrollText => "scroll text (405)",
            Category::ActorRename => "name changes (320/324)",
            Category::Database => "database names and descriptions",
            Category::SystemTerm => "system terms",
            Category::MapName => "map display names",
        }
    }
}

struct Walk<'a, 'x> {
    doc: &'a Doc,
    file: &'a str,
    ex: &'a mut Extraction<'x>,
    categories: Option<&'a mut BTreeMap<Category, usize>>,
}

impl Walk<'_, '_> {
    fn offer(&mut self, path: &[Seg], id: Id, category: Category, prose: bool) {
        let Some(text) = self.doc.str(id) else {
            return;
        };
        let before = self.ex.total();
        if prose {
            self.ex.add_proven_when(
                self.file,
                path,
                text,
                crate::engine::mvmz::is_prose_with_quotes,
            );
        } else {
            self.ex.add_proven(self.file, path, text);
        }
        if self.ex.total() > before {
            if let Some(categories) = self.categories.as_deref_mut() {
                *categories.entry(category).or_default() += 1;
            }
        }
    }

    /// One event command list: the stock Game_Interpreter's text commands.
    fn commands(&mut self, list: Id, path: &mut Vec<Seg>) {
        let doc = self.doc;
        for (index, &command) in doc.items(list).iter().enumerate() {
            let Some(code) = doc.field(command, "code").and_then(|c| doc.int(c)) else {
                continue;
            };
            let Some(parameters) = doc.field(command, "parameters") else {
                continue;
            };
            let parameters = doc.items(parameters);
            path.extend([Seg::Idx(index), Seg::Key("parameters".into())]);
            match code {
                401 | 405 => {
                    if let Some(&line) = parameters.first() {
                        path.push(Seg::Idx(0));
                        let category = if code == 401 {
                            Category::Message
                        } else {
                            Category::ScrollText
                        };
                        self.offer(path, line, category, true);
                        path.pop();
                    }
                }
                102 => {
                    if let Some(&choices) = parameters.first() {
                        path.push(Seg::Idx(0));
                        for (choice, &label) in doc.items(choices).iter().enumerate() {
                            path.push(Seg::Idx(choice));
                            self.offer(path, label, Category::Choice, true);
                            path.pop();
                        }
                        path.pop();
                    }
                }
                // Change Actor Name / Nickname: parameter 1 is the new text.
                320 | 324 => {
                    if let Some(&name) = parameters.get(1) {
                        path.push(Seg::Idx(1));
                        self.offer(path, name, Category::ActorRename, false);
                        path.pop();
                    }
                }
                _ => {}
            }
            path.truncate(path.len() - 2);
        }
    }

    fn pages(&mut self, owner: Id, path: &mut Vec<Seg>) {
        let doc = self.doc;
        let Some(pages) = doc.field(owner, "pages") else {
            return;
        };
        for (index, &page) in doc.items(pages).iter().enumerate() {
            if let Some(list) = doc.field(page, "list") {
                path.extend([
                    Seg::Key("pages".into()),
                    Seg::Idx(index),
                    Seg::Key("list".into()),
                ]);
                self.commands(list, path);
                path.truncate(path.len() - 3);
            }
        }
    }

    fn field(&mut self, owner: Id, path: &[Seg], name: &str, category: Category) {
        if let Some(id) = self.doc.field(owner, name) {
            let mut path = path.to_vec();
            path.push(Seg::Key(name.into()));
            self.offer(&path, id, category, false);
        }
    }

    fn string_list(&mut self, list: Id, path: &[Seg], category: Category) {
        for (index, &item) in self.doc.items(list).iter().enumerate() {
            let mut path = path.to_vec();
            path.push(Seg::Idx(index));
            self.offer(&path, item, category, false);
        }
    }

    fn file(&mut self) {
        let doc = self.doc;
        let root = doc.root();
        let lower = self.file.to_ascii_lowercase();
        if is_map(self.file) {
            self.field(root, &[], "display_name", Category::MapName);
            if let Some(events) = doc.field(root, "events") {
                for (id, event) in doc.int_entries(events) {
                    let Ok(id) = usize::try_from(id) else {
                        continue;
                    };
                    let mut path = vec![Seg::Key("events".into()), Seg::Idx(id)];
                    self.pages(event, &mut path);
                }
            }
        } else if lower == "system.rvdata2" {
            self.field(root, &[], "game_title", Category::SystemTerm);
            self.field(root, &[], "currency_unit", Category::SystemTerm);
            for list in ["elements", "skill_types", "weapon_types", "armor_types"] {
                if let Some(id) = doc.field(root, list) {
                    self.string_list(id, &[Seg::Key(list.into())], Category::SystemTerm);
                }
            }
            if let Some(terms) = doc.field(root, "terms") {
                for list in ["basic", "params", "etypes", "commands"] {
                    if let Some(id) = doc.field(terms, list) {
                        let path = [Seg::Key("terms".into()), Seg::Key(list.into())];
                        self.string_list(id, &path, Category::SystemTerm);
                    }
                }
            }
        } else {
            for (index, &record) in doc.items(root).iter().enumerate() {
                let mut path = vec![Seg::Idx(index)];
                match lower.as_str() {
                    "commonevents.rvdata2" => {
                        if let Some(list) = doc.field(record, "list") {
                            path.push(Seg::Key("list".into()));
                            self.commands(list, &mut path);
                        }
                    }
                    "troops.rvdata2" => self.pages(record, &mut path),
                    _ => {
                        for name in database_fields(self.file) {
                            self.field(record, &path, name, Category::Database);
                        }
                    }
                }
            }
        }
    }
}

fn walk(
    game: &Game,
    file: &str,
    ex: &mut Extraction,
    categories: Option<&mut BTreeMap<Category, usize>>,
) {
    let doc = match super::load_doc_shared(&game.path, file) {
        Ok(doc) => doc,
        Err(error) => {
            eprintln!("  {file}: not read: {error:#}");
            return;
        }
    };
    Walk {
        doc: &doc,
        file,
        ex,
        categories,
    }
    .file();
}

impl crate::engine::ScanCfg for Scan {
    fn classify_script_literals(&mut self) {}

    fn scan_file(&self, game: &Game, file: &str, ex: &mut Extraction) {
        walk(game, file, ex, None);
    }

    fn finish_scan(&self, _game: &Game, _ex: &mut Extraction) {}
}

/// Extracted text per category, for `rpgt scan`.
pub(crate) fn categories(game: &Game) -> BTreeMap<Category, usize> {
    let assets = super::NoAssets;
    let mut ex = Extraction::new(&assets);
    let mut categories = BTreeMap::new();
    for file in crate::engine::DataAdapter::data_files(&super::ENGINE, game) {
        walk(game, &file, &mut ex, Some(&mut categories));
    }
    categories
}

/// Database names, as the glossary of terms to keep consistent.
pub(super) fn glossary(game: &Game) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for file in [
        "Actors.rvdata2",
        "Classes.rvdata2",
        "Enemies.rvdata2",
        "Skills.rvdata2",
        "Items.rvdata2",
        "Weapons.rvdata2",
        "Armors.rvdata2",
    ] {
        let Ok(doc) = super::load_doc_shared(&game.path, file) else {
            continue;
        };
        for &record in doc.items(doc.root()) {
            let Some(name) = doc.field(record, "name").and_then(|id| doc.str(id)) else {
                continue;
            };
            let name = name.trim();
            if !name.is_empty()
                && crate::engine::is_translatable(name)
                && !out.iter().any(|known| known == name)
            {
                out.push(name.to_owned());
            }
        }
    }
    out
}
