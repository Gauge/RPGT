//! Reconstruct the supported subset of Unity's player layout from ECMA-335
//! fields. Reject unknown layouts and require an exact payload match.

mod pe;

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;

use super::format::monobehaviour::MonoScript;
use super::format::source::{Region, RegionCursor};
use super::format::type_tree::{TypeField, TypeValue};
use clrmeta::{reader::Reader, CodedIndex, CodedIndexKind, Metadata, TableId};

use super::IssueKind;
use IssueKind::{InvalidData, Limit, MissingManagedSchema, Unsupported};

/// BepInEx's Mono preloader calls this reflection method before loading plugins.
pub(crate) fn has_get_pe_kind(path: &std::path::Path) -> Result<bool> {
    pe::load(path).map(|(metadata, _)| module_has_get_pe_kind(&metadata))
}

pub(crate) fn image_has_get_pe_kind(bytes: &[u8]) -> bool {
    pe::from_image(bytes).is_ok_and(|(metadata, _)| module_has_get_pe_kind(&metadata))
}

fn module_has_get_pe_kind(metadata: &Metadata) -> bool {
    metadata.type_defs.iter().enumerate().any(|(index, ty)| {
        if metadata.strings.get(ty.type_namespace).ok() != Some("System.Reflection")
            || metadata.strings.get(ty.type_name).ok() != Some("Module")
        {
            return false;
        }
        let first = ty.method_list.saturating_sub(1) as usize;
        let end = metadata
            .type_defs
            .get(index + 1)
            .map_or(metadata.method_defs.len(), |next| {
                next.method_list.saturating_sub(1) as usize
            });
        metadata.method_defs.get(first..end).is_some_and(|methods| {
            methods.iter().any(|method| {
                method.flags & 0x17 == 0x06 // public instance method
                    && metadata.strings.get(method.name).ok() == Some("GetPEKind")
                    && metadata.blobs.get(method.signature).is_ok_and(|signature| {
                        signature.starts_with(&[0x20, 2, 1, 0x10, 0x11])
                    })
            })
        })
    })
}

type Result<T> = std::result::Result<T, IssueKind>;

const MAX_DEPTH: usize = 32;
const MAX_SCHEMA_NODES: usize = 4096;
const MAX_SCHEMAS: usize = 4096;
const MAX_TOTAL_SCHEMA_NODES: usize = 120_000;
const MAX_ASSEMBLIES: usize = 512;
const MAX_ASSEMBLY_COST: usize = 64 * 1024 * 1024;

pub(super) struct Managed {
    dirs: Vec<PathBuf>,
    assemblies: HashMap<String, Result<Arc<Assembly>>>,
    remaining_assemblies: usize,
    schemas: HashMap<SchemaKey, Result<Arc<Shape>>>,
    remaining_shapes: usize,
}

