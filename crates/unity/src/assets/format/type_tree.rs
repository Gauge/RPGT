//! Unity serialized-object type-tree decoder and layout validator.
//!
//! Owns `TypeTreeLayout`, `TypeTreeReadLimits`, `TypeValue`, `TypeField`,
//! `read_type_tree_from_reader_with_reference_types`, and `validate_tree_shape`.
//! Docs: `crates/unity/src/assets/README.md`.

use std::io::{Read, Seek};
use std::sync::Arc;

use super::endian::{checked_length, Endian, EndianReader};
pub(crate) use super::layout_cache::{FileLayoutCache, TypeTreeLayoutCache};
use super::serialized::{SerializedFile, SerializedType, TypeTree, TypeTreeNode};
use super::{Error, Result};

const ALIGN_BYTES_FLAG: i32 = 0x4000;

/// The node names Unity gives the managed-references registry it writes after
/// an object body for `SerializeReference` fields.
const MANAGED_REFERENCES_REGISTRY: &str = "ManagedReferencesRegistry";
const REFERENCED_MANAGED_TYPE: &str = "ReferencedManagedType";
const REFERENCED_OBJECT_DATA: &str = "ReferencedObjectData";

/// Precomputed exclusive end offsets for every node in one preorder tree.
///
/// Arrays and maps reuse the same element schema once per runtime value. A
/// forward scan for each `subtree_end` therefore turns a bounded schema and a
/// bounded element count into their product. Building this table once keeps
/// every boundary lookup constant-time while preserving preorder semantics.
#[derive(Debug, Clone)]
pub(crate) struct TypeTreeLayout {
    subtree_ends: Arc<Vec<usize>>,
}

impl TypeTreeLayout {
    pub(crate) fn new(nodes: &[TypeTreeNode]) -> Result<Self> {
        Self::new_with_probe(nodes, || {})
    }

    fn new_with_probe(nodes: &[TypeTreeNode], mut probe: impl FnMut()) -> Result<Self> {
        validate_tree_shape(nodes)?;
        let count = nodes.len();
        let mut subtree_ends = Vec::new();
        subtree_ends.try_reserve_exact(count).map_err(|error| {
            Error::invalid_data(format!(
                "cannot allocate {count} TypeTree subtree boundaries: {error}"
            ))
        })?;
        subtree_ends.resize(count, count);

        // The stack contains the still-open ancestor chain. Reserving the
        // worst case up front makes the only auxiliary allocation fallible.
        let mut open: Vec<usize> = Vec::new();
        open.try_reserve_exact(count).map_err(|error| {
            Error::invalid_data(format!(
                "cannot allocate {count} TypeTree subtree stack entries: {error}"
            ))
        })?;
        for (index, node) in nodes.iter().enumerate() {
            probe();
            while open
                .last()
                .is_some_and(|open_index| nodes[*open_index].level >= node.level)
            {
                probe();
                let closed = open.pop().expect("the open-node stack was non-empty");
                subtree_ends[closed] = index;
            }
            open.push(index);
        }
        Ok(Self {
            subtree_ends: Arc::new(subtree_ends),
        })
    }

    pub(crate) fn subtree_end(&self, index: usize) -> usize {
        self.subtree_ends
            .get(index)
            .copied()
            .unwrap_or(self.subtree_ends.len())
    }

    fn retained_bytes(node_count: usize) -> Result<usize> {
        node_count
            .checked_mul(std::mem::size_of::<usize>())
            .ok_or_else(|| Error::invalid_data("TypeTree subtree index size overflowed"))
    }

    pub(super) fn check_budget(
        node_count: usize,
        retained_bytes: usize,
        maximum_bytes: usize,
        label: &str,
    ) -> Result<usize> {
        let index_bytes = Self::retained_bytes(node_count)?;
        let build_bytes = index_bytes
            .checked_mul(2)
            .and_then(|bytes| retained_bytes.checked_add(bytes))
            .ok_or_else(|| Error::invalid_data("TypeTree subtree index budget overflowed"))?;
        if build_bytes > maximum_bytes {
            return Err(Error::invalid_data(format!(
                "{label} would raise materialized type tree bytes to {build_bytes}, above limit {maximum_bytes}"
            )));
        }
        Ok(index_bytes)
    }

    fn new_bounded(
        nodes: &[TypeTreeNode],
        retained_bytes: usize,
        maximum_bytes: usize,
        label: &str,
    ) -> Result<(Self, usize)> {
        let index_bytes = Self::check_budget(nodes.len(), retained_bytes, maximum_bytes, label)?;
        Ok((Self::new(nodes)?, index_bytes))
    }
}

/// Borrows the class, namespace and assembly one registry entry names.
///
/// These strings already live in the materialized `ReferencedManagedType`
/// value. Keeping a second owned copy until the data field is reached can add
/// three maximum-sized strings per entry outside the materialization budget.
fn managed_type_identity(value: &TypeValue) -> Result<(&str, &str, &str)> {
    let TypeValue::Object(fields) = value else {
        return Err(Error::invalid_data(
            "managed reference type is not a record of class, namespace and assembly",
        ));
    };
    let text = |name: &str| -> Result<&str> {
        match fields.iter().find(|field| field.name == name) {
            Some(TypeField {
                value: TypeValue::String(value),
                ..
            }) => Ok(value.as_str()),
            _ => Err(Error::invalid_data(format!(
                "managed reference type has no {name} string"
            ))),
        }
    };
    Ok((text("class")?, text("ns")?, text("asm")?))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypeTreeReadLimits {
    pub maximum_depth: usize,
    /// Values counted while walking the tree. A [`TypeValue::ByteArray`]
    /// counts as one value, however many bytes it holds.
    pub maximum_values: usize,
    /// Elements of one element-wise array or map. Byte arrays read as
    /// [`TypeValue::ByteArray`] are bounded by `maximum_byte_array_bytes`
    /// instead.
    pub maximum_array_elements: usize,
    pub maximum_string_bytes: usize,
    pub maximum_typeless_bytes: usize,
    /// Bytes of one array read as [`TypeValue::ByteArray`]: a `UInt8`,
    /// `SInt8` or one-byte `char` vector. The cumulative bound is still
    /// `maximum_materialized_bytes`, which each byte array is charged by its
    /// capacity.
    pub maximum_byte_array_bytes: usize,
    /// Conservative upper bound for heap work retained by the materialized
    /// value tree and its parser indexes. This includes value/vector slots,
    /// cloned field names, decoded strings, byte-array bytes, subtree
    /// boundaries, and their fallible capacities. Each slot is charged once,
    /// by the container that allocates it.
    pub maximum_materialized_bytes: usize,
}

impl Default for TypeTreeReadLimits {
    fn default() -> Self {
        Self {
            maximum_depth: 128,
            // A million of either is below what ordinary game content holds: a
            // Live2D model in a shipping Unity 6000.3 build carries a single
            // array of 3,892,672 elements, and the count alone is a poor guard
            // anyway -- `maximum_materialized_bytes` is what actually bounds
            // the heap, and it bounds it by what was allocated rather than by
            // how many things were counted. These stay as a coarse ceiling on
            // absurd counts, set where real assets fit under them.
            maximum_values: 32_000_000,
            maximum_array_elements: 32_000_000,
            maximum_string_bytes: 16 * 1024 * 1024,
            maximum_typeless_bytes: 256 * 1024 * 1024,
            // The largest byte array measured is a Live2D `CubismMoc._bytes`
            // of 44,999,616 bytes in a shipping Unity 6000.3 build. This
            // matches `maximum_typeless_bytes`, the bound on the other kind
            // of raw byte run a type tree holds.
            maximum_byte_array_bytes: 256 * 1024 * 1024,
            // Set from a measurement, like the two above, and kept in 0.6.
            // Before 0.6 every slot was charged twice and a one-byte element
            // cost 64 bytes, so a Live2D MonoBehaviour in a shipping Unity
            // 6000.3 build charged between 384 and 512 MiB -- the same content
            // whose package materialization was measured at 439 MB -- and at
            // 256 MiB an otherwise clean 11,639-object export failed on two of
            // them. With one charge per slot and byte arrays charged by their
            // length the same objects charge less, and this is now an honest
            // bound on retained heap. That corpus has not been re-measured
            // under the new accounting. On a 135-bundle Unity 2022.3 game
            // corpus measured for 0.6, the largest object needs 2,647,023
            // bytes (2,647,087 before) and a 44,999,616-byte `CubismMoc._bytes`
            // needs its length plus under 1 KiB. It decides peak heap for one
            // object, so it stays where real content was measured until a
            // corpus run under the new accounting justifies another figure.
            maximum_materialized_bytes: 512 * 1024 * 1024,
        }
    }
}

/// How the elements of a [`TypeValue::ByteArray`] are typed in the tree.
///
/// Each variant maps a byte to exactly the value the element-wise reader would
/// have produced for it; see [`ByteElement::value`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ByteElement {
    /// `UInt8`, read element-wise as [`TypeValue::Unsigned`] `0..=255`.
    Unsigned8,
    /// `SInt8`, read element-wise as [`TypeValue::Signed`] `-128..=127`.
    Signed8,
    /// A `char` whose node declares a byte size of 1, read element-wise as
    /// [`TypeValue::Character`] `0..=255`.
    Character8,
}

