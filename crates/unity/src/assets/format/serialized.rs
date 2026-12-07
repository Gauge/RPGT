//! Parser for Unity `.assets` and level serialized files.
//!
//! Owns `SerializedFile`, `SerializedParseLimits`, `SerializedOpenOptions`,
//! `SerializedType`, `TypeTree`, `ObjectInfo`, and `TextAsset` extraction.
//! Docs: `crates/unity/src/assets/README.md`.

use std::collections::HashMap;
use std::io::{Read, Seek};
use std::str::FromStr;

use super::endian::{checked_length, Endian, EndianReader};
use super::serialized_file::{SerializedFileFormatVersion, SerializedFileHeader};
use super::source::{Region, RegionCursor};
use super::unity_version::UnityVersion;
use super::{Error, Result};

const UNKNOWN_PLATFORM: i32 = 9_999;
const NO_TARGET_PLATFORM: i32 = -2;
const TEXT_ASSET_CLASS_ID: i32 = 49;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SerializedParseLimits {
    pub maximum_metadata_bytes: u64,
    pub maximum_types: usize,
    pub maximum_objects: usize,
    pub maximum_script_types: usize,
    pub maximum_externals: usize,
    pub maximum_reference_types: usize,
    pub maximum_type_tree_nodes: usize,
    pub maximum_total_type_tree_nodes: usize,
    pub maximum_type_tree_depth: usize,
    pub maximum_string_buffer_bytes: usize,
    pub maximum_total_string_buffer_bytes: usize,
    pub maximum_string_bytes: usize,
    pub maximum_materialized_metadata_string_bytes: usize,
    pub maximum_resolved_type_tree_string_bytes: usize,
    pub maximum_type_dependencies: usize,
}

#[derive(Debug, Clone, Default)]
pub struct SerializedOpenOptions {
    pub limits: SerializedParseLimits,
    /// The revision recorded by the enclosing bundle, if this file came from
    /// one. Unlike the override, this is only consulted when the file cannot
    /// speak for itself: see [`SerializedFile::open_with_options`].
    pub bundle_version_hint: Option<UnityVersion>,
}

