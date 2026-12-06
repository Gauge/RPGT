//! Ruby Marshal 4.8 as an editable tree that writes back byte for byte.
//!
//! The reader keeps every value as a node and every shared reference as the
//! same node id. The writer walks the tree in the reader's order, defining a
//! node the first time it meets it and linking to it after that, so an
//! unchanged tree reproduces the original bytes, and a tree with replaced
//! strings or added nodes still gets consistent link indices. No Ruby class
//! is ever instantiated: objects are names and fields.

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

pub(crate) type Id = usize;

#[derive(Clone, Debug)]
pub(crate) enum Node {
    Nil,
    True,
    False,
    Int(i32),
    Sym(Vec<u8>),
    Str(Vec<u8>),
    Float(Vec<u8>),
    Bignum {
        sign: u8,
        digits: Vec<u8>,
    },
    Regexp {
        source: Vec<u8>,
        flags: u8,
    },
    Array(Vec<Id>),
    Hash {
        pairs: Vec<(Id, Id)>,
        default: Option<Id>,
    },
    /// `o` (plain object) or `S` (struct): a class symbol and its fields.
    Object {
        tag: u8,
        class: Id,
        fields: Vec<(Id, Id)>,
    },
    /// `u`: a class's `_dump` bytes (RGSS Table, Color, Tone).
    UserDump {
        class: Id,
        bytes: Vec<u8>,
    },
    /// `U` (marshal_dump) and `d` (data): a class and one wrapped value.
    Wrapped {
        tag: u8,
        class: Id,
        value: Id,
    },
    /// `c`, `m`, `M`: a class or module by name.
    ClassRef {
        tag: u8,
        name: Vec<u8>,
    },
    /// `e` (extended) and `C` (user class): not registered as objects.
    Decorated {
        tag: u8,
        class: Id,
        value: Id,
    },
}

#[derive(Clone)]
pub(crate) struct Doc {
    nodes: Vec<Node>,
    /// Instance variables stored with `I`, by the node they follow.
    ivars: HashMap<Id, Vec<(Id, Id)>>,
    shared: HashSet<Id>,
    root: Id,
}

const MAX_DEPTH: usize = 128;
const MAX_JSON_ARRAY_INDEX: usize = 100_000;