/// Lossless-enough dynamic representation of a value read from a Unity type
/// tree. Objects and maps use ordered vectors because Unity metadata order is
/// significant and duplicate field names must not be silently overwritten.
///
/// New variants may be added in minor releases, so a `match` outside this crate
/// needs a wildcard arm.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum TypeValue {
    Signed(i64),
    Unsigned(u64),
    Character(u16),
    /// A serialized `float`, kept at its source width.
    ///
    /// Widening to `f64` on decode would be lossless numerically but not
    /// textually: the shortest round-trip form of the widened value is the
    /// double expansion, so `0.1f` would serialize as `0.10000000149011612`.
    Float32(f32),
    /// A serialized `double`.
    Float(f64),
    Boolean(bool),
    String(String),
    TypelessData {
        offset: u64,
        size: u64,
    },
    /// An element-wise array: every element is its own value.
    Array(Vec<Self>),
    /// An array of one-byte elements, kept as its bytes.
    ///
    /// The reader produces this for a `vector` or other array whose data node
    /// is an unaligned leaf of type `UInt8`, `SInt8`, or `char` with a declared
    /// byte size of 1. Any other array, including `bool` arrays, stays
    /// [`TypeValue::Array`]. It stands for the same array the element-wise
    /// path would read -- [`ByteElement::value`] gives each element -- and the
    /// JSON and dump writers emit it identically.
    ByteArray {
        element: ByteElement,
        bytes: Vec<u8>,
    },
    Object(Vec<TypeField>),
    Map(Vec<TypeMapEntry>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeField {
    pub name: String,
    pub value: TypeValue,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeMapEntry {
    pub key: TypeValue,
    pub value: TypeValue,
}

impl SerializedFile {
    fn prepare_cached_object(
        &self,
        object_index: usize,
        limits: TypeTreeReadLimits,
        cache: &mut FileLayoutCache<'_>,
    ) -> Result<(
        &TypeTree,
        TypeTreeLayout,
        usize,
        EndianReader<super::source::RegionCursor>,
        u64,
    )> {
        let object = self.objects.get(object_index).ok_or_else(|| {
            Error::invalid_data(format!(
                "serialized object index {object_index} is out of range"
            ))
        })?;
        let type_index = object.serialized_type_index.ok_or_else(|| {
            Error::unsupported(format!(
                "serialized object {} has no matching type metadata",
                object.path_id
            ))
        })?;
        let kind = self.types.get(type_index).ok_or_else(|| {
            Error::unsupported(format!(
                "serialized object {} has no type tree",
                object.path_id
            ))
        })?;
        let tree = kind.type_tree.as_ref().ok_or_else(|| {
            Error::unsupported(format!(
                "serialized object {} has no type tree",
                object.path_id
            ))
        })?;
        let (layout, layout_bytes) = cache.get_or_build(
            type_index,
            kind,
            &tree.nodes,
            limits.maximum_materialized_bytes,
        )?;
        let payload = self.object_region(object_index)?;
        let endian = if self.header.endianness == 0 {
            Endian::Little
        } else {
            Endian::Big
        };
        Ok((
            tree,
            layout,
            layout_bytes,
            EndianReader::new(payload.cursor(), endian),
            object.byte_start,
        ))
    }

    pub(crate) fn read_type_tree_value_with_cache(
        &self,
        object_index: usize,
        limits: TypeTreeReadLimits,
        cache: &mut FileLayoutCache<'_>,
    ) -> Result<TypeValue> {
        let (tree, layout, layout_bytes, reader, byte_start) =
            self.prepare_cached_object(object_index, limits, cache)?;
        read_type_tree_measured_with_layout(
            tree,
            layout,
            layout_bytes,
            reader,
            byte_start,
            limits,
            &self.reference_types,
        )
        .map(|(value, _)| value)
    }

    pub(crate) fn read_type_tree_root_field_with_cache(
        &self,
        object_index: usize,
        field_name: &str,
        limits: TypeTreeReadLimits,
        cache: &mut FileLayoutCache<'_>,
    ) -> Result<Option<TypeValue>> {
        let (tree, layout, layout_bytes, reader, byte_start) =
            self.prepare_cached_object(object_index, limits, cache)?;
        read_type_tree_root_field_with_layout(
            tree,
            layout,
            layout_bytes,
            reader,
            byte_start,
            limits,
            &self.reference_types,
            field_name,
        )
    }

    #[allow(dead_code)]
    pub fn read_type_tree_value_with_limits(
        &self,
        object_index: usize,
        limits: TypeTreeReadLimits,
    ) -> Result<TypeValue> {
        let object = self.objects.get(object_index).ok_or_else(|| {
            Error::invalid_data(format!(
                "serialized object index {object_index} is out of range"
            ))
        })?;
        let type_index = object.serialized_type_index.ok_or_else(|| {
            Error::unsupported(format!(
                "serialized object {} has no matching type metadata",
                object.path_id
            ))
        })?;
        let tree = self
            .types
            .get(type_index)
            .and_then(|kind| kind.type_tree.as_ref())
            .ok_or_else(|| {
                Error::unsupported(format!(
                    "serialized object {} has no type tree",
                    object.path_id
                ))
            })?;
        self.read_type_tree_value_with_tree(object_index, tree, limits)
    }

    /// Reads one object with a caller-supplied `TypeTree` instead of the
    /// tree the file embeds for its type.
    ///
    /// Player builds strip type trees, and a `MonoBehaviour`'s script layout
    /// normally comes from resolving its `m_Script` against the managed
    /// metadata of the whole asset set. A caller that already knows the
    /// layout -- it reads one known script type, or tries a few candidate
    /// layouts -- can read the object from this file alone. Nothing is
    /// resolved: neither the object's own type metadata nor `m_Script` is
    /// consulted, so the object may come from a file without type trees.
    ///
    /// The read is otherwise [`Self::read_type_tree_value_with_limits`]: the
    /// file's endianness, the object's absolute alignment and the file's
    /// reference types apply, `tree` is validated and bounded like an
    /// embedded one, and it must consume the payload exactly. A tree that
    /// does not describe the object therefore fails -- `Unsupported` when
    /// bytes are left over, an end-of-input error when it reads past the
    /// payload -- rather than returning a partial value, which also makes
    /// this usable to tell candidate layouts apart.
    #[allow(dead_code)]
    pub fn read_type_tree_value_with_tree(
        &self,
        object_index: usize,
        tree: &TypeTree,
        limits: TypeTreeReadLimits,
    ) -> Result<TypeValue> {
        let object = self.objects.get(object_index).ok_or_else(|| {
            Error::invalid_data(format!(
                "serialized object index {object_index} is out of range"
            ))
        })?;
        let payload = self.object_region(object_index)?;
        let endian = if self.header.endianness == 0 {
            Endian::Little
        } else {
            Endian::Big
        };
        read_type_tree_from_reader_with_reference_types(
            tree,
            EndianReader::new(payload.cursor(), endian),
            object.byte_start,
            limits,
            &self.reference_types,
        )
    }
}

#[allow(dead_code)]
pub fn read_type_tree_from_reader_with_reference_types<R: Read + Seek>(
    tree: &TypeTree,
    reader: EndianReader<R>,
    absolute_start: u64,
    limits: TypeTreeReadLimits,
    reference_types: &[SerializedType],
) -> Result<TypeValue> {
    read_type_tree_measured(tree, reader, absolute_start, limits, reference_types)
        .map(|(value, _)| value)
}

/// The full read, also returning the materialized bytes it charged.
#[allow(dead_code)]
fn read_type_tree_measured<R: Read + Seek>(
    tree: &TypeTree,
    reader: EndianReader<R>,
    absolute_start: u64,
    limits: TypeTreeReadLimits,
    reference_types: &[SerializedType],
) -> Result<(TypeValue, usize)> {
    let (layout, layout_bytes) = TypeTreeLayout::new_bounded(
        &tree.nodes,
        0,
        limits.maximum_materialized_bytes,
        "TypeTree subtree index",
    )?;
    read_type_tree_measured_with_layout(
        tree,
        layout,
        layout_bytes,
        reader,
        absolute_start,
        limits,
        reference_types,
    )
}

fn read_type_tree_measured_with_layout<R: Read + Seek>(
    tree: &TypeTree,
    layout: TypeTreeLayout,
    layout_bytes: usize,
    reader: EndianReader<R>,
    absolute_start: u64,
    limits: TypeTreeReadLimits,
    reference_types: &[SerializedType],
) -> Result<(TypeValue, usize)> {
    let mut parser = TypeTreeValueReader {
        nodes: &tree.nodes,
        layout,
        reader,
        absolute_start,
        limits,
        values_read: 0,
        materialized_bytes: layout_bytes,
        reference_types,
        reference_type_lookup: None,
        reference_type_layouts: None,
        has_registry: false,
    };
    let (value, next) = parser.read_node(0, 0)?;
    if next != tree.nodes.len() {
        return Err(Error::invalid_data(format!(
            "type tree root covers {next} of {} nodes",
            tree.nodes.len()
        )));
    }
    let consumed = parser.reader.position()?;
    let length = parser.reader.len()?;
    if consumed != length {
        // The tree was walked to its last node, so the layout it describes was
        // read in full and what remains is data the tree does not describe.
        // The managed-references registry a `SerializeReference` field writes
        // after the body is read above when the tree declares one, so what is
        // left here is a tree that does not match its object -- most often a
        // supplied schema built from an assembly that has since changed, or
        // one whose generator dropped a field. Declining says that, where a
        // byte mismatch would describe the reader instead of the asset.
        return Err(Error::unsupported(format!(
            "type tree describes {consumed} of {length} object bytes; the tree does \
             not match this object"
        )));
    }
    Ok((value, parser.materialized_bytes))
}

#[allow(clippy::too_many_arguments)]
fn read_type_tree_root_field_with_layout<R: Read + Seek>(
    tree: &TypeTree,
    layout: TypeTreeLayout,
    layout_bytes: usize,
    reader: EndianReader<R>,
    absolute_start: u64,
    limits: TypeTreeReadLimits,
    reference_types: &[SerializedType],
    field_name: &str,
) -> Result<Option<TypeValue>> {
    let mut parser = TypeTreeValueReader {
        nodes: &tree.nodes,
        layout,
        reader,
        absolute_start,
        limits,
        values_read: 0,
        materialized_bytes: layout_bytes,
        reference_types,
        reference_type_lookup: None,
        reference_type_layouts: None,
        has_registry: false,
    };
    let (value, next) = parser.read_root_field(0, field_name)?;
    if next != tree.nodes.len() {
        return Err(Error::invalid_data(format!(
            "type tree root covers {next} of {} nodes",
            tree.nodes.len()
        )));
    }
    let consumed = parser.reader.position()?;
    let length = parser.reader.len()?;
    if consumed != length {
        return Err(Error::unsupported(format!(
            "type tree describes {consumed} of {length} object bytes; the tree does \
             not match this object"
        )));
    }
    Ok(value)
}

#[derive(Debug, Clone, Copy)]
struct ReferenceTypeLookupEntry<'a> {
    class_name: &'a str,
    namespace: &'a str,
    assembly_name: &'a str,
    index: usize,
}

impl ReferenceTypeLookupEntry<'_> {
    fn key(&self) -> (&str, &str, &str) {
        (self.class_name, self.namespace, self.assembly_name)
    }
}