type SchemaKey = (String, String, String, Option<&'static str>);

struct Assembly {
    metadata: Metadata,
    attributes: HashMap<u32, Attributes>,
}

#[derive(Default)]
struct Attributes {
    serialize: bool,
    special: bool,
}

#[derive(Clone)]
struct Named {
    assembly: Arc<Assembly>,
    row: u32,
    arguments: Vec<Signature>,
}

#[derive(Clone)]
enum Signature {
    Primitive(Scalar),
    String,
    Array(Box<Self>),
    Type(Arc<Assembly>, CodedIndex, Vec<Self>),
    Skip,
}

#[derive(Clone, Copy)]
enum Scalar {
    I8,
    I16,
    I32,
    I64,
    Raw(usize),
}

impl Scalar {
    fn size(self) -> usize {
        match self {
            Self::I8 => 1,
            Self::I16 => 2,
            Self::I32 => 4,
            Self::I64 => 8,
            Self::Raw(size) => size,
        }
    }
}

enum Shape {
    Scalar(Scalar),
    String,
    Array { element: Box<Self>, aligned: bool },
    Object { fields: Vec<Field>, aligned: bool },
    Curve,
    Gradient,
    LocalizationMetadata,
}

struct Field {
    name: String,
    shape: Shape,
}

fn key(name: &str) -> &str {
    name.rsplit_once('.')
        .filter(|(_, ext)| ext.eq_ignore_ascii_case("dll"))
        .map_or(name, |(name, _)| name)
}

impl Managed {
    pub fn new(dirs: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut dirs: Vec<_> = dirs
            .into_iter()
            .filter(|dir| std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()))
            .collect();
        dirs.sort_unstable();
        Self {
            dirs,
            assemblies: HashMap::new(),
            remaining_assemblies: MAX_ASSEMBLY_COST,
            schemas: HashMap::new(),
            remaining_shapes: MAX_TOTAL_SCHEMA_NODES,
        }
    }

    fn resolve_shape(
        &mut self,
        script: &MonoScript,
        through: Option<&'static str>,
    ) -> Result<Arc<Shape>> {
        if self.dirs.is_empty() {
            return Err(MissingManagedSchema);
        }
        let identity = (
            script.assembly_name.clone(),
            script.namespace.clone(),
            script.class_name.clone(),
            through,
        );
        if !self.schemas.contains_key(&identity) {
            if self.schemas.len() >= MAX_SCHEMAS || self.remaining_shapes == 0 {
                return Err(Limit);
            }
            let mut budget = self.remaining_shapes.min(MAX_SCHEMA_NODES);
            let result = self.load_assembly(&identity.0).and_then(|assembly| {
                let row = find_type(&assembly, &identity.1, &identity.2)?;
                let named = Named {
                    assembly,
                    row,
                    arguments: Vec::new(),
                };
                let mut builder = Builder {
                    managed: self,
                    budget: &mut budget,
                };
                let fields = builder.fields(&named, 0, through)?;
                if let Some(field) = through {
                    if !fields.last().is_some_and(|last| {
                        last.name == field && matches!(last.shape, Shape::String)
                    }) {
                        return Err(IssueKind::MissingTextField);
                    }
                }
                if !builder.derives(
                    &named,
                    |ns, name| {
                        ns == "UnityEngine" && matches!(name, "MonoBehaviour" | "ScriptableObject")
                    },
                    0,
                )? {
                    return Err(Unsupported);
                }
                Ok(Arc::new(Shape::Object {
                    fields,
                    aligned: false,
                }))
            });
            if result.is_ok() {
                self.remaining_shapes -= self.remaining_shapes.min(MAX_SCHEMA_NODES) - budget;
            }
            self.schemas.insert(identity.clone(), result);
        }
        self.schemas
            .get(&identity)
            .ok_or(MissingManagedSchema)?
            .clone()
    }

    fn decode_shape(
        shape: &Shape,
        region: Region,
        big_endian: bool,
        through: Option<&'static str>,
    ) -> Result<TypeValue> {
        let decoder = Decoder::new(region, big_endian);
        if through.is_some() {
            decoder.display(shape)
        } else {
            decoder.decode(shape)
        }
    }

    pub fn read_locked(
        managed: &std::sync::Mutex<Self>,
        script: &MonoScript,
        region: Region,
        big_endian: bool,
        through: Option<&'static str>,
    ) -> Result<TypeValue> {
        let shape = {
            let mut guard = managed.lock().map_err(|_| InvalidData)?;
            guard.resolve_shape(script, through)?
        };
        Self::decode_shape(&shape, region, big_endian, through)
    }

    pub fn read(
        &mut self,
        script: &MonoScript,
        region: Region,
        big_endian: bool,
        through: Option<&'static str>,
    ) -> Result<TypeValue> {
        let shape = self.resolve_shape(script, through)?;
        Self::decode_shape(&shape, region, big_endian, through)
    }

    fn load_assembly(&mut self, name: &str) -> Result<Arc<Assembly>> {
        let stem = key(name);
        if stem.is_empty()
            || stem.len() > 128
            || stem == "."
            || stem == ".."
            || !stem
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ' '))
        {
            return Err(InvalidData);
        }
        let cache_key = stem.to_ascii_lowercase();
        if let Some(assembly) = self.assemblies.get(&cache_key) {
            return assembly.clone();
        }
        if self.assemblies.len() >= MAX_ASSEMBLIES || self.remaining_assemblies == 0 {
            return Err(Limit);
        }
        let result = self.load_uncached(stem);
        self.assemblies.insert(cache_key, result.clone());
        result
    }

    fn load_uncached(&mut self, stem: &str) -> Result<Arc<Assembly>> {
        let filename = format!("{stem}.dll");
        let mut files = self.dirs.iter().filter_map(|dir| {
            let file = dir.join(&filename);
            std::fs::symlink_metadata(&file)
                .is_ok_and(|meta| meta.is_file())
                .then_some(file)
        });
        let file = files.next().ok_or(MissingManagedSchema)?;
        if files.next().is_some() {
            return Err(MissingManagedSchema);
        }
        let (metadata, cost) = pe::load(&file)?;
        self.remaining_assemblies = self.remaining_assemblies.checked_sub(cost).ok_or(Limit)?;
        let mut attributes: HashMap<u32, Attributes> = HashMap::new();
        for attribute in &metadata.custom_attributes {
            if attribute.parent.table != Some(TableId::Field) {
                continue;
            }
            let Some(class) = attribute_class(&metadata, attribute.attr_type) else {
                continue;
            };
            if let Ok((namespace, name)) = type_name(&metadata, class) {
                if namespace == "UnityEngine" && name == "SerializeField" {
                    attributes
                        .entry(attribute.parent.row)
                        .or_default()
                        .serialize = true;
                }
                if matches!(
                    (namespace, name),
                    ("UnityEngine", "SerializeReference")
                        | ("System.Runtime.CompilerServices", "FixedBufferAttribute")
                ) {
                    attributes.entry(attribute.parent.row).or_default().special = true;
                }
            }
        }
        Ok(Arc::new(Assembly {
            metadata,
            attributes,
        }))
    }
}