struct Reader<'a> {
    bytes: &'a [u8],
    doc: Doc,
    objects: Vec<Id>,
    symbols: Vec<Id>,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, tail) = self
            .bytes
            .split_at_checked(n)
            .context("truncated Marshal record")?;
        self.bytes = tail;
        Ok(head)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn integer(&mut self) -> Result<i32> {
        let prefix = self.byte()? as i8;
        match prefix {
            0 => Ok(0),
            5..=127 => Ok(i32::from(prefix) - 5),
            -128..=-5 => Ok(i32::from(prefix) + 5),
            n => {
                let mut bytes = [if n < 0 { 0xff } else { 0 }; 4];
                let count = usize::from(n.unsigned_abs());
                bytes[..count].copy_from_slice(self.take(count)?);
                Ok(i32::from_le_bytes(bytes))
            }
        }
    }

    fn length(&mut self) -> Result<usize> {
        usize::try_from(self.integer()?).context("negative Marshal length")
    }

    fn string(&mut self) -> Result<Vec<u8>> {
        let count = self.length()?;
        Ok(self.take(count)?.to_vec())
    }

    fn push(&mut self, node: Node) -> Id {
        self.doc.nodes.push(node);
        self.doc.nodes.len() - 1
    }

    fn symbol(&mut self, depth: usize) -> Result<Id> {
        let id = self.node(depth)?;
        ensure!(
            matches!(self.doc.nodes[id], Node::Sym(_)),
            "expected a Marshal symbol"
        );
        Ok(id)
    }

    fn pairs(&mut self, depth: usize) -> Result<Vec<(Id, Id)>> {
        let count = self.length()?;
        ensure!(count <= self.bytes.len(), "invalid Marshal pair count");
        (0..count)
            .map(|_| Ok((self.node(depth)?, self.node(depth)?)))
            .collect()
    }

    fn node(&mut self, depth: usize) -> Result<Id> {
        ensure!(depth < MAX_DEPTH, "Marshal nesting limit exceeded");
        let child = depth + 1;
        let tag = self.byte()?;
        Ok(match tag {
            b'0' => self.push(Node::Nil),
            b'T' => self.push(Node::True),
            b'F' => self.push(Node::False),
            b'i' => {
                let n = self.integer()?;
                self.push(Node::Int(n))
            }
            b':' => {
                let name = self.string()?;
                let id = self.push(Node::Sym(name));
                self.symbols.push(id);
                id
            }
            b';' => {
                let index = self.length()?;
                *self
                    .symbols
                    .get(index)
                    .context("invalid Marshal symbol link")?
            }
            b'@' => {
                let index = self.length()?;
                let id = *self
                    .objects
                    .get(index)
                    .context("invalid Marshal object link")?;
                self.doc.shared.insert(id);
                id
            }
            b'I' => {
                let id = self.node(child)?;
                ensure!(
                    !self.doc.ivars.contains_key(&id),
                    "repeated Marshal instance variables"
                );
                let pairs = self.pairs(child)?;
                self.doc.ivars.insert(id, pairs);
                id
            }
            b'e' | b'C' => {
                let class = self.symbol(child)?;
                let value = self.node(child)?;
                self.push(Node::Decorated { tag, class, value })
            }
            _ => {
                // Registered in the object table before its contents, the way
                // Ruby's loader numbers them.
                let id = self.push(Node::Nil);
                self.objects.push(id);
                self.doc.nodes[id] = match tag {
                    b'"' => Node::Str(self.string()?),
                    b'f' => Node::Float(self.string()?),
                    b'l' => {
                        let sign = self.byte()?;
                        let count = self
                            .length()?
                            .checked_mul(2)
                            .context("Marshal bignum overflow")?;
                        Node::Bignum {
                            sign,
                            digits: self.take(count)?.to_vec(),
                        }
                    }
                    b'/' => {
                        let source = self.string()?;
                        let flags = self.byte()?;
                        Node::Regexp { source, flags }
                    }
                    b'[' => {
                        let count = self.length()?;
                        ensure!(count <= self.bytes.len(), "invalid Marshal array count");
                        Node::Array(
                            (0..count)
                                .map(|_| self.node(child))
                                .collect::<Result<_>>()?,
                        )
                    }
                    b'{' | b'}' => {
                        let pairs = self.pairs(child)?;
                        let default = (tag == b'}').then(|| self.node(child)).transpose()?;
                        Node::Hash { pairs, default }
                    }
                    b'o' | b'S' => {
                        let class = self.symbol(child)?;
                        let fields = self.pairs(child)?;
                        Node::Object { tag, class, fields }
                    }
                    b'u' => {
                        let class = self.symbol(child)?;
                        Node::UserDump {
                            class,
                            bytes: self.string()?,
                        }
                    }
                    b'U' | b'd' => {
                        let class = self.symbol(child)?;
                        let value = self.node(child)?;
                        Node::Wrapped { tag, class, value }
                    }
                    b'c' | b'm' | b'M' => Node::ClassRef {
                        tag,
                        name: self.string()?,
                    },
                    _ => bail!("unsupported Marshal tag 0x{tag:02x}"),
                };
                id
            }
        })
    }
}

fn write_int(out: &mut Vec<u8>, n: i32) {
    match n {
        0 => out.push(0),
        1..=122 => out.push((n + 5) as u8),
        -123..=-1 => out.push((n - 5) as i8 as u8),
        _ => {
            let bytes = n.to_le_bytes();
            let mut count = 4;
            let fill = if n < 0 { 0xff } else { 0 };
            while count > 1 && bytes[count - 1] == fill {
                count -= 1;
            }
            out.push(if n < 0 {
                (-(count as i8)) as u8
            } else {
                count as u8
            });
            out.extend_from_slice(&bytes[..count]);
        }
    }
}

fn write_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    write_int(out, bytes.len() as i32);
    out.extend_from_slice(bytes);
}

struct Writer<'d> {
    doc: &'d Doc,
    out: Vec<u8>,
    objects: HashMap<Id, usize>,
    symbols: HashMap<Id, usize>,
}