struct TypeTreeValueReader<'a, R> {
    nodes: &'a [TypeTreeNode],
    layout: TypeTreeLayout,
    reader: EndianReader<R>,
    absolute_start: u64,
    limits: TypeTreeReadLimits,
    values_read: usize,
    materialized_bytes: usize,
    /// The file's reference types, which is where the layout of a
    /// `SerializeReference` value comes from.
    reference_types: &'a [SerializedType],
    /// Built only when a registry entry names a non-null type. Entries are
    /// sorted by identity and then source index, so binary lookup preserves the
    /// old first-declaration-wins behavior without scanning all reference types
    /// for every `rid`.
    reference_type_lookup: Option<Vec<ReferenceTypeLookupEntry<'a>>>,
    /// Built lazily for reference types that actually occur in the payload.
    /// The cached layout is also the proof that the referenced tree shape was
    /// validated, so repeated entries never rescan that schema.
    reference_type_layouts: Option<Vec<Option<TypeTreeLayout>>>,
    /// Unity writes one registry per object, at the outermost level. A
    /// reference type's own tree can declare another, and reading that one
    /// would consume bytes that are not there.
    has_registry: bool,
}

impl<'a, R: Read + Seek> TypeTreeValueReader<'a, R> {
    /// Reads a value that no container holds -- the root, a projected field,
    /// or a temporary -- and charges its own `TypeValue` slot.
    fn read_node(&mut self, index: usize, depth: usize) -> Result<(TypeValue, usize)> {
        self.read_value(index, depth, true)
    }

    /// Reads a value into a slot its container already charged for: an array
    /// element, a record field, or a map key or value. Charging the slot again
    /// here would count every contained value twice.
    fn read_slot(&mut self, index: usize, depth: usize) -> Result<(TypeValue, usize)> {
        self.read_value(index, depth, false)
    }