fn at<T>(rows: &[T], row: u32) -> Option<&T> {
    rows.get(row.checked_sub(1)? as usize)
}

fn attribute_class(metadata: &Metadata, constructor: CodedIndex) -> Option<CodedIndex> {
    match constructor.table {
        Some(TableId::MemberRef) => Some(at(&metadata.member_refs, constructor.row)?.class),
        Some(TableId::MethodDef) => {
            // A constructor defined in the same DLL is a MethodDef, and
            // the owning TypeDef gives its attribute class. TypeDef method
            // ranges are ordered in a compressed metadata table.
            at(&metadata.method_defs, constructor.row)?;
            let owner = metadata
                .type_defs
                .partition_point(|ty| ty.method_list <= constructor.row);
            (owner != 0).then(|| coded(owner as u32))
        }
        _ => None,
    }
}

fn type_name(metadata: &Metadata, index: CodedIndex) -> Result<(&str, &str)> {
    let (ns, name) = match index.table {
        Some(TableId::TypeRef) => {
            let row = at(&metadata.type_refs, index.row).ok_or(InvalidData)?;
            (row.type_namespace, row.type_name)
        }
        Some(TableId::TypeDef) => {
            let row = at(&metadata.type_defs, index.row).ok_or(InvalidData)?;
            (row.type_namespace, row.type_name)
        }
        _ => return Err(Unsupported),
    };
    Ok((
        metadata.strings.get(ns).map_err(|_| InvalidData)?,
        metadata.strings.get(name).map_err(|_| InvalidData)?,
    ))
}