impl Writer<'_> {
    fn emit(&mut self, id: Id, depth: usize) -> Result<()> {
        ensure!(depth < MAX_DEPTH, "Marshal nesting limit exceeded");
        let doc = self.doc;
        let node = &doc.nodes[id];
        match node {
            Node::Nil => return self.scalar(b'0'),
            Node::True => return self.scalar(b'T'),
            Node::False => return self.scalar(b'F'),
            Node::Int(n) => {
                self.out.push(b'i');
                write_int(&mut self.out, *n);
                return Ok(());
            }
            Node::Sym(name) => {
                if let Some(&index) = self.symbols.get(&id) {
                    self.out.push(b';');
                    write_int(&mut self.out, index as i32);
                    return Ok(());
                }
                let next = self.symbols.len();
                self.symbols.insert(id, next);
                let ivars = doc.ivars.get(&id);
                if ivars.is_some() {
                    ensure!(depth + 1 < MAX_DEPTH, "Marshal nesting limit exceeded");
                    self.out.push(b'I');
                }
                self.out.push(b':');
                write_bytes(&mut self.out, name);
                if let Some(ivars) = ivars {
                    self.pairs(ivars, depth + 1)?;
                }
                return Ok(());
            }
            Node::Decorated { .. } => {}
            _ => {
                if let Some(&index) = self.objects.get(&id) {
                    self.out.push(b'@');
                    write_int(&mut self.out, index as i32);
                    return Ok(());
                }
                let next = self.objects.len();
                self.objects.insert(id, next);
            }
        }
        let ivars = doc.ivars.get(&id);
        let child = depth + 1 + usize::from(ivars.is_some());
        if ivars.is_some() {
            ensure!(depth + 1 < MAX_DEPTH, "Marshal nesting limit exceeded");
            self.out.push(b'I');
        }
        match node {
            Node::Str(bytes) => {
                self.out.push(b'"');
                write_bytes(&mut self.out, bytes);
            }
            Node::Float(bytes) => {
                self.out.push(b'f');
                write_bytes(&mut self.out, bytes);
            }
            Node::Bignum { sign, digits } => {
                self.out.push(b'l');
                self.out.push(*sign);
                write_int(&mut self.out, (digits.len() / 2) as i32);
                self.out.extend_from_slice(digits);
            }
            Node::Regexp { source, flags } => {
                self.out.push(b'/');
                write_bytes(&mut self.out, source);
                self.out.push(*flags);
            }
            Node::Array(items) => {
                self.out.push(b'[');
                write_int(&mut self.out, items.len() as i32);
                for &item in items {
                    self.emit(item, child)?;
                }
            }
            Node::Hash { pairs, default } => {
                self.out.push(if default.is_some() { b'}' } else { b'{' });
                self.pairs(pairs, child)?;
                if let Some(default) = default {
                    self.emit(*default, child)?;
                }
            }
            Node::Object { tag, class, fields } => {
                self.out.push(*tag);
                self.emit(*class, child)?;
                self.pairs(fields, child)?;
            }
            Node::UserDump { class, bytes } => {
                self.out.push(b'u');
                self.emit(*class, child)?;
                write_bytes(&mut self.out, bytes);
            }
            Node::Wrapped { tag, class, value } | Node::Decorated { tag, class, value } => {
                self.out.push(*tag);
                self.emit(*class, child)?;
                self.emit(*value, child)?;
            }
            Node::ClassRef { tag, name } => {
                self.out.push(*tag);
                write_bytes(&mut self.out, name);
            }
            Node::Nil | Node::True | Node::False | Node::Int(_) | Node::Sym(_) => unreachable!(),
        }
        if let Some(ivars) = ivars {
            self.pairs(ivars, depth + 1)?;
        }
        Ok(())
    }

    fn scalar(&mut self, tag: u8) -> Result<()> {
        self.out.push(tag);
        Ok(())
    }

    fn pairs(&mut self, pairs: &[(Id, Id)], depth: usize) -> Result<()> {
        write_int(&mut self.out, pairs.len() as i32);
        for &(key, value) in pairs {
            self.emit(key, depth)?;
            self.emit(value, depth)?;
        }
        Ok(())
    }
}