    fn read_value(
        &mut self,
        index: usize,
        depth: usize,
        charge_slot: bool,
    ) -> Result<(TypeValue, usize)> {
        self.visit_node(depth, charge_slot)?;

        let node = self.nodes.get(index).ok_or_else(|| {
            Error::invalid_data(format!("type tree node index {index} is out of range"))
        })?;
        let kind = ValueKind::from_type_name(&node.type_name);
        let mut align = node.meta_flags & ALIGN_BYTES_FLAG != 0;
        let subtree_end = self.layout.subtree_end(index);

        let (value, next) = match kind {
            ValueKind::Signed8 => (
                TypeValue::Signed(i64::from(self.reader.read_i8()?)),
                index + 1,
            ),
            ValueKind::Unsigned8 => (
                TypeValue::Unsigned(u64::from(self.reader.read_u8()?)),
                index + 1,
            ),
            ValueKind::Character => (
                TypeValue::Character(self.read_character(node.byte_size)?),
                index + 1,
            ),
            ValueKind::Unsigned16 => (
                TypeValue::Unsigned(u64::from(self.reader.read_u16()?)),
                index + 1,
            ),
            ValueKind::Signed16 => (
                TypeValue::Signed(i64::from(self.reader.read_i16()?)),
                index + 1,
            ),
            ValueKind::Signed32 => (
                TypeValue::Signed(i64::from(self.reader.read_i32()?)),
                index + 1,
            ),
            ValueKind::Unsigned32 => (
                TypeValue::Unsigned(u64::from(self.reader.read_u32()?)),
                index + 1,
            ),
            ValueKind::Signed64 => (TypeValue::Signed(self.reader.read_i64()?), index + 1),
            ValueKind::Unsigned64 => (TypeValue::Unsigned(self.reader.read_u64()?), index + 1),
            ValueKind::Float32 => (TypeValue::Float32(self.reader.read_f32()?), index + 1),
            ValueKind::Float64 => (TypeValue::Float(self.reader.read_f64()?), index + 1),
            ValueKind::Boolean => (TypeValue::Boolean(self.reader.read_bool()?), index + 1),
            ValueKind::String if is_array_parent(self.nodes, index) => {
                validate_array_shape(self.nodes, &self.layout, index)?;
                let value = self.read_aligned_string()?;
                (TypeValue::String(value), subtree_end)
            }
            // A node named `string` is only Unity's string when an `Array` child
            // carries its bytes. Unity also emits `string` as an ordinary class
            // name -- `PropertyName`, the payload of `ExposedReference<T>`, is
            // one, and every Timeline asset that points at a scene object has
            // one. Both managed readers guard on it -- `TypeTreeHelper.cs:280`
            // and, in the JSON writer this payload is compared against,
            // `AssetStudioSession.cs:1013`
            // (`when i + 1 < nodes.Count && nodes[i + 1].m_Type == "Array"`) --
            // and let the rest fall through to their class branch. Treating them
            // all as strings rejected objects the reference reads.
            ValueKind::String => (self.read_class(index, depth)?, subtree_end),
            ValueKind::Map => {
                let (value, array_align) = self.read_map(index, depth)?;
                align |= array_align;
                (value, subtree_end)
            }
            ValueKind::TypelessData => {
                validate_typeless_shape(self.nodes, &self.layout, index)?;
                let length =
                    self.read_length(self.limits.maximum_typeless_bytes, "TypelessData byte")?;
                let offset = self.reader.position()?;
                self.skip_bytes(length, "TypelessData")?;
                let size = u64::try_from(length).expect("TypelessData length fits in u64");
                (TypeValue::TypelessData { offset, size }, subtree_end)
            }
            ValueKind::ReferencedObject => {
                (self.read_referenced_object(index, depth)?, subtree_end)
            }
            ValueKind::Other if is_array_parent(self.nodes, index) => {
                let (value, array_align) = self.read_array(index, depth)?;
                align |= array_align;
                (value, subtree_end)
            }
            ValueKind::Other => (self.read_class(index, depth)?, subtree_end),
        };

        if align {
            self.align(4)?;
        }
        Ok((value, next))
    }

    fn visit_node(&mut self, depth: usize, materialize: bool) -> Result<()> {
        if depth > self.limits.maximum_depth {
            return Err(Error::invalid_data(format!(
                "object type tree exceeds depth limit {}",
                self.limits.maximum_depth
            )));
        }
        self.values_read = self
            .values_read
            .checked_add(1)
            .ok_or_else(|| Error::invalid_data("type tree value count overflowed"))?;
        if self.values_read > self.limits.maximum_values {
            return Err(Error::invalid_data(format!(
                "object type tree exceeds value limit {}",
                self.limits.maximum_values
            )));
        }
        if materialize {
            self.charge_materialized(std::mem::size_of::<TypeValue>(), "type tree value storage")?;
        }
        Ok(())
    }

    fn read_root_field(
        &mut self,
        index: usize,
        field_name: &str,
    ) -> Result<(Option<TypeValue>, usize)> {
        self.visit_node(0, false)?;
        let root = self.nodes.get(index).ok_or_else(|| {
            Error::invalid_data(format!("type tree node index {index} is out of range"))
        })?;
        require_projectable_root(self.nodes, index, root)?;

        let root_level = root.level;
        let align = root.meta_flags & ALIGN_BYTES_FLAG != 0;
        let end = self.layout.subtree_end(index);
        let mut selected = None;
        let mut child = index + 1;
        while child < end {
            let node = &self.nodes[child];
            if node.level != root_level + 1 {
                return Err(Error::invalid_data(format!(
                    "type tree class child at index {child} has level {}, expected {}",
                    node.level,
                    root_level + 1
                )));
            }
            if node.type_name == MANAGED_REFERENCES_REGISTRY {
                if self.has_registry {
                    child = self.layout.subtree_end(child);
                    continue;
                }
                self.has_registry = true;
            }
            if selected.is_none() && node.field_name == field_name {
                let (value, next) = self.read_node(child, 1)?;
                selected = Some(value);
                child = next;
            } else {
                child = self.skip_node(child, 1)?;
            }
        }
        if align {
            self.align(4)?;
        }
        Ok((selected, end))
    }

    fn skip_node(&mut self, index: usize, depth: usize) -> Result<usize> {
        self.visit_node(depth, false)?;
        let node = self.nodes.get(index).ok_or_else(|| {
            Error::invalid_data(format!("type tree node index {index} is out of range"))
        })?;
        let kind = ValueKind::from_type_name(&node.type_name);
        let mut align = node.meta_flags & ALIGN_BYTES_FLAG != 0;
        let end = self.layout.subtree_end(index);
        let next = match kind {
            ValueKind::Signed8 => {
                self.reader.read_i8()?;
                index + 1
            }
            ValueKind::Unsigned8 | ValueKind::Boolean => {
                self.reader.read_u8()?;
                index + 1
            }
            ValueKind::Character => {
                self.read_character(node.byte_size)?;
                index + 1
            }
            ValueKind::Unsigned16 => {
                self.reader.read_u16()?;
                index + 1
            }
            ValueKind::Signed16 => {
                self.reader.read_i16()?;
                index + 1
            }
            ValueKind::Signed32 => {
                self.reader.read_i32()?;
                index + 1
            }
            ValueKind::Unsigned32 | ValueKind::Float32 => {
                self.reader.read_u32()?;
                index + 1
            }
            ValueKind::Signed64 => {
                self.reader.read_i64()?;
                index + 1
            }
            ValueKind::Unsigned64 | ValueKind::Float64 => {
                self.reader.read_u64()?;
                index + 1
            }
            ValueKind::String if is_array_parent(self.nodes, index) => {
                validate_array_shape(self.nodes, &self.layout, index)?;
                self.skip_aligned_string()?;
                end
            }
            ValueKind::String => {
                self.skip_class(index, depth)?;
                end
            }
            ValueKind::Map => {
                align |= self.skip_map(index, depth)?;
                end
            }
            ValueKind::TypelessData => {
                validate_typeless_shape(self.nodes, &self.layout, index)?;
                let length =
                    self.read_length(self.limits.maximum_typeless_bytes, "TypelessData byte")?;
                self.skip_bytes(length, "TypelessData")?;
                end
            }
            ValueKind::ReferencedObject => {
                self.skip_referenced_object(index, depth)?;
                end
            }
            ValueKind::Other if is_array_parent(self.nodes, index) => {
                align |= self.skip_array(index, depth)?;
                end
            }
            ValueKind::Other => {
                self.skip_class(index, depth)?;
                end
            }
        };
        if align {
            self.align(4)?;
        }
        Ok(next)
    }