fn find_type(assembly: &Assembly, namespace: &str, name: &str) -> Result<u32> {
    let mut found = None;
    for (i, def) in assembly.metadata.type_defs.iter().enumerate() {
        let heap = &assembly.metadata.strings;
        if heap.get(def.type_name).ok() == Some(name)
            && heap.get(def.type_namespace).ok() == Some(namespace)
            && found.replace(i as u32 + 1).is_some()
        {
            return Err(MissingManagedSchema);
        }
    }
    found.ok_or(MissingManagedSchema)
}

fn coded(row: u32) -> CodedIndex {
    CodedIndex {
        table: Some(TableId::TypeDef),
        row,
    }
}

fn signature(
    reader: &mut Reader<'_>,
    assembly: &Arc<Assembly>,
    args: &[Signature],
    depth: usize,
) -> Result<Signature> {
    if depth == 12 {
        return Err(Limit);
    }
    let number = |r: &mut Reader<'_>| r.read_compressed_uint().map_err(|_| InvalidData);
    let type_index = |r: &mut Reader<'_>| {
        number(r).map(|index| CodedIndex::decode(CodedIndexKind::TypeDefOrRef, index))
    };
    let sig = match reader.read_u8().map_err(|_| InvalidData)? {
        0x02 | 0x04 | 0x05 => Signature::Primitive(Scalar::I8),
        0x03 | 0x06 | 0x07 => Signature::Primitive(Scalar::I16),
        0x08 | 0x09 => Signature::Primitive(Scalar::I32),
        0x0a | 0x0b => Signature::Primitive(Scalar::I64),
        0x0c => Signature::Primitive(Scalar::Raw(4)),
        0x0d => Signature::Primitive(Scalar::Raw(8)),
        0x0e => Signature::String,
        0x11 | 0x12 => Signature::Type(assembly.clone(), type_index(reader)?, Vec::new()),
        0x13 => args
            .get(number(reader)? as usize)
            .cloned()
            .ok_or(Unsupported)?,
        0x1d => Signature::Array(Box::new(signature(reader, assembly, args, depth + 1)?)),
        0x15 => {
            if !matches!(reader.read_u8().map_err(|_| InvalidData)?, 0x11 | 0x12) {
                return Err(InvalidData);
            }
            let ty = type_index(reader)?;
            let n = number(reader)?;
            let (namespace, name) = type_name(&assembly.metadata, ty)?;
            let list = (namespace, name) == ("System.Collections.Generic", "List`1");
            if !list && (namespace == "System" || namespace.starts_with("System.")) {
                return Ok(Signature::Skip);
            }
            if n != 1 {
                // Unity's only serialized generic collection is List<T>.
                // Also allow the single-parameter base of Localization tables.
                return Err(Unsupported);
            }
            let argument = signature(reader, assembly, args, depth + 1)?;
            if list {
                Signature::Array(Box::new(argument))
            } else {
                Signature::Type(assembly.clone(), ty, vec![argument])
            }
        }
        0x0f | 0x10 | 0x14 | 0x18 | 0x19 | 0x1c => Signature::Skip,
        _ => return Err(Unsupported),
    };
    Ok(sig)
}

struct Builder<'a> {
    managed: &'a mut Managed,
    budget: &'a mut usize,
}