// A path step is an array index or a hash's integer key, or an object field
// (without `@`) or a hash's string key.
use crate::extract::Seg;

impl Doc {
    pub(crate) fn parse(bytes: &[u8]) -> Result<Doc> {
        let mut reader = Reader {
            bytes,
            doc: Doc {
                nodes: Vec::new(),
                ivars: HashMap::new(),
                shared: HashSet::new(),
                root: 0,
            },
            objects: Vec::new(),
            symbols: Vec::new(),
        };
        ensure!(reader.take(2)? == [4, 8], "invalid Ruby Marshal header");
        let root = reader.node(0)?;
        ensure!(reader.bytes.is_empty(), "trailing Ruby Marshal data");
        reader.doc.root = root;
        Ok(reader.doc)
    }

    pub(crate) fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut writer = Writer {
            doc: self,
            out: vec![4, 8],
            objects: HashMap::new(),
            symbols: HashMap::new(),
        };
        writer.emit(self.root, 0)?;
        Ok(writer.out)
    }

    pub(crate) fn root(&self) -> Id {
        self.root
    }

    pub(crate) fn node(&self, id: Id) -> &Node {
        &self.nodes[id]
    }

    /// A symbol's name.
    pub(crate) fn sym(&self, id: Id) -> Option<&[u8]> {
        match &self.nodes[id] {
            Node::Sym(name) => Some(name),
            _ => None,
        }
    }

    /// An object field by name, without the `@`.
    pub(crate) fn field(&self, id: Id, name: &str) -> Option<Id> {
        let Node::Object { fields, .. } = &self.nodes[id] else {
            return None;
        };
        fields.iter().find_map(|&(key, value)| {
            let key = self.sym(key)?;
            (key.strip_prefix(b"@").unwrap_or(key) == name.as_bytes()).then_some(value)
        })
    }

    /// The elements of an array.
    pub(crate) fn items(&self, id: Id) -> &[Id] {
        match &self.nodes[id] {
            Node::Array(items) => items,
            _ => &[],
        }
    }

    pub(crate) fn int(&self, id: Id) -> Option<i32> {
        match self.nodes[id] {
            Node::Int(n) => Some(n),
            _ => None,
        }
    }

    /// A string's text, when it is UTF-8.
    pub(crate) fn str(&self, id: Id) -> Option<&str> {
        match &self.nodes[id] {
            Node::Str(bytes) => std::str::from_utf8(bytes).ok(),
            _ => None,
        }
    }

    /// Integer-keyed hash entries in file order (a map's events).
    pub(crate) fn int_entries(&self, id: Id) -> Vec<(i32, Id)> {
        match &self.nodes[id] {
            Node::Hash { pairs, .. } => pairs
                .iter()
                .filter_map(|&(key, value)| Some((self.int(key)?, value)))
                .collect(),
            _ => Vec::new(),
        }
    }

    fn step(&self, id: Id, seg: &Seg) -> Option<Id> {
        match (&self.nodes[id], seg) {
            (Node::Array(items), Seg::Idx(index)) => items.get(*index).copied(),
            (Node::Hash { pairs, .. }, Seg::Idx(index)) => {
                pairs.iter().find_map(|&(key, value)| {
                    (usize::try_from(self.int(key)?).ok()? == *index).then_some(value)
                })
            }
            (Node::Hash { pairs, .. }, Seg::Key(name)) => pairs
                .iter()
                .find_map(|&(key, value)| (self.str(key)? == name).then_some(value)),
            (Node::Object { .. }, Seg::Key(name)) => self.field(id, name),
            _ => None,
        }
    }

    pub(crate) fn at(&self, path: &[Seg]) -> Option<Id> {
        path.iter()
            .try_fold(self.root, |id, seg| self.step(id, seg))
    }

    /// Replace the text of the string node at `path`, which must read
    /// `expected` now. A string shared with another location is detached so
    /// only this location changes. Text that is not ASCII is marked UTF-8
    /// (`:E => true`), whatever encoding the original string carried; its
    /// other instance variables are kept.
    pub(crate) fn replace_str(&mut self, path: &[Seg], expected: &str, text: &str) -> bool {
        let Some((last, parent_path)) = path.split_last() else {
            return false;
        };
        // Detaching a string cannot isolate the edit if any containing object
        // is also reachable through an alias elsewhere in the game data.
        let parent = parent_path.iter().try_fold(self.root, |id, seg| {
            if self.shared.contains(&id) {
                return None;
            }
            self.step(id, seg)
        });
        let Some(parent) = parent.filter(|id| !self.shared.contains(id)) else {
            return false;
        };
        let Some(id) = self.step(parent, last) else {
            return false;
        };
        if self.str(id) != Some(expected) {
            return false;
        }
        let fresh = self.nodes.len();
        self.nodes.push(Node::Str(text.as_bytes().to_vec()));
        let mut ivars = self.ivars.get(&id).cloned().unwrap_or_default();
        if !text.is_ascii() {
            ivars.retain(|&(key, _)| !matches!(self.sym(key), Some(b"E") | Some(b"encoding")));
            let utf8 = self.nodes.len();
            self.nodes.push(Node::True);
            ivars.insert(0, (self.symbol_named(b"E"), utf8));
        }
        if !ivars.is_empty() {
            self.ivars.insert(fresh, ivars);
        }
        self.set_child(parent, last, fresh)
    }

    /// A symbol node with this name, reused when the data already has one.
    fn symbol_named(&mut self, name: &[u8]) -> Id {
        if let Some(id) = (0..self.nodes.len()).find(|&id| self.sym(id) == Some(name)) {
            return id;
        }
        self.nodes.push(Node::Sym(name.to_vec()));
        self.nodes.len() - 1
    }

    /// The `:E` flag of a string: Some(true) UTF-8, Some(false) US-ASCII.
    #[cfg(test)]
    pub(crate) fn utf8_flag(&self, id: Id) -> Option<bool> {
        let &(_, value) = self
            .ivars
            .get(&id)?
            .iter()
            .find(|&&(key, _)| self.sym(key) == Some(b"E".as_slice()))?;
        match self.nodes[value] {
            Node::True => Some(true),
            Node::False => Some(false),
            _ => None,
        }
    }

    fn set_child(&mut self, parent: Id, seg: &Seg, child: Id) -> bool {
        let slot = match (&self.nodes[parent], seg) {
            (Node::Array(items), Seg::Idx(index)) => (*index < items.len()).then_some(*index),
            (Node::Hash { pairs, .. }, Seg::Idx(index)) => pairs.iter().position(|&(key, _)| {
                self.int(key)
                    .and_then(|key| usize::try_from(key).ok())
                    .is_some_and(|key| key == *index)
            }),
            (Node::Hash { pairs, .. }, Seg::Key(name)) => pairs
                .iter()
                .position(|&(key, _)| self.str(key) == Some(name.as_str())),
            (Node::Object { fields, .. }, Seg::Key(name)) => fields.iter().position(|&(key, _)| {
                self.sym(key)
                    .is_some_and(|key| key.strip_prefix(b"@").unwrap_or(key) == name.as_bytes())
            }),
            _ => None,
        };
        let Some(slot) = slot else { return false };
        match &mut self.nodes[parent] {
            Node::Array(items) => items[slot] = child,
            Node::Hash { pairs, .. } => pairs[slot].1 = child,
            Node::Object { fields, .. } => fields[slot].1 = child,
            _ => return false,
        }
        true
    }

    /// A JSON view in the shape MV/MZ readers expect: objects become maps of
    /// their fields (without `@`), integer-keyed hashes become arrays indexed
    /// by key (a map's `events`), and values with no JSON meaning are null.
    pub(crate) fn to_json(&self) -> Result<Value> {
        let mut fuel = self.nodes.len().saturating_mul(8).max(1 << 17);
        self.json(self.root, &mut Vec::new(), &mut fuel)
    }

    fn json(&self, id: Id, stack: &mut Vec<Id>, fuel: &mut usize) -> Result<Value> {
        ensure!(
            *fuel > 0 && stack.len() < MAX_DEPTH,
            "Marshal expansion limit exceeded"
        );
        *fuel -= 1;
        if stack.contains(&id) {
            return Ok(Value::Null);
        }
        stack.push(id);
        let value = match &self.nodes[id] {
            Node::Nil => Value::Null,
            Node::True => Value::Bool(true),
            Node::False => Value::Bool(false),
            Node::Int(n) => json!(n),
            Node::Str(_) => self.str(id).map_or(Value::Null, |text| json!(text)),
            Node::Float(bytes) => std::str::from_utf8(bytes)
                .ok()
                .and_then(|text| text.parse::<f64>().ok())
                .and_then(serde_json::Number::from_f64)
                .map_or(Value::Null, Value::Number),
            Node::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|&item| self.json(item, stack, fuel))
                    .collect::<Result<_>>()?,
            ),
            Node::Hash { pairs, .. } => {
                let keys: Option<Vec<usize>> = pairs
                    .iter()
                    .map(|&(key, _)| usize::try_from(self.int(key)?).ok())
                    .collect();
                match keys {
                    Some(keys)
                        if !keys.is_empty() && keys.iter().all(|&k| k <= MAX_JSON_ARRAY_INDEX) =>
                    {
                        let slots = keys.iter().max().map_or(0, |m| m + 1);
                        // A sparse hash materializes even its missing entries.
                        // Charge those slots before allocating the expanded array.
                        *fuel = fuel
                            .checked_sub(slots)
                            .context("Marshal expansion limit exceeded")?;
                        let mut items = vec![Value::Null; slots];
                        for (&key, &(_, value)) in keys.iter().zip(pairs) {
                            items[key] = self.json(value, stack, fuel)?;
                        }
                        Value::Array(items)
                    }
                    _ => {
                        let mut map = Map::new();
                        for &(key, value) in pairs {
                            let key = match &self.nodes[key] {
                                Node::Str(_) => self.str(key).map(str::to_owned),
                                Node::Sym(name) => {
                                    std::str::from_utf8(name).ok().map(str::to_owned)
                                }
                                Node::Int(n) => Some(n.to_string()),
                                _ => None,
                            };
                            if let Some(key) = key {
                                let value = self.json(value, stack, fuel)?;
                                map.insert(key, value);
                            }
                        }
                        Value::Object(map)
                    }
                }
            }
            Node::Object { fields, .. } => {
                let mut map = Map::new();
                for &(key, value) in fields {
                    if let Some(name) = self.sym(key).and_then(|k| std::str::from_utf8(k).ok()) {
                        let value = self.json(value, stack, fuel)?;
                        map.insert(name.trim_start_matches('@').to_owned(), value);
                    }
                }
                Value::Object(map)
            }
            Node::Decorated { value, .. } | Node::Wrapped { value, .. } => {
                self.json(*value, stack, fuel)?
            }
            _ => Value::Null,
        };
        stack.pop();
        Ok(value)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn small(n: usize) -> u8 {
        if n == 0 {
            0
        } else {
            n as u8 + 5
        }
    }

    /// A UTF-8 string with its `:E => true` encoding, the way RGSS3 saves text.
    /// `first` defines the `:E` symbol; later strings link to it.
    pub(crate) fn text(value: &str, e_link: Option<usize>) -> Vec<u8> {
        let mut bytes = vec![b'I', b'"'];
        let mut length = Vec::new();
        write_int(&mut length, value.len() as i32);
        bytes.extend(length);
        bytes.extend(value.as_bytes());
        bytes.push(small(1));
        match e_link {
            None => bytes.extend([b':', small(1), b'E']),
            Some(index) => bytes.extend([b';', small(index)]),
        }
        bytes.push(b'T');
        bytes
    }

    #[test]
    fn integers_use_rubys_shortest_encoding() {
        for n in [
            0,
            1,
            122,
            123,
            255,
            256,
            65535,
            65536,
            -1,
            -123,
            -124,
            -256,
            -257,
            1 << 30,
            -(1 << 30),
            i32::MAX,
            i32::MIN,
        ] {
            let mut out = Vec::new();
            write_int(&mut out, n);
            let mut reader = Reader {
                bytes: &out,
                doc: Doc {
                    nodes: Vec::new(),
                    ivars: HashMap::new(),
                    shared: HashSet::new(),
                    root: 0,
                },
                objects: Vec::new(),
                symbols: Vec::new(),
            };
            assert_eq!(reader.integer().unwrap(), n, "{n}");
            assert!(reader.bytes.is_empty());
        }
        let mut out = Vec::new();
        write_int(&mut out, 300);
        assert_eq!(out, [2, 0x2c, 0x01]);
        let mut out = Vec::new();
        write_int(&mut out, -129);
        assert_eq!(out, [0xff, 0x7f]);
    }

    /// Every tag the reader knows, with links, ivars and a hash default.
    fn sample() -> Vec<u8> {
        let mut bytes = vec![4, 8, b'[', small(12)];
        bytes.extend(text("gate", None)); // object 1, symbol 0 = :E
        bytes.extend([b'@', small(1)]); // the same string again
        bytes.extend([b':', small(5)]);
        bytes.extend(b"north"); // symbol 1
        bytes.extend([b';', small(1)]);
        bytes.extend([b'i', 0xfe, 0x00, 0xfc]); // -1024
        bytes.extend([b'f', small(3)]);
        bytes.extend(b"1.5"); // object 2
        bytes.extend([b'l', b'+', small(3), 1, 2, 3, 4, 5, 6]); // object 3
        bytes.extend([b'}', small(1), b'i', small(1), b'T', b'0']); // object 4
        bytes.extend([b'o', b':', small(9)]);
        bytes.extend(b"RPG::Item"); // object 5, symbol 2
        bytes.extend([small(1), b':', small(5)]);
        bytes.extend(b"@name"); // symbol 3
        bytes.extend(text("lamp", Some(0))); // object 6
        bytes.extend([b'u', b':', small(5)]);
        bytes.extend(b"Table"); // object 7, symbol 4
        bytes.extend([small(4), 9, 8, 7, 6]);
        bytes.extend([b'C', b':', small(3)]);
        bytes.extend(b"Sub"); // symbol 5
        bytes.extend([b'[', 0]); // object 8
        bytes.extend([b'@', small(6)]); // the item's name string
        bytes
    }

    #[test]
    fn an_unchanged_tree_writes_the_same_bytes() {
        let bytes = sample();
        let doc = Doc::parse(&bytes).unwrap();
        assert_eq!(doc.to_bytes().unwrap(), bytes);
    }

    #[test]
    fn audit_marshal_writer_checks_depth_of_inserted_encoding_wrapper() {
        let mut bytes = vec![4, 8];
        for _ in 1..MAX_DEPTH {
            bytes.extend([b'[', small(1)]);
        }
        bytes.extend([b'"', small(1), b'a']);
        let mut doc = Doc::parse(&bytes).unwrap();
        assert!(doc.replace_str(&vec![Seg::Idx(0); MAX_DEPTH - 1], "a", "é"));
        let error = doc.to_bytes().unwrap_err();
        assert!(
            error.to_string().contains("Marshal nesting limit exceeded"),
            "{error:#}"
        );
    }

    #[test]
    fn replacing_a_string_keeps_links_and_encoding() {
        let bytes = sample();
        let mut doc = Doc::parse(&bytes).unwrap();
        let path = [Seg::Idx(8), Seg::Key("name".into())];
        assert!(!doc.replace_str(&path, "wrong", "Lamp"));
        assert!(doc.replace_str(&path, "lamp", "Lantern"));
        let written = doc.to_bytes().unwrap();
        let again = Doc::parse(&written).unwrap();
        let name = again.at(&path).unwrap();
        assert_eq!(again.str(name), Some("Lantern"));
        // The later link to the original string still reads the original.
        assert_eq!(again.str(again.at(&[Seg::Idx(11)]).unwrap()), Some("lamp"));
        assert_eq!(again.str(again.at(&[Seg::Idx(1)]).unwrap()), Some("gate"));
        // The later reference now holds the original string itself.
        assert!(written.len() > bytes.len() + 3);
        assert_eq!(again.to_bytes().unwrap(), written);
    }

    /// `[a, b, c]`: `:E => false`, no ivars, and `:encoding` plus another ivar.
    fn encodings() -> Vec<u8> {
        let mut bytes = vec![4, 8, b'[', small(3)];
        bytes.extend([b'I', b'"', small(3)]);
        bytes.extend(b"abc");
        bytes.extend([small(1), b':', small(1), b'E', b'F']);
        bytes.extend([b'"', small(3)]);
        bytes.extend(b"def");
        bytes.extend([b'I', b'"', small(3)]);
        bytes.extend(b"ghi");
        bytes.extend([small(2), b':', small(8)]);
        bytes.extend(b"encoding");
        bytes.extend([b'"', small(9)]);
        bytes.extend(b"Shift_JIS");
        bytes.extend([b':', small(4)]);
        bytes.extend(b"@tag");
        bytes.extend([b'i', small(7)]);
        bytes
    }

    #[test]
    fn non_ascii_replacements_are_marked_utf8() {
        let bytes = encodings();
        assert_eq!(Doc::parse(&bytes).unwrap().to_bytes().unwrap(), bytes);
        let mut doc = Doc::parse(&bytes).unwrap();
        for (index, old) in ["abc", "def", "ghi"].iter().enumerate() {
            assert!(doc.replace_str(&[Seg::Idx(index)], old, "日本語"));
        }
        let written = doc.to_bytes().unwrap();
        let again = Doc::parse(&written).unwrap();
        assert_eq!(again.to_bytes().unwrap(), written);
        for index in 0..3 {
            let id = again.at(&[Seg::Idx(index)]).unwrap();
            assert_eq!(again.str(id), Some("日本語"));
            assert_eq!(again.utf8_flag(id), Some(true), "{index}");
        }
        let third = again.at(&[Seg::Idx(2)]).unwrap();
        let names: Vec<&[u8]> = again.ivars[&third]
            .iter()
            .filter_map(|&(key, _)| again.sym(key))
            .collect();
        assert_eq!(names, [b"E".as_slice(), b"@tag".as_slice()]);
        // ASCII text keeps the original flag.
        let mut doc = Doc::parse(&bytes).unwrap();
        assert!(doc.replace_str(&[Seg::Idx(0)], "abc", "Yes"));
        let again = Doc::parse(&doc.to_bytes().unwrap()).unwrap();
        assert_eq!(
            again.utf8_flag(again.at(&[Seg::Idx(0)]).unwrap()),
            Some(false)
        );
    }

    #[test]
    fn replacing_text_does_not_mutate_a_shared_container() {
        // Two locations point to the same array. Only the first is a display slot.
        let mut bytes = vec![4, 8, b'[', small(2), b'[', small(1)];
        bytes.extend(text("gate", None));
        bytes.extend([b'@', small(1)]);
        let mut doc = Doc::parse(&bytes).unwrap();

        assert!(!doc.replace_str(&[Seg::Idx(0), Seg::Idx(0)], "gate", "door"));
        assert_eq!(doc.to_bytes().unwrap(), bytes);
    }

    #[test]
    fn json_view_follows_mv_shapes() {
        let doc = Doc::parse(&sample()).unwrap();
        let view = doc.to_json().unwrap();
        assert_eq!(view[0], "gate");
        assert_eq!(view[5], 1.5);
        assert_eq!(view[7], json!([null, true]));
        assert_eq!(view[8], json!({"name": "lamp"}));
    }

    #[test]
    fn json_view_limits_combined_sparse_array_slots() {
        let mut record = vec![b'{', small(1), b'i'];
        write_int(&mut record, 90_000);
        record.push(b'T');
        let mut standalone = vec![4, 8];
        standalone.extend_from_slice(&record);
        let standalone = Doc::parse(&standalone).unwrap().to_json().unwrap();
        assert_eq!(standalone[90_000], true);

        let mut repeated = vec![4, 8, b'[', small(3)];
        repeated.extend_from_slice(&record);
        repeated.extend([b'@', small(1), b'@', small(1)]);
        assert!(Doc::parse(&repeated).unwrap().to_json().is_err());
    }

    #[test]
    fn malformed_input_is_an_error() {
        assert!(Doc::parse(b"\x04\x09[\x00").is_err());
        assert!(Doc::parse(b"\x04\x08[\x06@\x07").is_err());
        assert!(Doc::parse(b"\x04\x08[\x07i\x06").is_err());
        assert!(Doc::parse(b"\x04\x08i\x06i\x06").is_err());
    }
}