    fn skip_class(&mut self, index: usize, depth: usize) -> Result<()> {
        let parent_level = self.nodes[index].level;
        let end = self.layout.subtree_end(index);
        let mut child = index + 1;
        while child < end {
            let node = &self.nodes[child];
            if node.level != parent_level + 1 {
                return Err(Error::invalid_data(format!(
                    "type tree class child at index {child} has level {}, expected {}",
                    node.level,
                    parent_level + 1
                )));
            }
            if node.type_name == MANAGED_REFERENCES_REGISTRY {
                if self.has_registry {
                    child = self.layout.subtree_end(child);
                    continue;
                }
                self.has_registry = true;
            }
            child = self.skip_node(child, depth + 1)?;
        }
        Ok(())
    }

    fn skip_referenced_object(&mut self, index: usize, depth: usize) -> Result<()> {
        let parent_level = self.nodes[index].level;
        let end = self.layout.subtree_end(index);
        let mut reference_type_index = None;
        let mut child = index + 1;
        while child < end {
            let node = &self.nodes[child];
            if node.level != parent_level + 1 {
                return Err(Error::invalid_data(format!(
                    "managed reference child at index {child} has level {}, expected {}",
                    node.level,
                    parent_level + 1
                )));
            }
            if node.type_name == REFERENCED_OBJECT_DATA {
                let reference_type_index = reference_type_index.ok_or_else(|| {
                    Error::invalid_data("managed reference stores its data before naming its type")
                })?;
                if let Some(tree_index) = reference_type_index {
                    self.skip_reference_type(tree_index, depth + 1)?;
                }
                child = self.layout.subtree_end(child);
                continue;
            }
            if node.type_name == REFERENCED_MANAGED_TYPE {
                let (value, next) = self.read_node(child, depth + 1)?;
                reference_type_index =
                    Some(self.reference_type_index(managed_type_identity(&value)?)?);
                child = next;
            } else {
                child = self.skip_node(child, depth + 1)?;
            }
        }
        Ok(())
    }

    fn skip_reference_type(&mut self, tree_index: usize, depth: usize) -> Result<()> {
        let layout = self.reference_type_layout(tree_index)?;
        let tree = self
            .reference_types
            .get(tree_index)
            .ok_or_else(|| Error::invalid_data("reference type index is out of range"))?
            .type_tree
            .as_ref()
            .ok_or_else(|| {
                Error::unsupported(format!(
                    "reference type {tree_index} carries no type tree, so its stored \
                     value has no stated layout"
                ))
            })?;
        let tree_nodes: &'a [TypeTreeNode] = &tree.nodes;
        let outer = self.nodes;
        let outer_layout = std::mem::replace(&mut self.layout, layout);
        self.nodes = tree_nodes;
        let result = self.skip_node(0, depth);
        self.nodes = outer;
        self.layout = outer_layout;
        let next = result?;
        if next != tree_nodes.len() {
            return Err(Error::invalid_data(format!(
                "reference type root covers {next} of {} nodes",
                tree_nodes.len()
            )));
        }
        Ok(())
    }

    fn skip_array(&mut self, index: usize, depth: usize) -> Result<bool> {
        let shape = validate_array_shape(self.nodes, &self.layout, index)?;
        if self.byte_element(shape.data_index).is_some() {
            let count = self.read_byte_array_length(depth)?;
            self.require_remaining(count)?;
            self.skip_bytes(count, "type tree byte array")?;
            return Ok(shape.align);
        }
        let count = self.read_length(self.limits.maximum_array_elements, "array element")?;
        for _ in 0..count {
            self.skip_node(shape.data_index, depth + 1)?;
        }
        Ok(shape.align)
    }

    fn skip_map(&mut self, index: usize, depth: usize) -> Result<bool> {
        let shape = validate_map_shape(self.nodes, &self.layout, index)?;
        let count = self.read_length(self.limits.maximum_array_elements, "map entry")?;
        for _ in 0..count {
            self.skip_node(shape.first_index, depth + 1)?;
            self.skip_node(shape.second_index, depth + 1)?;
        }
        Ok(shape.align)
    }

    fn skip_aligned_string(&mut self) -> Result<()> {
        let length = self.read_length(self.limits.maximum_string_bytes, "type tree string byte")?;
        self.skip_bytes(length, "type tree string")?;
        if length != 0 {
            self.align(4)?;
        }
        Ok(())
    }

    fn skip_bytes(&mut self, length: usize, field: &str) -> Result<()> {
        let start = self.reader.position()?;
        let length = u64::try_from(length)
            .map_err(|_| Error::invalid_data(format!("{field} length does not fit in u64")))?;
        let end = start
            .checked_add(length)
            .ok_or_else(|| Error::invalid_data(format!("{field} range overflowed")))?;
        if end > self.reader.len()? {
            return Err(Error::invalid_data(format!(
                "{field} extends past the object payload"
            )));
        }
        self.reader.set_position(end)
    }

    /// Counts the direct children of `index`, checking that each sits one
    /// level below it.
    fn count_children(&self, index: usize, label: &str) -> Result<usize> {
        let parent_level = self.nodes[index].level;
        let end = self.layout.subtree_end(index);
        let mut child_count = 0_usize;
        let mut child = index + 1;
        while child < end {
            let node = &self.nodes[child];
            if node.level != parent_level + 1 {
                return Err(Error::invalid_data(format!(
                    "{label} child at index {child} has level {}, expected {}",
                    node.level,
                    parent_level + 1
                )));
            }
            child_count = child_count
                .checked_add(1)
                .ok_or_else(|| Error::invalid_data("type tree field count overflowed"))?;
            child = self.layout.subtree_end(child);
        }
        Ok(child_count)
    }

    /// Charges and reserves the field slots of one record up front.
    fn reserve_fields(&mut self, child_count: usize, field: &str) -> Result<Vec<TypeField>> {
        self.charge_capacity::<TypeField>(child_count, field)?;
        let mut fields = Vec::new();
        fields.try_reserve_exact(child_count).map_err(|error| {
            Error::invalid_data(format!(
                "cannot allocate {child_count} type tree fields: {error}"
            ))
        })?;
        Ok(fields)
    }

    fn read_class(&mut self, index: usize, depth: usize) -> Result<TypeValue> {
        let end = self.layout.subtree_end(index);
        let child_count = self.count_children(index, "type tree class")?;
        let mut fields = self.reserve_fields(child_count, "type tree field storage")?;

        let mut child = index + 1;
        while child < end {
            let node = &self.nodes[child];
            if node.type_name == MANAGED_REFERENCES_REGISTRY {
                if self.has_registry {
                    // Unity wrote one registry, at the outermost level. This is
                    // a second declaration of the same thing, and reading it
                    // would consume bytes belonging to whatever follows.
                    child = self.layout.subtree_end(child);
                    continue;
                }
                self.has_registry = true;
            }
            let name = self.clone_field_name(&node.field_name)?;
            let (value, next) = self.read_slot(child, depth + 1)?;
            fields.push(TypeField { name, value });
            child = next;
        }
        Ok(TypeValue::Object(fields))
    }