impl Builder<'_> {
    fn charge(&mut self, depth: usize) -> Result<()> {
        if depth >= MAX_DEPTH || *self.budget == 0 {
            return Err(Limit);
        }
        *self.budget -= 1;
        Ok(())
    }

    fn resolve(
        &mut self,
        assembly: &Arc<Assembly>,
        index: CodedIndex,
        arguments: Vec<Signature>,
        depth: usize,
    ) -> Result<Named> {
        self.charge(depth)?;
        match index.table {
            Some(TableId::TypeDef) => Ok(Named {
                assembly: assembly.clone(),
                row: index.row,
                arguments,
            }),
            Some(TableId::TypeRef) => {
                let metadata = &assembly.metadata;
                let reference = at(&metadata.type_refs, index.row).ok_or(InvalidData)?;
                let (namespace, name) = type_name(metadata, index)?;
                if reference.resolution_scope.table == Some(TableId::TypeRef) {
                    let parent =
                        self.resolve(assembly, reference.resolution_scope, Vec::new(), depth + 1)?;
                    let metadata = &parent.assembly.metadata;
                    let mut matching = metadata.nested_classes.iter().filter(|row| {
                        row.enclosing_class == parent.row
                            && at(&metadata.type_defs, row.nested_class)
                                .and_then(|def| metadata.strings.get(def.type_name).ok())
                                == Some(name)
                    });
                    let row = matching.next().ok_or(MissingManagedSchema)?.nested_class;
                    if matching.next().is_some() {
                        return Err(MissingManagedSchema);
                    }
                    return Ok(Named {
                        assembly: parent.assembly,
                        row,
                        arguments,
                    });
                }
                let assembly = match reference.resolution_scope.table {
                    Some(TableId::AssemblyRef) => {
                        let external = at(&metadata.assembly_refs, reference.resolution_scope.row)
                            .ok_or(InvalidData)?;
                        self.managed.load_assembly(
                            metadata
                                .strings
                                .get(external.name)
                                .map_err(|_| InvalidData)?,
                        )?
                    }
                    Some(TableId::Module) => assembly.clone(),
                    _ => return Err(MissingManagedSchema),
                };
                let row = find_type(&assembly, namespace, name)?;
                Ok(Named {
                    assembly,
                    row,
                    arguments,
                })
            }
            _ => Err(Unsupported),
        }
    }

    fn base(&mut self, named: &Named) -> Result<Option<Signature>> {
        let metadata = &named.assembly.metadata;
        let base = at(&metadata.type_defs, named.row)
            .ok_or(InvalidData)?
            .extends;
        if base.is_null() {
            return Ok(None);
        }
        if base.table == Some(TableId::TypeSpec) {
            let spec = at(&metadata.type_specs, base.row).ok_or(InvalidData)?;
            let bytes = metadata
                .blobs
                .get(spec.signature)
                .map_err(|_| InvalidData)?;
            let mut reader = Reader::new(bytes);
            let sig = signature(&mut reader, &named.assembly, &named.arguments, 0)?;
            return Ok(Some(sig));
        }
        Ok(Some(Signature::Type(
            named.assembly.clone(),
            base,
            Vec::new(),
        )))
    }

    fn derives(
        &mut self,
        named: &Named,
        test: impl Fn(&str, &str) -> bool,
        depth: usize,
    ) -> Result<bool> {
        self.charge(depth)?;
        let (ns, name) = type_name(&named.assembly.metadata, coded(named.row))?;
        if test(ns, name) {
            return Ok(true);
        }
        let Some(Signature::Type(assembly, type_id, args)) = self.base(named)? else {
            return Ok(false);
        };
        let (ns, name) = type_name(&assembly.metadata, type_id)?;
        if test(ns, name) {
            return Ok(true);
        }
        if ns == "System" || ns == "UnityEngine" && name == "Object" {
            return Ok(false);
        }
        let base = self.resolve(&assembly, type_id, args, depth)?;
        self.derives(&base, test, depth + 1)
    }

    fn fields(&mut self, named: &Named, depth: usize, through: Option<&str>) -> Result<Vec<Field>> {
        self.charge(depth)?;
        let metadata = &named.assembly.metadata;
        let mut fields = Vec::new();
        if let Some(Signature::Type(assembly, index, args)) = self.base(named)? {
            let (ns, name) = type_name(&assembly.metadata, index)?;
            if !matches!(
                (ns, name),
                (
                    "UnityEngine",
                    "MonoBehaviour" | "ScriptableObject" | "Object"
                ) | ("System", "Object" | "ValueType" | "Enum")
            ) {
                let base = self.resolve(&assembly, index, args, depth)?;
                fields = self.fields(&base, depth + 1, through)?;
                if fields
                    .last()
                    .is_some_and(|field| through == Some(field.name.as_str()))
                {
                    return Ok(fields);
                }
            }
        }
        let row = at(&metadata.type_defs, named.row).ok_or(InvalidData)?;
        let start = row.field_list.checked_sub(1).ok_or(InvalidData)? as usize;
        let end = at(&metadata.type_defs, named.row + 1).map_or(metadata.fields.len(), |next| {
            next.field_list.saturating_sub(1) as usize
        });
        let own = metadata.fields.get(start..end).ok_or(InvalidData)?;
        if own.len() > MAX_SCHEMA_NODES {
            return Err(Limit);
        }
        for (i, field) in own.iter().enumerate() {
            let row = start as u32 + i as u32 + 1;
            // static, initonly, literal, notserialized
            if field.flags & 0x00f0 != 0 {
                continue;
            }
            let attributes = named.assembly.attributes.get(&row);
            if attributes.is_some_and(|a| a.special) {
                return Err(Unsupported);
            }
            if field.flags & 7 != 6 && !attributes.is_some_and(|a| a.serialize) {
                continue;
            }
            let name = metadata.strings.get(field.name).map_err(|_| InvalidData)?;
            if name.len() > 256 {
                return Err(Limit);
            }
            let bytes = metadata
                .blobs
                .get(field.signature)
                .map_err(|_| InvalidData)?;
            let mut reader = Reader::new(bytes);
            if reader.read_u8().map_err(|_| InvalidData)? != 0x06 {
                return Err(InvalidData);
            }
            let sig = signature(&mut reader, &named.assembly, &named.arguments, 0)?;
            let Some(shape) = self.shape(sig, named, depth + 1)? else {
                continue;
            };
            if fields.iter().any(|field| field.name == name) {
                return Err(Unsupported);
            }
            fields.push(Field {
                name: name.to_owned(),
                shape,
            });
            if through == Some(name) {
                break;
            }
        }
        Ok(fields)
    }

    fn shape(&mut self, sig: Signature, owner: &Named, depth: usize) -> Result<Option<Shape>> {
        self.charge(depth)?;
        let shape = match sig {
            Signature::Skip => return Ok(None),
            Signature::Primitive(value) => Shape::Scalar(value),
            Signature::String => Shape::String,
            Signature::Array(element) => {
                if matches!(element.as_ref(), Signature::Array(_)) {
                    return Ok(None);
                }
                let Some(element) = self.shape(*element, owner, depth + 1)? else {
                    return Ok(None);
                };
                let aligned = matches!(&element, Shape::Scalar(s) if s.size() < 4);
                Shape::Array {
                    element: Box::new(element),
                    aligned,
                }
            }
            Signature::Type(assembly, index, args) => {
                let (ns, name) = type_name(&assembly.metadata, index)?;
                if (ns, name) == ("UnityEngine.Localization.Metadata", "MetadataCollection") {
                    return Ok(Some(Shape::LocalizationMetadata));
                }
                if ns == "UnityEngine" {
                    match name {
                        "Object" | "Font" | "Texture" | "Texture2D" | "Sprite" | "Material"
                        | "Shader" | "GameObject" | "Component" | "Transform" | "RectTransform"
                        | "MonoBehaviour" | "ScriptableObject" | "AudioClip" | "Mesh" => {
                            return Ok(Some(Shape::Scalar(Scalar::Raw(12))))
                        }
                        "Color" | "Vector4" | "Quaternion" | "Rect" | "RectInt" | "RectOffset" => {
                            return Ok(Some(Shape::Scalar(Scalar::Raw(16))))
                        }
                        "Vector3" | "Vector3Int" => {
                            return Ok(Some(Shape::Scalar(Scalar::Raw(12))))
                        }
                        "Vector2" | "Vector2Int" => return Ok(Some(Shape::Scalar(Scalar::Raw(8)))),
                        "LayerMask" | "Color32" => return Ok(Some(Shape::Scalar(Scalar::Raw(4)))),
                        "Bounds" | "BoundsInt" => return Ok(Some(Shape::Scalar(Scalar::Raw(24)))),
                        "Matrix4x4" => return Ok(Some(Shape::Scalar(Scalar::Raw(64)))),
                        "AnimationCurve" => return Ok(Some(Shape::Curve)),
                        "Gradient" => return Ok(Some(Shape::Gradient)),
                        "GUIStyle" | "PropertyName" | "Hash128" => return Err(Unsupported),
                        _ => {}
                    }
                }
                if ns == "System" || ns.starts_with("System.") {
                    return Ok(None);
                }
                let named = self.resolve(&assembly, index, args, depth)?;
                if self.derives(
                    &named,
                    |ns, name| {
                        ns == "UnityEngine"
                            && matches!(name, "Object" | "MonoBehaviour" | "ScriptableObject")
                    },
                    depth + 1,
                )? {
                    return Ok(Some(Shape::Scalar(Scalar::Raw(12))));
                }
                if Arc::ptr_eq(&named.assembly, &owner.assembly) && named.row == owner.row {
                    return Ok(None);
                }
                let row = at(&named.assembly.metadata.type_defs, named.row).ok_or(InvalidData)?;
                let base = self.base(&named)?;
                let base_name = match &base {
                    Some(Signature::Type(assembly, index, _)) => {
                        Some(type_name(&assembly.metadata, *index)?)
                    }
                    _ => None,
                };
                if base_name == Some(("System", "Enum")) {
                    // Unity supports serialized enums up to 32 bits and writes 4 bytes.
                    return Ok(Some(Shape::Scalar(Scalar::I32)));
                }
                if row.flags & 0x2000 == 0 && ns != "UnityEngine.Events" {
                    return Ok(None);
                }
                Shape::Object {
                    fields: self.fields(&named, depth + 1, None)?,
                    aligned: base_name == Some(("System", "ValueType")),
                }
            }
        };
        Ok(Some(shape))
    }
}