impl Default for SerializedParseLimits {
    fn default() -> Self {
        Self {
            maximum_metadata_bytes: 512 * 1024 * 1024,
            maximum_types: 1_000_000,
            maximum_objects: 10_000_000,
            maximum_script_types: 1_000_000,
            maximum_externals: 1_000_000,
            maximum_reference_types: 1_000_000,
            maximum_type_tree_nodes: 2_000_000,
            maximum_total_type_tree_nodes: 2_000_000,
            maximum_type_tree_depth: 256,
            maximum_string_buffer_bytes: 256 * 1024 * 1024,
            maximum_total_string_buffer_bytes: 256 * 1024 * 1024,
            maximum_string_bytes: 16 * 1024 * 1024,
            maximum_materialized_metadata_string_bytes: 64 * 1024 * 1024,
            maximum_resolved_type_tree_string_bytes: 64 * 1024 * 1024,
            maximum_type_dependencies: 2_000_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerializedType {
    pub class_id: i32,
    pub is_stripped_type: bool,
    pub script_type_index: i16,
    pub script_id: Option<[u8; 16]>,
    pub old_type_hash: Option<[u8; 16]>,
    pub type_tree: Option<TypeTree>,
    pub type_dependencies: Vec<i32>,
    pub class_name: Option<String>,
    pub namespace: Option<String>,
    pub assembly_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeTree {
    pub nodes: Vec<TypeTreeNode>,
    pub string_buffer: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeTreeNode {
    pub type_name: String,
    pub field_name: String,
    pub byte_size: i32,
    pub index: i32,
    pub type_flags: i32,
    pub version: i32,
    pub meta_flags: i32,
    pub level: u32,
    pub type_string_offset: Option<u32>,
    pub name_string_offset: Option<u32>,
    pub reference_type_hash: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectInfo {
    pub path_id: i64,
    pub byte_start: u64,
    pub byte_size: u64,
    pub type_id: i32,
    pub class_id: i32,
    pub serialized_type_index: Option<usize>,
    pub destroyed: u16,
    pub stripped: u8,
    pub script_type_index: Option<i16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptIdentifier {
    pub local_serialized_file_index: i32,
    pub local_identifier_in_file: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalFile {
    pub prefix: Option<String>,
    pub guid: Option<[u8; 16]>,
    pub kind: Option<i32>,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextAsset {
    pub path_id: i64,
    pub name: String,
    pub script: Vec<u8>,
}

/// A parsed Unity serialized file whose lazy object payloads remain bound to
/// the exact source region from which the metadata was read.
#[derive(Debug, Clone)]
pub struct SerializedFile {
    region: Region,
    pub header: SerializedFileHeader,
    pub unity_version: UnityVersion,
    pub target_platform: i32,
    pub types: Vec<SerializedType>,
    pub objects: Vec<ObjectInfo>,
    pub script_types: Vec<ScriptIdentifier>,
    pub externals: Vec<ExternalFile>,
    pub reference_types: Vec<SerializedType>,
}

#[derive(Debug, Default)]
struct SerializedParseBudget {
    type_tree_nodes: usize,
    type_tree_string_buffer_bytes: usize,
    resolved_type_tree_string_bytes: usize,
    materialized_metadata_string_bytes: usize,
}

struct OpenSerializedMetadata {
    header: SerializedFileHeader,
    metadata_start: u64,
    reader: EndianReader<RegionCursor>,
    budget: SerializedParseBudget,
}

struct SerializedPreamble {
    unity_version: UnityVersion,
    target_platform: i32,
    type_tree_enabled: bool,
}

fn open_serialized_metadata(
    region: &Region,
    limits: SerializedParseLimits,
) -> Result<OpenSerializedMetadata> {
    let mut root_reader = EndianReader::new(region.cursor(), Endian::Big);
    let header = SerializedFileHeader::read(&mut root_reader)?;
    validate_serialized_format(header.version)?;
    let declared = header.metadata_range()?;
    let metadata_start = root_reader.position()?;
    let metadata_length = declared
        .end
        .checked_sub(metadata_start)
        .ok_or_else(|| Error::invalid_data("serialized metadata ends before it starts"))?;
    if metadata_length > limits.maximum_metadata_bytes {
        return Err(Error::invalid_data(format!(
            "serialized metadata is {metadata_length} bytes, exceeding limit {}",
            limits.maximum_metadata_bytes
        )));
    }
    let metadata = region.subregion(metadata_start, metadata_length)?;
    let endian = if header.endianness == 0 {
        Endian::Little
    } else {
        Endian::Big
    };
    Ok(OpenSerializedMetadata {
        header,
        metadata_start,
        reader: EndianReader::new(metadata.cursor(), endian),
        budget: SerializedParseBudget::default(),
    })
}

fn validate_serialized_format(version: SerializedFileFormatVersion) -> Result<()> {
    if version.0 < 5 {
        return Err(Error::unsupported(format!(
            "serialized format version {version} metadata"
        )));
    }
    if version > SerializedFileFormatVersion::LARGE_FILES_SUPPORT {
        return Err(Error::unsupported(format!(
            "serialized format version {version} metadata; newest implemented version is {}",
            SerializedFileFormatVersion::LARGE_FILES_SUPPORT
        )));
    }
    Ok(())
}

fn read_serialized_preamble(
    reader: &mut EndianReader<RegionCursor>,
    version: SerializedFileFormatVersion,
    limits: &SerializedParseLimits,
    budget: &mut SerializedParseBudget,
    bundle_version_hint: Option<UnityVersion>,
) -> Result<SerializedPreamble> {
    let unity_version_string = if version.0 >= 7 {
        read_metadata_string(reader, "serialized Unity version", limits, budget)?
    } else {
        "2.5.0f1".to_owned()
    };
    let detected = parse_declared_unity_version(&unity_version_string);
    let unity_version = (version.0 < 7 || detected.is_none())
        .then_some(bundle_version_hint)
        .flatten()
        .or(detected)
        .unwrap_or_default();
    let target_platform = if version.0 >= 8 {
        reader.read_i32()?
    } else {
        UNKNOWN_PLATFORM
    };
    let type_tree_enabled = if version >= SerializedFileFormatVersion::HAS_TYPE_TREE_HASHES {
        reader.read_bool()?
    } else {
        true
    };
    Ok(SerializedPreamble {
        unity_version,
        target_platform,
        type_tree_enabled,
    })
}

fn parse_declared_unity_version(value: &str) -> Option<UnityVersion> {
    if value.is_empty() || value == "0.0.0" {
        None
    } else {
        UnityVersion::from_str(value).ok()
    }
}

fn read_serialized_types(
    reader: &mut EndianReader<RegionCursor>,
    version: SerializedFileFormatVersion,
    type_tree_enabled: bool,
    limits: &SerializedParseLimits,
    budget: &mut SerializedParseBudget,
) -> Result<(Vec<SerializedType>, HashMap<i32, usize>)> {
    let count = read_record_count(
        reader,
        limits.maximum_types,
        "serialized type",
        minimum_serialized_type_size(version, type_tree_enabled, false),
    )?;
    let mut types = reserve_vec(count, "serialized types")?;
    for _ in 0..count {
        types.push(read_serialized_type(
            reader,
            version,
            type_tree_enabled,
            false,
            limits,
            budget,
        )?);
    }
    let mut index = HashMap::new();
    index
        .try_reserve(types.len())
        .map_err(|error| Error::invalid_data(format!("cannot allocate type index: {error}")))?;
    for (position, kind) in types.iter().enumerate() {
        index.entry(kind.class_id).or_insert(position);
    }
    Ok((types, index))
}

fn read_big_id_enabled(
    reader: &mut EndianReader<RegionCursor>,
    version: SerializedFileFormatVersion,
) -> Result<i32> {
    if (7..14).contains(&version.0) {
        reader.read_i32()
    } else {
        Ok(0)
    }
}

#[allow(clippy::too_many_arguments)]
fn read_serialized_objects(
    reader: &mut EndianReader<RegionCursor>,
    header: &SerializedFileHeader,
    metadata_start: u64,
    big_id_enabled: i32,
    types: &[SerializedType],
    type_index_by_class_id: &HashMap<i32, usize>,
    limits: &SerializedParseLimits,
) -> Result<Vec<ObjectInfo>> {
    let count = read_record_count(
        reader,
        limits.maximum_objects,
        "serialized object",
        minimum_object_info_size(header.version, big_id_enabled),
    )?;
    let mut objects = reserve_vec(count, "serialized objects")?;
    for _ in 0..count {
        objects.push(read_serialized_object(
            reader,
            header,
            metadata_start,
            big_id_enabled,
            types,
            type_index_by_class_id,
        )?);
    }
    reject_duplicate_path_ids(&objects)?;
    Ok(objects)
}

#[allow(clippy::too_many_arguments)]
fn read_serialized_object(
    reader: &mut EndianReader<RegionCursor>,
    header: &SerializedFileHeader,
    metadata_start: u64,
    big_id_enabled: i32,
    types: &[SerializedType],
    type_index_by_class_id: &HashMap<i32, usize>,
) -> Result<ObjectInfo> {
    let path_id = read_object_path_id(reader, header.version, metadata_start, big_id_enabled)?;
    let relative_start = if header.version >= SerializedFileFormatVersion::LARGE_FILES_SUPPORT {
        positive_i64(reader.read_i64()?, "serialized object byte start")?
    } else {
        u64::from(reader.read_u32()?)
    };
    let byte_start = header
        .data_offset
        .checked_add(relative_start)
        .ok_or_else(|| Error::invalid_data("serialized object byte start overflowed"))?;
    let byte_size = u64::from(reader.read_u32()?);
    validate_object_range(
        byte_start,
        byte_size,
        header.data_offset,
        header.object_data_end()?,
    )?;
    let type_id = reader.read_i32()?;
    let (class_id, serialized_type_index) = resolve_object_type(
        reader,
        header.version,
        type_id,
        types,
        type_index_by_class_id,
    )?;
    let destroyed = if header.version < SerializedFileFormatVersion::HAS_SCRIPT_TYPE_INDEX {
        reader.read_u16()?
    } else {
        0
    };
    let script_type_index = if header.version >= SerializedFileFormatVersion::HAS_SCRIPT_TYPE_INDEX
        && header.version.0 < 17
    {
        Some(reader.read_i16()?)
    } else {
        None
    };
    let stripped = if matches!(header.version.0, 15 | 16) {
        reader.read_u8()?
    } else {
        0
    };
    Ok(ObjectInfo {
        path_id,
        byte_start,
        byte_size,
        type_id,
        class_id,
        serialized_type_index,
        destroyed,
        stripped,
        script_type_index,
    })
}

fn read_object_path_id(
    reader: &mut EndianReader<RegionCursor>,
    version: SerializedFileFormatVersion,
    metadata_start: u64,
    big_id_enabled: i32,
) -> Result<i64> {
    if big_id_enabled != 0 {
        reader.read_i64()
    } else if version.0 < 14 {
        Ok(i64::from(reader.read_i32()?))
    } else {
        align_absolute(reader, metadata_start, 4)?;
        reader.read_i64()
    }
}

fn resolve_object_type(
    reader: &mut EndianReader<RegionCursor>,
    version: SerializedFileFormatVersion,
    type_id: i32,
    types: &[SerializedType],
    type_index_by_class_id: &HashMap<i32, usize>,
) -> Result<(i32, Option<usize>)> {
    if version.0 < 16 {
        return Ok((
            i32::from(reader.read_u16()?),
            type_index_by_class_id.get(&type_id).copied(),
        ));
    }
    let index = usize::try_from(type_id).map_err(|_| {
        Error::invalid_data(format!(
            "serialized object type index cannot be negative: {type_id}"
        ))
    })?;
    let kind = types.get(index).ok_or_else(|| {
        Error::invalid_data(format!(
            "serialized object type index {index} exceeds {} types",
            types.len()
        ))
    })?;
    Ok((kind.class_id, Some(index)))
}

fn read_script_types(
    reader: &mut EndianReader<RegionCursor>,
    version: SerializedFileFormatVersion,
    metadata_start: u64,
    limits: &SerializedParseLimits,
) -> Result<Vec<ScriptIdentifier>> {
    if version < SerializedFileFormatVersion::HAS_SCRIPT_TYPE_INDEX {
        return Ok(Vec::new());
    }
    let count = read_record_count(
        reader,
        limits.maximum_script_types,
        "serialized script type",
        if version.0 < 14 { 8 } else { 12 },
    )?;
    let mut values = reserve_vec(count, "serialized script types")?;
    for _ in 0..count {
        let local_serialized_file_index = reader.read_i32()?;
        let local_identifier_in_file = if version.0 < 14 {
            i64::from(reader.read_i32()?)
        } else {
            align_absolute(reader, metadata_start, 4)?;
            reader.read_i64()?
        };
        values.push(ScriptIdentifier {
            local_serialized_file_index,
            local_identifier_in_file,
        });
    }
    Ok(values)
}

fn read_externals(
    reader: &mut EndianReader<RegionCursor>,
    version: SerializedFileFormatVersion,
    limits: &SerializedParseLimits,
    budget: &mut SerializedParseBudget,
) -> Result<Vec<ExternalFile>> {
    let count = read_record_count(
        reader,
        limits.maximum_externals,
        "serialized external",
        if version.0 >= 6 { 22 } else { 21 },
    )?;
    let mut externals = reserve_vec(count, "serialized externals")?;
    for _ in 0..count {
        externals.push(read_external(reader, version, limits, budget)?);
    }
    Ok(externals)
}

fn read_external(
    reader: &mut EndianReader<RegionCursor>,
    version: SerializedFileFormatVersion,
    limits: &SerializedParseLimits,
    budget: &mut SerializedParseBudget,
) -> Result<ExternalFile> {
    let prefix = if version.0 >= 6 {
        Some(read_metadata_string(
            reader,
            "serialized external prefix",
            limits,
            budget,
        )?)
    } else {
        None
    };
    let (guid, kind) = if version.0 >= 5 {
        (Some(read_hash(reader)?), Some(reader.read_i32()?))
    } else {
        (None, None)
    };
    Ok(ExternalFile {
        prefix,
        guid,
        kind,
        path: read_metadata_string(reader, "serialized external path", limits, budget)?,
    })
}

fn read_reference_types(
    reader: &mut EndianReader<RegionCursor>,
    version: SerializedFileFormatVersion,
    type_tree_enabled: bool,
    limits: &SerializedParseLimits,
    budget: &mut SerializedParseBudget,
) -> Result<Vec<SerializedType>> {
    if version < SerializedFileFormatVersion::SUPPORTS_REF_OBJECT {
        return Ok(Vec::new());
    }
    let count = read_record_count(
        reader,
        limits.maximum_reference_types,
        "serialized reference type",
        minimum_serialized_type_size(version, type_tree_enabled, true),
    )?;
    let mut values = reserve_vec(count, "serialized reference types")?;
    for _ in 0..count {
        values.push(read_serialized_type(
            reader,
            version,
            type_tree_enabled,
            true,
            limits,
            budget,
        )?);
    }
    Ok(values)
}

fn read_user_information(
    reader: &mut EndianReader<RegionCursor>,
    version: SerializedFileFormatVersion,
    limits: &SerializedParseLimits,
    budget: &mut SerializedParseBudget,
) -> Result<String> {
    if version.0 >= 5 {
        read_metadata_string(reader, "serialized user information", limits, budget)
    } else {
        Ok(String::new())
    }
}

impl SerializedFile {
    // Metadata is deliberately kept as one linear transaction: every version
    // gate changes the byte position consumed by all fields that follow.
    #[allow(clippy::too_many_lines)]
    pub fn open_with_options(region: Region, options: SerializedOpenOptions) -> Result<Self> {
        let SerializedOpenOptions {
            limits,
            bundle_version_hint,
        } = options;
        let mut metadata = open_serialized_metadata(&region, limits)?;
        let preamble = read_serialized_preamble(
            &mut metadata.reader,
            metadata.header.version,
            &limits,
            &mut metadata.budget,
            bundle_version_hint,
        )?;
        let (types, type_index_by_class_id) = read_serialized_types(
            &mut metadata.reader,
            metadata.header.version,
            preamble.type_tree_enabled,
            &limits,
            &mut metadata.budget,
        )?;
        let big_id_enabled = read_big_id_enabled(&mut metadata.reader, metadata.header.version)?;
        let objects = read_serialized_objects(
            &mut metadata.reader,
            &metadata.header,
            metadata.metadata_start,
            big_id_enabled,
            &types,
            &type_index_by_class_id,
            &limits,
        )?;
        let script_types = read_script_types(
            &mut metadata.reader,
            metadata.header.version,
            metadata.metadata_start,
            &limits,
        )?;
        let externals = read_externals(
            &mut metadata.reader,
            metadata.header.version,
            &limits,
            &mut metadata.budget,
        )?;
        let reference_types = read_reference_types(
            &mut metadata.reader,
            metadata.header.version,
            preamble.type_tree_enabled,
            &limits,
            &mut metadata.budget,
        )?;
        read_user_information(
            &mut metadata.reader,
            metadata.header.version,
            &limits,
            &mut metadata.budget,
        )?;
        consume_metadata_tail(&mut metadata.reader)?;

        Ok(Self {
            region,
            header: metadata.header,
            unity_version: preamble.unity_version,
            target_platform: preamble.target_platform,
            types,
            objects,
            script_types,
            externals,
            reference_types,
        })
    }
    pub fn object_region(&self, index: usize) -> Result<Region> {
        let object = self.objects.get(index).ok_or_else(|| {
            Error::invalid_data(format!("serialized object index {index} is out of range"))
        })?;
        self.region.subregion(object.byte_start, object.byte_size)
    }

    /// Returns the non-empty embedded `TypeTree` selected by one object's
    /// serialized type metadata.
    pub fn object_type_tree(&self, index: usize) -> Result<&TypeTree> {
        let object = self.objects.get(index).ok_or_else(|| {
            Error::invalid_data(format!("serialized object index {index} is out of range"))
        })?;
        let type_index = object.serialized_type_index.ok_or_else(|| {
            Error::unsupported(format!(
                "serialized object {} has no matching type metadata",
                object.path_id
            ))
        })?;
        self.types
            .get(type_index)
            .and_then(|kind| kind.type_tree.as_ref())
            .filter(|tree| !tree.nodes.is_empty())
            .ok_or_else(|| {
                Error::unsupported(format!(
                    "serialized object {} has no embedded TypeTree",
                    object.path_id
                ))
            })
    }

    pub fn read_text_asset(&self, index: usize, maximum_script_bytes: usize) -> Result<TextAsset> {
        let object = self.objects.get(index).ok_or_else(|| {
            Error::invalid_data(format!("serialized object index {index} is out of range"))
        })?;
        if object.class_id != TEXT_ASSET_CLASS_ID {
            return Err(Error::unsupported(format!(
                "object {} has class ID {}, not TextAsset ({TEXT_ASSET_CLASS_ID})",
                object.path_id, object.class_id
            )));
        }

        let payload = self.object_region(index)?;
        let endian = if self.header.endianness == 0 {
            Endian::Little
        } else {
            Endian::Big
        };
        let mut reader = EndianReader::new(payload.cursor(), endian);
        if self.target_platform == NO_TARGET_PLATFORM {
            let _object_hide_flags = reader.read_u32()?;
            for _ in 0..2 {
                let _file_id = reader.read_i32()?;
                if self.header.version.0 < 14 {
                    let _path_id = reader.read_i32()?;
                } else {
                    let _path_id = reader.read_i64()?;
                }
            }
        }

        let name = read_aligned_string_limited(
            &mut reader,
            object.byte_start,
            maximum_script_bytes,
            "TextAsset name",
        )?;
        let script_length = checked_length(reader.read_i32()?, "TextAsset script")?;
        if script_length > maximum_script_bytes {
            return Err(Error::invalid_data(format!(
                "TextAsset script is {script_length} bytes, exceeding limit {maximum_script_bytes}"
            )));
        }
        let script = reader.read_bytes(script_length)?;

        Ok(TextAsset {
            path_id: object.path_id,
            name,
            script,
        })
    }
}

fn read_serialized_type<R: Read + Seek>(
    reader: &mut EndianReader<R>,
    version: SerializedFileFormatVersion,
    type_tree_enabled: bool,
    is_reference_type: bool,
    limits: &SerializedParseLimits,
    budget: &mut SerializedParseBudget,
) -> Result<SerializedType> {
    let header = read_serialized_type_header(reader, version, is_reference_type)?;
    let details = read_serialized_type_details(
        reader,
        version,
        type_tree_enabled,
        is_reference_type,
        limits,
        budget,
    )?;

    Ok(SerializedType {
        class_id: header.class_id,
        is_stripped_type: header.is_stripped_type,
        script_type_index: header.script_type_index,
        script_id: header.script_id,
        old_type_hash: header.old_type_hash,
        type_tree: details.type_tree,
        type_dependencies: details.type_dependencies,
        class_name: details.class_name,
        namespace: details.namespace,
        assembly_name: details.assembly_name,
    })
}

struct SerializedTypeHeader {
    class_id: i32,
    is_stripped_type: bool,
    script_type_index: i16,
    script_id: Option<[u8; 16]>,
    old_type_hash: Option<[u8; 16]>,
}

fn read_serialized_type_header<R: Read + Seek>(
    reader: &mut EndianReader<R>,
    version: SerializedFileFormatVersion,
    is_reference_type: bool,
) -> Result<SerializedTypeHeader> {
    let class_id = reader.read_i32()?;
    let is_stripped_type = if version.0 >= 16 {
        reader.read_bool()?
    } else {
        false
    };
    let script_type_index = if version.0 >= 17 {
        reader.read_i16()?
    } else {
        -1
    };
    let (script_id, old_type_hash) = read_serialized_type_hashes(
        reader,
        version,
        is_reference_type,
        class_id,
        script_type_index,
    )?;
    Ok(SerializedTypeHeader {
        class_id,
        is_stripped_type,
        script_type_index,
        script_id,
        old_type_hash,
    })
}

type SerializedTypeHashes = (Option<[u8; 16]>, Option<[u8; 16]>);

fn read_serialized_type_hashes<R: Read + Seek>(
    reader: &mut EndianReader<R>,
    version: SerializedFileFormatVersion,
    is_reference_type: bool,
    class_id: i32,
    script_type_index: i16,
) -> Result<SerializedTypeHashes> {
    if version < SerializedFileFormatVersion::HAS_TYPE_TREE_HASHES {
        return Ok((None, None));
    }
    let has_script_id = (is_reference_type && script_type_index >= 0)
        || (version.0 < 16 && class_id < 0)
        || (version.0 >= 16 && class_id == 114);
    Ok((
        has_script_id.then(|| read_hash(reader)).transpose()?,
        Some(read_hash(reader)?),
    ))
}

struct SerializedTypeDetails {
    type_tree: Option<TypeTree>,
    type_dependencies: Vec<i32>,
    class_name: Option<String>,
    namespace: Option<String>,
    assembly_name: Option<String>,
}

fn read_serialized_type_details<R: Read + Seek>(
    reader: &mut EndianReader<R>,
    version: SerializedFileFormatVersion,
    type_tree_enabled: bool,
    is_reference_type: bool,
    limits: &SerializedParseLimits,
    budget: &mut SerializedParseBudget,
) -> Result<SerializedTypeDetails> {
    if !type_tree_enabled {
        return Ok(SerializedTypeDetails {
            type_tree: None,
            type_dependencies: Vec::new(),
            class_name: None,
            namespace: None,
            assembly_name: None,
        });
    }
    let type_tree = if version.0 >= 12 || version.0 == 10 {
        read_type_tree_blob(reader, version, limits, budget)?
    } else {
        read_type_tree_recursive(reader, version, limits, budget)?
    };
    let (type_dependencies, class_name, namespace, assembly_name) =
        read_serialized_type_dependencies(reader, version, is_reference_type, limits, budget)?;
    Ok(SerializedTypeDetails {
        type_tree: Some(type_tree),
        type_dependencies,
        class_name,
        namespace,
        assembly_name,
    })
}

type SerializedTypeDependencies = (Vec<i32>, Option<String>, Option<String>, Option<String>);

fn read_serialized_type_dependencies<R: Read + Seek>(
    reader: &mut EndianReader<R>,
    version: SerializedFileFormatVersion,
    is_reference_type: bool,
    limits: &SerializedParseLimits,
    budget: &mut SerializedParseBudget,
) -> Result<SerializedTypeDependencies> {
    if version < SerializedFileFormatVersion::STORES_TYPE_DEPENDENCIES {
        return Ok((Vec::new(), None, None, None));
    }
    if is_reference_type {
        return Ok((
            Vec::new(),
            Some(read_metadata_string(
                reader,
                "reference type class name",
                limits,
                budget,
            )?),
            Some(read_metadata_string(
                reader,
                "reference type namespace",
                limits,
                budget,
            )?),
            Some(read_metadata_string(
                reader,
                "reference type assembly name",
                limits,
                budget,
            )?),
        ));
    }
    let count = read_record_count(
        reader,
        limits.maximum_type_dependencies,
        "type dependency",
        4,
    )?;
    let mut dependencies = reserve_vec(count, "type dependencies")?;
    for _ in 0..count {
        dependencies.push(reader.read_i32()?);
    }
    Ok((dependencies, None, None, None))
}

fn read_type_tree_blob<R: Read + Seek>(
    reader: &mut EndianReader<R>,
    version: SerializedFileFormatVersion,
    limits: &SerializedParseLimits,
    budget: &mut SerializedParseBudget,
) -> Result<TypeTree> {
    let node_count = read_count(reader, limits.maximum_type_tree_nodes, "type tree node")?;
    let string_buffer_size = read_count(
        reader,
        limits.maximum_string_buffer_bytes,
        "type tree string buffer",
    )?;
    charge_type_tree_nodes(node_count, limits, budget)?;
    charge_type_tree_string_buffer(string_buffer_size, limits, budget)?;
    let node_size = if version >= SerializedFileFormatVersion::TYPE_TREE_NODE_WITH_TYPE_FLAGS {
        32_u64
    } else {
        24_u64
    };
    let required_nodes = u64::try_from(node_count)
        .expect("node count fits in u64")
        .checked_mul(node_size)
        .ok_or_else(|| Error::invalid_data("type tree node byte size overflowed"))?;
    let required = required_nodes
        .checked_add(u64::try_from(string_buffer_size).expect("buffer size fits in u64"))
        .ok_or_else(|| Error::invalid_data("type tree byte size overflowed"))?;
    if required > reader.remaining()? {
        return Err(Error::invalid_data(format!(
            "type tree requires {required} bytes but only {} remain",
            reader.remaining()?
        )));
    }

    let mut nodes = reserve_vec(node_count, "type tree nodes")?;
    for _ in 0..node_count {
        let node_version = i32::from(reader.read_u16()?);
        let level = u32::from(reader.read_u8()?);
        let type_flags = i32::from(reader.read_u8()?);
        let type_string_offset = reader.read_u32()?;
        let name_string_offset = reader.read_u32()?;
        let byte_size = reader.read_i32()?;
        let index = reader.read_i32()?;
        let meta_flags = reader.read_i32()?;
        let reference_type_hash =
            if version >= SerializedFileFormatVersion::TYPE_TREE_NODE_WITH_TYPE_FLAGS {
                reader.read_u64()?
            } else {
                0
            };
        nodes.push(TypeTreeNode {
            type_name: String::new(),
            field_name: String::new(),
            byte_size,
            index,
            type_flags,
            version: node_version,
            meta_flags,
            level,
            type_string_offset: Some(type_string_offset),
            name_string_offset: Some(name_string_offset),
            reference_type_hash,
        });
    }
    let string_buffer = reader.read_bytes(string_buffer_size)?;
    for node in &mut nodes {
        node.type_name = resolve_type_tree_string(
            &string_buffer,
            node.type_string_offset.expect("blob nodes have an offset"),
            limits.maximum_string_bytes,
        )?;
        charge_materialized_metadata_string(node.type_name.len(), limits, budget)?;
        charge_type_tree_string_budget(node.type_name.len(), limits, budget)?;
        node.field_name = resolve_type_tree_string(
            &string_buffer,
            node.name_string_offset.expect("blob nodes have an offset"),
            limits.maximum_string_bytes,
        )?;
        charge_materialized_metadata_string(node.field_name.len(), limits, budget)?;
        charge_type_tree_string_budget(node.field_name.len(), limits, budget)?;
    }
    validate_blob_type_tree_levels(&nodes)?;

    Ok(TypeTree {
        nodes,
        string_buffer,
    })
}

fn read_type_tree_recursive<R: Read + Seek>(
    reader: &mut EndianReader<R>,
    version: SerializedFileFormatVersion,
    limits: &SerializedParseLimits,
    budget: &mut SerializedParseBudget,
) -> Result<TypeTree> {
    let mut nodes = Vec::new();
    let (root, root_children) = read_recursive_type_tree_node(reader, version, limits, budget, 0)?;
    nodes.try_reserve(1).map_err(|error| {
        Error::invalid_data(format!("cannot allocate a type tree node: {error}"))
    })?;
    nodes.push(root);

    let mut remaining_children = Vec::new();
    if root_children != 0 {
        remaining_children.try_reserve(1).map_err(|error| {
            Error::invalid_data(format!("cannot allocate the type tree stack: {error}"))
        })?;
        remaining_children.push(root_children);
    }
    while !remaining_children.is_empty() {
        let level = remaining_children.len();
        if level > limits.maximum_type_tree_depth {
            return Err(Error::invalid_data(format!(
                "type tree exceeds depth limit {}",
                limits.maximum_type_tree_depth
            )));
        }
        if nodes.len() >= limits.maximum_type_tree_nodes {
            return Err(Error::invalid_data(format!(
                "type tree exceeds node limit {}",
                limits.maximum_type_tree_nodes
            )));
        }

        let (node, child_count) =
            read_recursive_type_tree_node(reader, version, limits, budget, level)?;
        let parent_remaining = remaining_children
            .last_mut()
            .expect("the iterative type tree stack is non-empty");
        *parent_remaining = parent_remaining
            .checked_sub(1)
            .ok_or_else(|| Error::invalid_data("type tree child count underflowed"))?;
        nodes.try_reserve(1).map_err(|error| {
            Error::invalid_data(format!("cannot allocate a type tree node: {error}"))
        })?;
        nodes.push(node);
        if child_count != 0 {
            remaining_children.try_reserve(1).map_err(|error| {
                Error::invalid_data(format!("cannot grow the type tree stack: {error}"))
            })?;
            remaining_children.push(child_count);
        }
        while remaining_children.last() == Some(&0) {
            remaining_children.pop();
        }
    }

    Ok(TypeTree {
        nodes,
        string_buffer: Vec::new(),
    })
}

fn read_recursive_type_tree_node<R: Read + Seek>(
    reader: &mut EndianReader<R>,
    version: SerializedFileFormatVersion,
    limits: &SerializedParseLimits,
    budget: &mut SerializedParseBudget,
    level: usize,
) -> Result<(TypeTreeNode, usize)> {
    charge_type_tree_nodes(1, limits, budget)?;
    let type_name = read_metadata_string(reader, "type tree type name", limits, budget)?;
    let field_name = read_metadata_string(reader, "type tree field name", limits, budget)?;
    charge_type_tree_string_budget(type_name.len(), limits, budget)?;
    charge_type_tree_string_budget(field_name.len(), limits, budget)?;
    let byte_size = reader.read_i32()?;
    if version.0 == 2 {
        let _variable_count = reader.read_i32()?;
    }
    let index = if version.0 == 3 {
        0
    } else {
        reader.read_i32()?
    };
    let type_flags = reader.read_i32()?;
    let node_version = reader.read_i32()?;
    let meta_flags = if version.0 == 3 {
        0
    } else {
        reader.read_i32()?
    };
    let child_count = read_record_count(
        reader,
        limits.maximum_type_tree_nodes,
        "type tree child",
        26,
    )?;
    Ok((
        TypeTreeNode {
            type_name,
            field_name,
            byte_size,
            index,
            type_flags,
            version: node_version,
            meta_flags,
            level: u32::try_from(level).expect("type tree depth limit fits in u32"),
            type_string_offset: None,
            name_string_offset: None,
            reference_type_hash: 0,
        },
        child_count,
    ))
}

fn resolve_type_tree_string(
    buffer: &[u8],
    value: u32,
    maximum_string_bytes: usize,
) -> Result<String> {
    if value & 0x8000_0000 != 0 {
        let offset = value & 0x7fff_ffff;
        return Ok(
            common_type_tree_string(offset).map_or_else(|| offset.to_string(), str::to_owned)
        );
    }

    let offset = usize::try_from(value)
        .map_err(|_| Error::invalid_data("type tree string offset does not fit in usize"))?;
    let suffix = buffer.get(offset..).ok_or_else(|| {
        Error::invalid_data(format!(
            "type tree string offset {offset} exceeds {} bytes",
            buffer.len()
        ))
    })?;
    let length = suffix.iter().position(|byte| *byte == 0).ok_or_else(|| {
        Error::invalid_data(format!(
            "type tree string at offset {offset} is not nul-terminated"
        ))
    })?;
    if length > maximum_string_bytes {
        return Err(Error::invalid_data(format!(
            "type tree string at offset {offset} is {length} bytes, exceeding limit {maximum_string_bytes}"
        )));
    }
    Ok(String::from_utf8_lossy(&suffix[..length]).into_owned())
}

fn charge_type_tree_string_budget(
    length: usize,
    limits: &SerializedParseLimits,
    budget: &mut SerializedParseBudget,
) -> Result<()> {
    budget.resolved_type_tree_string_bytes = budget
        .resolved_type_tree_string_bytes
        .checked_add(length)
        .ok_or_else(|| Error::invalid_data("resolved type tree string budget overflowed"))?;
    if budget.resolved_type_tree_string_bytes > limits.maximum_resolved_type_tree_string_bytes {
        return Err(Error::invalid_data(format!(
            "resolved type tree strings exceed the {} byte limit",
            limits.maximum_resolved_type_tree_string_bytes
        )));
    }
    Ok(())
}

fn read_metadata_string<R: Read + Seek>(
    reader: &mut EndianReader<R>,
    field: &str,
    limits: &SerializedParseLimits,
    budget: &mut SerializedParseBudget,
) -> Result<String> {
    let value = reader.read_c_string_required(limits.maximum_string_bytes, field)?;
    charge_materialized_metadata_string(value.len(), limits, budget)?;
    Ok(value)
}

fn charge_materialized_metadata_string(
    length: usize,
    limits: &SerializedParseLimits,
    budget: &mut SerializedParseBudget,
) -> Result<()> {
    budget.materialized_metadata_string_bytes = budget
        .materialized_metadata_string_bytes
        .checked_add(length)
        .ok_or_else(|| Error::invalid_data("metadata string budget overflowed"))?;
    if budget.materialized_metadata_string_bytes > limits.maximum_materialized_metadata_string_bytes
    {
        return Err(Error::invalid_data(format!(
            "serialized metadata strings exceed the {} byte limit",
            limits.maximum_materialized_metadata_string_bytes
        )));
    }
    Ok(())
}

fn charge_type_tree_nodes(
    count: usize,
    limits: &SerializedParseLimits,
    budget: &mut SerializedParseBudget,
) -> Result<()> {
    budget.type_tree_nodes = budget
        .type_tree_nodes
        .checked_add(count)
        .ok_or_else(|| Error::invalid_data("type tree node budget overflowed"))?;
    if budget.type_tree_nodes > limits.maximum_total_type_tree_nodes {
        return Err(Error::invalid_data(format!(
            "serialized file exceeds the {} total type tree node limit",
            limits.maximum_total_type_tree_nodes
        )));
    }
    Ok(())
}

fn charge_type_tree_string_buffer(
    length: usize,
    limits: &SerializedParseLimits,
    budget: &mut SerializedParseBudget,
) -> Result<()> {
    budget.type_tree_string_buffer_bytes = budget
        .type_tree_string_buffer_bytes
        .checked_add(length)
        .ok_or_else(|| Error::invalid_data("type tree string buffer budget overflowed"))?;
    if budget.type_tree_string_buffer_bytes > limits.maximum_total_string_buffer_bytes {
        return Err(Error::invalid_data(format!(
            "serialized file exceeds the {} byte total type tree string-buffer limit",
            limits.maximum_total_string_buffer_bytes
        )));
    }
    Ok(())
}

fn validate_blob_type_tree_levels(nodes: &[TypeTreeNode]) -> Result<()> {
    let Some(root) = nodes.first() else {
        return Ok(());
    };
    if root.level != 0 {
        return Err(Error::invalid_data(format!(
            "type tree root has level {}, expected 0",
            root.level
        )));
    }
    let mut previous_level = root.level;
    for node in &nodes[1..] {
        if node.level == 0 {
            return Err(Error::invalid_data("type tree contains more than one root"));
        }
        if node.level > previous_level.saturating_add(1) {
            return Err(Error::invalid_data(format!(
                "type tree level jumps from {previous_level} to {}",
                node.level
            )));
        }
        previous_level = node.level;
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn common_type_tree_string(offset: u32) -> Option<&'static str> {
    Some(match offset {
        0 => "AABB",
        5 => "AnimationClip",
        19 => "AnimationCurve",
        34 => "AnimationState",
        49 => "Array",
        55 => "Base",
        60 => "BitField",
        69 => "bitset",
        76 => "bool",
        81 => "char",
        86 => "ColorRGBA",
        96 => "Component",
        106 => "data",
        111 => "deque",
        117 => "double",
        124 => "dynamic_array",
        138 => "FastPropertyName",
        155 => "first",
        161 => "float",
        167 => "Font",
        172 => "GameObject",
        183 => "Generic Mono",
        196 => "GradientNEW",
        208 => "GUID",
        213 => "GUIStyle",
        222 => "int",
        226 => "list",
        231 => "long long",
        241 => "map",
        245 => "Matrix4x4f",
        256 => "MdFour",
        263 => "MonoBehaviour",
        277 => "MonoScript",
        288 => "m_ByteSize",
        299 => "m_Curve",
        307 => "m_EditorClassIdentifier",
        331 => "m_EditorHideFlags",
        349 => "m_Enabled",
        359 => "m_ExtensionPtr",
        374 => "m_GameObject",
        387 => "m_Index",
        395 => "m_IsArray",
        405 => "m_IsStatic",
        416 => "m_MetaFlag",
        427 => "m_Name",
        434 => "m_ObjectHideFlags",
        452 => "m_PrefabInternal",
        469 => "m_PrefabParentObject",
        490 => "m_Script",
        499 => "m_StaticEditorFlags",
        519 => "m_Type",
        526 => "m_Version",
        536 => "Object",
        543 => "pair",
        548 => "PPtr<Component>",
        564 => "PPtr<GameObject>",
        581 => "PPtr<Material>",
        596 => "PPtr<MonoBehaviour>",
        616 => "PPtr<MonoScript>",
        633 => "PPtr<Object>",
        646 => "PPtr<Prefab>",
        659 => "PPtr<Sprite>",
        672 => "PPtr<TextAsset>",
        688 => "PPtr<Texture>",
        702 => "PPtr<Texture2D>",
        718 => "PPtr<Transform>",
        734 => "Prefab",
        741 => "Quaternionf",
        753 => "Rectf",
        759 => "RectInt",
        767 => "RectOffset",
        778 => "second",
        785 => "set",
        789 => "short",
        795 => "size",
        800 => "SInt16",
        807 => "SInt32",
        814 => "SInt64",
        821 => "SInt8",
        827 => "staticvector",
        840 => "string",
        847 => "TextAsset",
        857 => "TextMesh",
        866 => "Texture",
        874 => "Texture2D",
        884 => "Transform",
        894 => "TypelessData",
        907 => "UInt16",
        914 => "UInt32",
        921 => "UInt64",
        928 => "UInt8",
        934 => "unsigned int",
        947 => "unsigned long long",
        966 => "unsigned short",
        981 => "vector",
        988 => "Vector2f",
        997 => "Vector3f",
        1006 => "Vector4f",
        1015 => "m_ScriptingClassIdentifier",
        1042 => "Gradient",
        1051 => "Type*",
        1057 => "int2_storage",
        1070 => "int3_storage",
        1083 => "BoundsInt",
        1093 => "m_CorrespondingSourceObject",
        1121 => "m_PrefabInstance",
        1138 => "m_PrefabAsset",
        1152 => "FileSize",
        1161 => "Hash128",
        1169 => "RenderingLayerMask",
        1188 => "fixed_array",
        1200 => "EntityId",
        _ => return None,
    })
}

fn read_hash<R: Read + Seek>(reader: &mut EndianReader<R>) -> Result<[u8; 16]> {
    reader
        .read_bytes(16)?
        .try_into()
        .map_err(|_| Error::invalid_data("failed to read a 16-byte hash"))
}

fn read_count<R: Read + Seek>(
    reader: &mut EndianReader<R>,
    maximum: usize,
    field: &str,
) -> Result<usize> {
    let value = checked_length(reader.read_i32()?, field)?;
    if value > maximum {
        return Err(Error::invalid_data(format!(
            "{field} count {value} exceeds limit {maximum}"
        )));
    }
    Ok(value)
}

fn read_record_count<R: Read + Seek>(
    reader: &mut EndianReader<R>,
    maximum: usize,
    field: &str,
    minimum_record_size: u64,
) -> Result<usize> {
    let count = read_count(reader, maximum, field)?;
    let required = u64::try_from(count)
        .expect("record count fits in u64")
        .checked_mul(minimum_record_size)
        .ok_or_else(|| Error::invalid_data(format!("{field} minimum byte size overflowed")))?;
    let remaining = reader.remaining()?;
    if required > remaining {
        return Err(Error::invalid_data(format!(
            "{field} count {count} requires at least {required} bytes but only {remaining} remain"
        )));
    }
    Ok(count)
}

const fn minimum_serialized_type_size(
    version: SerializedFileFormatVersion,
    type_tree_enabled: bool,
    is_reference_type: bool,
) -> u64 {
    let mut size = 4;
    if version.0 >= 16 {
        size += 1;
    }
    if version.0 >= 17 {
        size += 2;
    }
    if version.0 >= 13 {
        size += 16;
    }
    if type_tree_enabled {
        size += if version.0 >= 12 || version.0 == 10 {
            8
        } else {
            26
        };
        if version.0 >= 21 {
            size += if is_reference_type { 3 } else { 4 };
        }
    }
    size
}

const fn minimum_object_info_size(
    version: SerializedFileFormatVersion,
    big_id_enabled: i32,
) -> u64 {
    let mut size = if big_id_enabled != 0 || version.0 >= 14 {
        8
    } else {
        4
    };
    size += if version.0 >= 22 { 8 } else { 4 };
    size += 8;
    if version.0 < 16 {
        size += 2;
    }
    if version.0 < 11 {
        size += 2;
    }
    if version.0 >= 11 && version.0 < 17 {
        size += 2;
    }
    if version.0 == 15 || version.0 == 16 {
        size += 1;
    }
    size
}

fn reject_duplicate_path_ids(objects: &[ObjectInfo]) -> Result<()> {
    let mut path_ids = Vec::new();
    path_ids.try_reserve_exact(objects.len()).map_err(|error| {
        Error::invalid_data(format!("cannot allocate the Path ID index: {error}"))
    })?;
    path_ids.extend(objects.iter().map(|object| object.path_id));
    path_ids.sort_unstable();
    if let Some(duplicate) = path_ids
        .windows(2)
        .find(|pair| pair[0] == pair[1])
        .map(|pair| pair[0])
    {
        return Err(Error::invalid_data(format!(
            "serialized file contains duplicate Path ID {duplicate}"
        )));
    }
    Ok(())
}

fn reserve_vec<T>(capacity: usize, field: &str) -> Result<Vec<T>> {
    let mut values = Vec::new();
    values.try_reserve_exact(capacity).map_err(|error| {
        Error::invalid_data(format!("cannot allocate {capacity} {field}: {error}"))
    })?;
    Ok(values)
}

fn consume_metadata_tail<R: Read + Seek>(reader: &mut EndianReader<R>) -> Result<()> {
    // Unity generators may retain reserved or forward-version bytes inside the
    // declared metadata range. The reader is already bounded to that range, so
    // accepting the unparsed tail cannot cross into object data.
    let end = reader.len()?;
    reader.set_position(end)
}

fn positive_i64(value: i64, field: &str) -> Result<u64> {
    u64::try_from(value).map_err(|_| Error::invalid_data(format!("{field} cannot be negative")))
}

fn validate_object_range(start: u64, size: u64, data_start: u64, data_end: u64) -> Result<()> {
    if start < data_start {
        return Err(Error::invalid_data(format!(
            "serialized object starts at {start}, before data offset {data_start}"
        )));
    }
    let end = start
        .checked_add(size)
        .ok_or_else(|| Error::invalid_data("serialized object range overflowed"))?;
    if end > data_end {
        return Err(Error::invalid_data(format!(
            "serialized object range {start}..{end} exceeds object-data end {data_end}"
        )));
    }
    Ok(())
}

fn align_absolute<R: Read + Seek>(
    reader: &mut EndianReader<R>,
    base_offset: u64,
    alignment: u64,
) -> Result<()> {
    let position = reader.position()?;
    let absolute = base_offset
        .checked_add(position)
        .ok_or_else(|| Error::invalid_data("absolute alignment position overflowed"))?;
    let remainder = absolute % alignment;
    if remainder == 0 {
        return Ok(());
    }
    let padding = alignment - remainder;
    let target = position
        .checked_add(padding)
        .ok_or_else(|| Error::invalid_data("aligned reader position overflowed"))?;
    if target > reader.len()? {
        return Err(Error::invalid_data("alignment exceeds the bounded input"));
    }
    reader.set_position(target)
}

fn read_aligned_string_limited<R: Read + Seek>(
    reader: &mut EndianReader<R>,
    base_offset: u64,
    maximum: usize,
    field: &str,
) -> Result<String> {
    let length = checked_length(reader.read_i32()?, field)?;
    if length > maximum {
        return Err(Error::invalid_data(format!(
            "{field} is {length} bytes, exceeding limit {maximum}"
        )));
    }
    let value = reader.read_utf8(length)?;
    if length != 0 {
        align_absolute(reader, base_offset, 4)?;
    }
    Ok(value)
}