    /// Reads one registry entry: its `rid`, the managed type it names, and the
    /// stored value laid out by that type's own tree.
    fn read_referenced_object(&mut self, index: usize, depth: usize) -> Result<TypeValue> {
        let end = self.layout.subtree_end(index);
        // A null entry leaves its data slot unused, but the slot is allocated
        // either way, so the capacity is what is charged.
        let child_count = self.count_children(index, "managed reference")?;
        let mut fields = self.reserve_fields(child_count, "managed reference field storage")?;
        // `Some(None)` is a declared null reference; outer `None` means the
        // entry has not named its type yet.
        let mut reference_type_index = None;
        let mut child = index + 1;
        while child < end {
            let node = &self.nodes[child];
            let name = self.clone_field_name(&node.field_name)?;
            if node.type_name == REFERENCED_OBJECT_DATA {
                let reference_type_index = reference_type_index.ok_or_else(|| {
                    Error::invalid_data("managed reference stores its data before naming its type")
                })?;
                // An entry naming no class is Unity's null reference. It
                // stores nothing, and the field is left out rather than
                // invented.
                if let Some(tree_index) = reference_type_index {
                    let value = self.read_reference_type(tree_index, depth + 1)?;
                    fields.push(TypeField { name, value });
                }
                child = self.layout.subtree_end(child);
                continue;
            }
            let (value, next) = self.read_slot(child, depth + 1)?;
            if node.type_name == REFERENCED_MANAGED_TYPE {
                reference_type_index =
                    Some(self.reference_type_index(managed_type_identity(&value)?)?);
            }
            fields.push(TypeField { name, value });
            child = next;
        }
        Ok(TypeValue::Object(fields))
    }

    /// Finds the reference type an entry names, or `None` for a null entry.
    fn reference_type_index(
        &mut self,
        (class_name, namespace, assembly_name): (&str, &str, &str),
    ) -> Result<Option<usize>> {
        if class_name.is_empty() {
            return Ok(None);
        }
        self.ensure_reference_type_lookup()?;
        let lookup = self
            .reference_type_lookup
            .as_ref()
            .expect("reference-type lookup was initialized");
        let key = (class_name, namespace, assembly_name);
        let offset = lookup.partition_point(|entry| entry.key() < key);
        match lookup.get(offset).filter(|entry| entry.key() == key) {
            Some(entry) => Ok(Some(entry.index)),
            None => {
                // Declining rather than skipping: the entry's bytes are in the
                // stream and their length is only known from the layout, so
                // there is no way to step over what cannot be read.
                Err(Error::unsupported(format!(
                    "managed reference names an undeclared type (namespace {} bytes, class {} bytes, assembly {} bytes), which the file does not declare",
                    namespace.len(),
                    class_name.len(),
                    assembly_name.len()
                )))
            }
        }
    }