struct Decoder {
    reader: RegionCursor,
    len: u64,
    big_endian: bool,
    remaining: usize,
    string_bytes: usize,
    has_localization_registry: bool,
}

impl Decoder {
    fn new(region: Region, big_endian: bool) -> Self {
        Self {
            reader: region.cursor(),
            len: region.len(),
            big_endian,
            remaining: 250_000,
            string_bytes: 16 * 1024 * 1024,
            has_localization_registry: false,
        }
    }

    // UI recovery uses the metadata-verified prefix through the requested
    // string. Materializing trailing fields can require unrelated schemas.
    fn display(mut self, shape: &Shape) -> Result<TypeValue> {
        let Shape::Object { fields, .. } = shape else {
            return Err(Unsupported);
        };
        let (last, prefix) = fields.split_last().ok_or(IssueKind::MissingTextField)?;
        for field in prefix {
            self.value(&field.shape, 1, false)?;
        }
        self.value(&last.shape, 1, false)
    }

    fn decode(mut self, shape: &Shape) -> Result<TypeValue> {
        let value = self.value(shape, 0, false)?;
        if self.reader.position() != self.len
            && (!self.has_localization_registry
                || self.int32()? != 2
                || self.int32()? != 0
                || self.reader.position() != self.len)
        {
            return Err(Unsupported);
        }
        Ok(value)
    }

    fn read<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut bytes = [0; N];
        self.reader
            .read_exact(&mut bytes)
            .map_err(|_| InvalidData)?;
        Ok(bytes)
    }

    fn int32(&mut self) -> Result<i32> {
        let bytes = self.read::<4>()?;
        Ok(if self.big_endian {
            i32::from_be_bytes(bytes)
        } else {
            i32::from_le_bytes(bytes)
        })
    }

    fn skip(&mut self, bytes: usize) -> Result<()> {
        let next = self
            .reader
            .position()
            .checked_add(bytes as u64)
            .filter(|n| *n <= self.len)
            .ok_or(InvalidData)?;
        self.reader
            .seek(SeekFrom::Start(next))
            .map_err(|_| InvalidData)?;
        Ok(())
    }

    fn align(&mut self) -> Result<()> {
        self.skip(((4 - self.reader.position() % 4) % 4) as usize)
    }

    fn value(&mut self, shape: &Shape, depth: usize, element: bool) -> Result<TypeValue> {
        if depth >= MAX_DEPTH || self.remaining == 0 {
            return Err(Limit);
        }
        self.remaining -= 1;
        let result = match shape {
            Shape::Scalar(scalar) => {
                let number = match scalar {
                    Scalar::I8 => i64::from(i8::from_ne_bytes(self.read()?)),
                    Scalar::I16 => {
                        let bytes = self.read()?;
                        i64::from(if self.big_endian {
                            i16::from_be_bytes(bytes)
                        } else {
                            i16::from_le_bytes(bytes)
                        })
                    }
                    Scalar::I32 => i64::from(self.int32()?),
                    Scalar::I64 => {
                        let bytes = self.read()?;
                        if self.big_endian {
                            i64::from_be_bytes(bytes)
                        } else {
                            i64::from_le_bytes(bytes)
                        }
                    }
                    Scalar::Raw(size) => {
                        self.skip(*size)?;
                        0
                    }
                };
                if !element && scalar.size() < 4 {
                    self.align()?;
                }
                TypeValue::Signed(number)
            }
            Shape::String => {
                let len = usize::try_from(self.int32()?).map_err(|_| InvalidData)?;
                if len > super::MAX_LINE_BYTES || len > self.string_bytes {
                    return Err(Limit);
                }
                if len as u64 > self.len.saturating_sub(self.reader.position()) {
                    return Err(InvalidData);
                }
                self.string_bytes -= len;
                let mut bytes = vec![0; len];
                self.reader
                    .read_exact(&mut bytes)
                    .map_err(|_| InvalidData)?;
                self.align()?;
                TypeValue::String(String::from_utf8(bytes).map_err(|_| InvalidData)?)
            }
            Shape::Array { element, aligned } => {
                let count = usize::try_from(self.int32()?).map_err(|_| InvalidData)?;
                let values = if let Shape::Scalar(scalar) = element.as_ref() {
                    self.skip(count.checked_mul(scalar.size()).ok_or(Limit)?)?;
                    Vec::new()
                } else {
                    if count > self.remaining || count > 100_000 {
                        return Err(Limit);
                    }
                    let mut values = Vec::new();
                    for _ in 0..count {
                        values.push(self.value(element, depth + 1, true)?);
                    }
                    values
                };
                if *aligned {
                    self.align()?;
                }
                TypeValue::Array(values)
            }
            Shape::Object { fields, aligned } => {
                let mut values = Vec::new();
                for field in fields {
                    self.string_bytes = self
                        .string_bytes
                        .checked_sub(field.name.len())
                        .ok_or(Limit)?;
                    values.push(TypeField {
                        name: field.name.clone(),
                        value: self.value(&field.shape, depth + 1, false)?,
                    });
                }
                if *aligned {
                    self.align()?;
                }
                TypeValue::Object(values)
            }
            Shape::Curve => {
                let count = usize::try_from(self.int32()?).map_err(|_| InvalidData)?;
                self.skip(
                    count
                        .checked_mul(28)
                        .and_then(|bytes| bytes.checked_add(12))
                        .ok_or(Limit)?,
                )?;
                TypeValue::Signed(0)
            }
            Shape::LocalizationMetadata => {
                // MetadataCollection wraps a SerializeReference list. Empty
                // registries need no managed-reference layout reconstruction.
                if self.int32()? != 0 {
                    return Err(Unsupported);
                }
                self.has_localization_registry = true;
                TypeValue::Object(Vec::new())
            }
            Shape::Gradient => {
                self.skip(168)?;
                TypeValue::Signed(0)
            }
        };
        Ok(result)
    }
}