    fn ensure_reference_type_lookup(&mut self) -> Result<()> {
        if self.reference_type_lookup.is_some() {
            return Ok(());
        }
        let count = self
            .reference_types
            .iter()
            .filter(|kind| {
                kind.class_name.is_some()
                    && kind.namespace.is_some()
                    && kind.assembly_name.is_some()
            })
            .count();
        self.charge_capacity::<ReferenceTypeLookupEntry<'a>>(
            count,
            "reference-type lookup storage",
        )?;
        let mut lookup = Vec::new();
        lookup.try_reserve_exact(count).map_err(|error| {
            Error::invalid_data(format!(
                "cannot allocate {count} reference-type lookup entries: {error}"
            ))
        })?;
        for (index, kind) in self.reference_types.iter().enumerate() {
            let (Some(class_name), Some(namespace), Some(assembly_name)) = (
                kind.class_name.as_deref(),
                kind.namespace.as_deref(),
                kind.assembly_name.as_deref(),
            ) else {
                continue;
            };
            lookup.push(ReferenceTypeLookupEntry {
                class_name,
                namespace,
                assembly_name,
                index,
            });
        }
        lookup.sort_unstable_by(|left, right| {
            left.key()
                .cmp(&right.key())
                .then_with(|| left.index.cmp(&right.index))
        });
        self.reference_type_lookup = Some(lookup);
        Ok(())
    }

    fn ensure_reference_type_layout_cache(&mut self) -> Result<()> {
        if self.reference_type_layouts.is_some() {
            return Ok(());
        }
        let count = self.reference_types.len();
        self.charge_capacity::<Option<TypeTreeLayout>>(
            count,
            "reference-type subtree layout cache",
        )?;
        let mut layouts = Vec::new();
        layouts.try_reserve_exact(count).map_err(|error| {
            Error::invalid_data(format!(
                "cannot allocate {count} reference-type subtree layout entries: {error}"
            ))
        })?;
        layouts.resize_with(count, || None);
        self.reference_type_layouts = Some(layouts);
        Ok(())
    }

    fn reference_type_layout(&mut self, tree_index: usize) -> Result<TypeTreeLayout> {
        self.ensure_reference_type_layout_cache()?;
        if let Some(layout) = self
            .reference_type_layouts
            .as_ref()
            .and_then(|layouts| layouts.get(tree_index))
            .and_then(Option::as_ref)
        {
            return Ok(layout.clone());
        }
        let nodes = &self
            .reference_types
            .get(tree_index)
            .ok_or_else(|| Error::invalid_data("reference type index is out of range"))?
            .type_tree
            .as_ref()
            .ok_or_else(|| {
                Error::unsupported(format!(
                    "reference type {tree_index} carries no type tree, so its stored value has no stated layout"
                ))
            })?
            .nodes;
        let (layout, index_bytes) = TypeTreeLayout::new_bounded(
            nodes,
            self.materialized_bytes,
            self.limits.maximum_materialized_bytes,
            "reference-type subtree index",
        )?;
        self.charge_materialized(index_bytes, "reference-type subtree index storage")?;
        self.reference_type_layouts
            .as_mut()
            .expect("reference-type subtree layout cache was initialized")[tree_index] =
            Some(layout.clone());
        Ok(layout)
    }

    /// Reads the value one registry entry stores, into the `data` field slot
    /// the entry already charged for.
    fn read_reference_type(&mut self, tree_index: usize, depth: usize) -> Result<TypeValue> {
        let layout = self.reference_type_layout(tree_index)?;
        let tree = self
            .reference_types
            .get(tree_index)
            .ok_or_else(|| Error::invalid_data("reference type index is out of range"))?
            .type_tree
            .as_ref()
            .ok_or_else(|| {
                Error::unsupported(format!(
                    "reference type {tree_index} carries no type tree, so its stored \
                     value has no stated layout"
                ))
            })?;
        let tree_nodes: &'a [TypeTreeNode] = &tree.nodes;
        // The stored value is laid out by another tree entirely, so the node
        // slice and its boundary index are swapped for the duration and put
        // back however this ends.
        let outer = self.nodes;
        let outer_layout = std::mem::replace(&mut self.layout, layout);
        self.nodes = tree_nodes;
        let result = self.read_slot(0, depth);
        self.nodes = outer;
        self.layout = outer_layout;
        let (value, next) = result?;
        if next != tree_nodes.len() {
            return Err(Error::invalid_data(format!(
                "reference type root covers {next} of {} nodes",
                tree_nodes.len()
            )));
        }
        Ok(value)
    }

    fn read_array(&mut self, index: usize, depth: usize) -> Result<(TypeValue, bool)> {
        let shape = validate_array_shape(self.nodes, &self.layout, index)?;
        if let Some(element) = self.byte_element(shape.data_index) {
            let bytes = self.read_byte_array(depth)?;
            return Ok((TypeValue::ByteArray { element, bytes }, shape.align));
        }
        let count = self.read_length(self.limits.maximum_array_elements, "array element")?;
        self.charge_capacity::<TypeValue>(count, "type tree array storage")?;
        let mut values = Vec::new();
        values.try_reserve_exact(count).map_err(|error| {
            Error::invalid_data(format!("cannot allocate {count} array values: {error}"))
        })?;
        for _ in 0..count {
            values.push(self.read_slot(shape.data_index, depth + 1)?.0);
        }
        Ok((TypeValue::Array(values), shape.align))
    }

    /// The element type of an array whose bytes can be kept as they are, or
    /// `None` for an array that has to be read element by element.
    ///
    /// Only an unaligned leaf `UInt8`, `SInt8`, or one-byte `char` qualifies:
    /// an aligned element would need padding after every byte, a `char` of
    /// another or undeclared size is not one byte, and a `bool` has to be
    /// checked one byte at a time.
    fn byte_element(&self, data_index: usize) -> Option<ByteElement> {
        let data = self.nodes.get(data_index)?;
        if data.meta_flags & ALIGN_BYTES_FLAG != 0
            || self.layout.subtree_end(data_index) != data_index.checked_add(1)?
        {
            return None;
        }
        match ValueKind::from_type_name(&data.type_name) {
            ValueKind::Unsigned8 => Some(ByteElement::Unsigned8),
            ValueKind::Signed8 => Some(ByteElement::Signed8),
            ValueKind::Character if data.byte_size == 1 => Some(ByteElement::Character8),
            _ => None,
        }
    }

    /// Reads a byte array's length and applies the limits its elements would
    /// have met element by element: one byte array counts as one value, its
    /// length is bounded by `maximum_byte_array_bytes`, and a non-empty one
    /// still has elements one level deeper.
    fn read_byte_array_length(&mut self, depth: usize) -> Result<usize> {
        let length = checked_length(self.reader.read_i32()?, "type tree byte array")?;
        if length > self.limits.maximum_byte_array_bytes {
            return Err(Error::invalid_data(format!(
                "type tree byte array length {length} exceeds limit {} \
                 (maximum_byte_array_bytes)",
                self.limits.maximum_byte_array_bytes
            )));
        }
        if length != 0 && depth.saturating_add(1) > self.limits.maximum_depth {
            return Err(Error::invalid_data(format!(
                "object type tree exceeds depth limit {}",
                self.limits.maximum_depth
            )));
        }
        Ok(length)
    }

    /// Fails with end of input, before anything is allocated, when fewer than
    /// `length` bytes remain.
    fn require_remaining(&mut self, length: usize) -> Result<()> {
        let remaining = self.reader.remaining()?;
        if u64::try_from(length).map_or(true, |length| length > remaining) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!("type tree byte array needs {length} bytes but only {remaining} remain"),
            )
            .into());
        }
        Ok(())
    }

    /// Reads one byte array with a single bounded read, charging its capacity.
    fn read_byte_array(&mut self, depth: usize) -> Result<Vec<u8>> {
        let length = self.read_byte_array_length(depth)?;
        self.require_remaining(length)?;
        self.charge_materialized(length, "type tree byte array bytes")?;
        let bytes = self.reader.read_bytes(length)?;
        let slack = bytes.capacity().saturating_sub(length);
        if slack != 0 {
            self.charge_materialized(slack, "type tree byte array bytes")?;
        }
        Ok(bytes)
    }

    fn read_map(&mut self, index: usize, depth: usize) -> Result<(TypeValue, bool)> {
        let shape = validate_map_shape(self.nodes, &self.layout, index)?;
        let count = self.read_length(self.limits.maximum_array_elements, "map entry")?;
        self.charge_capacity::<TypeMapEntry>(count, "type tree map storage")?;
        let mut entries = Vec::new();
        entries.try_reserve_exact(count).map_err(|error| {
            Error::invalid_data(format!("cannot allocate {count} map entries: {error}"))
        })?;
        for _ in 0..count {
            let key = self.read_slot(shape.first_index, depth + 1)?.0;
            let value = self.read_slot(shape.second_index, depth + 1)?.0;
            entries.push(TypeMapEntry { key, value });
        }
        Ok((TypeValue::Map(entries), shape.align))
    }

    fn read_length(&mut self, maximum: usize, field: &str) -> Result<usize> {
        let length = checked_length(self.reader.read_i32()?, field)?;
        if length > maximum {
            return Err(Error::invalid_data(format!(
                "{field} count {length} exceeds limit {maximum}"
            )));
        }
        Ok(length)
    }

    fn read_aligned_string(&mut self) -> Result<String> {
        let length = self.read_length(self.limits.maximum_string_bytes, "type tree string byte")?;
        let value = self.reader.read_utf8(length)?;
        self.charge_materialized(value.capacity(), "decoded type tree string bytes")?;
        if length != 0 {
            self.align(4)?;
        }
        Ok(value)
    }

    /// Reads one `char` at the width its node declares.
    ///
    /// Unity's own trees give `char` a byte size of 1: it is the element of
    /// `string` and of byte vectors such as `Font.m_FontData`, and reading it
    /// as two bytes runs such a vector past the end of its object. A two-byte
    /// `char` is one UTF-16 unit. A node that states no size (-1, the default
    /// for caller-supplied schemas) keeps the two-byte read the managed reader
    /// applies to every `char`.
    fn read_character(&mut self, byte_size: i32) -> Result<u16> {
        match byte_size {
            1 => Ok(u16::from(self.reader.read_u8()?)),
            2 | -1 => self.reader.read_u16(),
            other => Err(Error::invalid_data(format!(
                "type tree char node declares {other} bytes, expected 1 or 2"
            ))),
        }
    }

    fn clone_field_name(&mut self, value: &str) -> Result<String> {
        self.charge_materialized(value.len(), "type tree field-name bytes")?;
        let mut output = String::new();
        output.try_reserve_exact(value.len()).map_err(|error| {
            Error::invalid_data(format!("cannot allocate a type tree field name: {error}"))
        })?;
        output.push_str(value);
        Ok(output)
    }

    fn charge_capacity<T>(&mut self, count: usize, field: &str) -> Result<()> {
        let bytes = count
            .checked_mul(std::mem::size_of::<T>())
            .ok_or_else(|| Error::invalid_data(format!("{field} overflowed")))?;
        self.charge_materialized(bytes, field)
    }

    fn charge_materialized(&mut self, additional: usize, field: &str) -> Result<()> {
        self.materialized_bytes = self
            .materialized_bytes
            .checked_add(additional)
            .ok_or_else(|| Error::invalid_data(format!("{field} budget overflowed")))?;
        if self.materialized_bytes > self.limits.maximum_materialized_bytes {
            return Err(Error::invalid_data(format!(
                "{field} raises materialized type tree bytes to {}, exceeding limit {}",
                self.materialized_bytes, self.limits.maximum_materialized_bytes
            )));
        }
        Ok(())
    }

    fn align(&mut self, alignment: u64) -> Result<()> {
        let relative_position = self.reader.position()?;
        let absolute_position = self
            .absolute_start
            .checked_add(relative_position)
            .ok_or_else(|| Error::invalid_data("object alignment position overflowed"))?;
        let remainder = absolute_position % alignment;
        if remainder == 0 {
            return Ok(());
        }
        let target = relative_position
            .checked_add(alignment - remainder)
            .ok_or_else(|| Error::invalid_data("object aligned position overflowed"))?;
        if target > self.reader.len()? {
            return Err(Error::invalid_data("object alignment exceeds its payload"));
        }
        self.reader.set_position(target)
    }
}

fn require_projectable_root(
    nodes: &[TypeTreeNode],
    index: usize,
    root: &TypeTreeNode,
) -> Result<()> {
    let kind = ValueKind::from_type_name(&root.type_name);
    let is_class = matches!(kind, ValueKind::Other)
        || matches!(kind, ValueKind::String) && !is_array_parent(nodes, index);
    if is_class {
        return Ok(());
    }
    Err(Error::invalid_data(
        "type tree root-field projection requires a record root",
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ValueKind {
    Signed8,
    Unsigned8,
    Character,
    Signed16,
    Unsigned16,
    Signed32,
    Unsigned32,
    Signed64,
    Unsigned64,
    Float32,
    Float64,
    Boolean,
    String,
    Map,
    TypelessData,
    /// One entry of a managed-references registry. Its `data` field has no
    /// children: the layout comes from the file's reference types.
    ReferencedObject,
    Other,
}

impl ValueKind {
    fn from_type_name(value: &str) -> Self {
        match value {
            "SInt8" => Self::Signed8,
            "UInt8" => Self::Unsigned8,
            "char" => Self::Character,
            "short" | "SInt16" => Self::Signed16,
            "UInt16" | "unsigned short" => Self::Unsigned16,
            "int" | "SInt32" => Self::Signed32,
            "UInt32" | "unsigned int" | "Type*" => Self::Unsigned32,
            "long long" | "SInt64" => Self::Signed64,
            "UInt64" | "unsigned long long" | "FileSize" => Self::Unsigned64,
            "float" => Self::Float32,
            "double" => Self::Float64,
            "bool" => Self::Boolean,
            "string" => Self::String,
            "map" => Self::Map,
            "TypelessData" => Self::TypelessData,
            "ReferencedObject" => Self::ReferencedObject,
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ArrayShape {
    data_index: usize,
    align: bool,
}

#[derive(Debug, Clone, Copy)]
struct MapShape {
    first_index: usize,
    second_index: usize,
    align: bool,
}

/// True when `index` carries its elements in an `Array` child, which is what
/// separates Unity's `string` from a class that merely happens to be named one.
///
/// The managed guards compare only the next node's type name; requiring it to
/// sit one level deeper additionally rejects an `Array` that is a sibling rather
/// than a child, a shape Unity does not emit.
pub(crate) fn is_array_parent(nodes: &[TypeTreeNode], index: usize) -> bool {
    nodes.get(index + 1).is_some_and(|node| {
        node.type_name == "Array" && node.level == nodes[index].level.saturating_add(1)
    })
}

fn validate_array_shape(
    nodes: &[TypeTreeNode],
    layout: &TypeTreeLayout,
    index: usize,
) -> Result<ArrayShape> {
    let parent = nodes
        .get(index)
        .ok_or_else(|| Error::invalid_data("array parent is outside the type tree"))?;
    let array_index = index
        .checked_add(1)
        .ok_or_else(|| Error::invalid_data("array node index overflowed"))?;
    let size_index = index
        .checked_add(2)
        .ok_or_else(|| Error::invalid_data("array size node index overflowed"))?;
    let data_index = index
        .checked_add(3)
        .ok_or_else(|| Error::invalid_data("array data node index overflowed"))?;
    let array = nodes.get(array_index).ok_or_else(|| {
        Error::invalid_data(format!("type tree node {index} is missing its Array node"))
    })?;
    let size = nodes.get(size_index).ok_or_else(|| {
        Error::invalid_data(format!(
            "type tree node {index} is missing its array size node"
        ))
    })?;
    let data = nodes.get(data_index).ok_or_else(|| {
        Error::invalid_data(format!(
            "type tree node {index} is missing its array data node"
        ))
    })?;
    let child_level = parent.level.saturating_add(1);
    let element_level = child_level.saturating_add(1);
    if array.type_name != "Array"
        || array.level != child_level
        || size.level != element_level
        || !matches!(size.type_name.as_str(), "int" | "SInt32")
        || data.level != element_level
    {
        return Err(Error::invalid_data(format!(
            "type tree node {index} has a malformed array schema"
        )));
    }
    if layout.subtree_end(data_index) != layout.subtree_end(index) {
        return Err(Error::invalid_data(format!(
            "type tree node {index} has fields after its array data schema"
        )));
    }
    Ok(ArrayShape {
        data_index,
        align: array.meta_flags & ALIGN_BYTES_FLAG != 0,
    })
}

fn validate_map_shape(
    nodes: &[TypeTreeNode],
    layout: &TypeTreeLayout,
    index: usize,
) -> Result<MapShape> {
    let array = validate_array_shape(nodes, layout, index)?;
    let pair_index = array.data_index;
    let pair = &nodes[pair_index];
    if pair.type_name != "pair" {
        return Err(Error::invalid_data(format!(
            "type tree map node {index} has {:?} instead of pair data",
            pair.type_name
        )));
    }
    let first_index = pair_index
        .checked_add(1)
        .ok_or_else(|| Error::invalid_data("map first node index overflowed"))?;
    let first = nodes
        .get(first_index)
        .ok_or_else(|| Error::invalid_data("type tree map is missing its first value"))?;
    if first.level != pair.level.saturating_add(1) {
        return Err(Error::invalid_data(
            "type tree map first value has an invalid level",
        ));
    }
    let second_index = layout.subtree_end(first_index);
    let second = nodes
        .get(second_index)
        .ok_or_else(|| Error::invalid_data("type tree map is missing its second value"))?;
    if second.level != pair.level.saturating_add(1)
        || layout.subtree_end(second_index) != layout.subtree_end(pair_index)
    {
        return Err(Error::invalid_data(
            "type tree map second value has an invalid shape",
        ));
    }
    Ok(MapShape {
        first_index,
        second_index,
        align: array.align,
    })
}

fn validate_typeless_shape(
    nodes: &[TypeTreeNode],
    layout: &TypeTreeLayout,
    index: usize,
) -> Result<()> {
    let parent = nodes
        .get(index)
        .ok_or_else(|| Error::invalid_data("TypelessData parent is outside the type tree"))?;
    let size_index = index
        .checked_add(1)
        .ok_or_else(|| Error::invalid_data("TypelessData size node index overflowed"))?;
    let data_index = index
        .checked_add(2)
        .ok_or_else(|| Error::invalid_data("TypelessData data node index overflowed"))?;
    let size = nodes.get(size_index).ok_or_else(|| {
        Error::invalid_data(format!(
            "TypelessData node {index} is missing its size field"
        ))
    })?;
    let data = nodes.get(data_index).ok_or_else(|| {
        Error::invalid_data(format!(
            "TypelessData node {index} is missing its data field"
        ))
    })?;
    let child_level = parent.level.saturating_add(1);
    if size.level != child_level
        || !matches!(size.type_name.as_str(), "int" | "SInt32")
        || data.level != child_level
        || !matches!(data.type_name.as_str(), "UInt8" | "SInt8" | "char")
        || layout.subtree_end(data_index) != layout.subtree_end(index)
    {
        return Err(Error::invalid_data(format!(
            "TypelessData node {index} has a malformed byte-array schema"
        )));
    }
    Ok(())
}

/// Checks that a node list describes one tree: a single level-0 root, and no
/// level jumping by more than one.
pub fn validate_tree_shape(nodes: &[TypeTreeNode]) -> Result<()> {
    let root = nodes
        .first()
        .ok_or_else(|| Error::invalid_data("type tree has no root node"))?;
    if root.level != 0 {
        return Err(Error::invalid_data(format!(
            "type tree root has level {}, expected 0",
            root.level
        )));
    }
    let mut previous = root.level;
    for (index, node) in nodes.iter().enumerate().skip(1) {
        if node.level == 0 {
            return Err(Error::invalid_data(format!(
                "type tree has a second root at node {index}"
            )));
        }
        if node.level > previous.saturating_add(1) {
            return Err(Error::invalid_data(format!(
                "type tree level jumps from {previous} to {} at node {index}",
                node.level
            )));
        }
        previous = node.level;
    }
    Ok(())
}
