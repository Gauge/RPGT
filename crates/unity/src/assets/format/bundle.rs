//! Bounded UnityFS v6–v8 reader. Archive layout and version gates are
//! adapted from unity-rs-core 0.6.3 (MIT).

use std::io::{self, Cursor, Read};
use std::sync::{Arc, Mutex};

use super::endian::{Endian, EndianReader};
use super::source::{Region, Source};
use super::unity_version::UnityVersion;
use super::{Error, Result};

#[derive(Clone, Copy)]
pub struct BundleParseLimits {
    pub max_blocks_info_size: u64,
    pub max_blocks: usize,
    pub max_entries: usize,
    pub max_path_length: usize,
    pub max_compressed_block_size: u64,
    pub max_uncompressed_block_size: u64,
    pub max_lzma_memory_kib: u32,
}

pub struct UnityFsBundle {
    pub revision: UnityVersion,
    pub entries: Vec<BundleEntry>,
    storage: Arc<Storage>,
}

pub struct BundleEntry {
    offset: u64,
    size: u64,
    pub flags: u32,
    pub path: String,
}

struct Block {
    packed: u64,
    unpacked: u64,
    size: u32,
    packed_size: u32,
    codec: u16,
}

struct Storage {
    input: Region,
    blocks: Vec<Block>,
    lzma_kib: u32,
    /// Shared single-block cache for solid (1-block) bundles so concurrent
    /// entries do not decompress the same solid LZMA/LZ4 block repeatedly.
    solid_cache: Mutex<Option<Arc<Vec<u8>>>>,
}

impl UnityFsBundle {
    pub fn open_with_limits(region: &Region, limits: BundleParseLimits) -> Result<Self> {
        let mut reader = EndianReader::new(region.cursor(), Endian::Big);
        if reader.read_c_string_required(16, "bundle signature")? != "UnityFS" {
            return Err(Error::unsupported("expected UnityFS"));
        }
        let format = reader.read_u32()?;
        if !matches!(format, 6..=8) {
            return Err(Error::unsupported("unsupported UnityFS format"));
        }
        reader.read_c_string_required(256, "bundle generator version")?;
        let revision = reader.read_c_string_required(256, "bundle Unity revision")?;
        let revision: UnityVersion = if revision.is_empty() {
            UnityVersion::default()
        } else {
            revision
                .parse()
                .map_err(|_| Error::invalid_data("invalid bundle Unity revision"))?
        };
        let end = nonnegative(reader.read_i64()?)?;
        let packed = u64::from(reader.read_u32()?);
        let unpacked = u64::from(reader.read_u32()?);
        let flags = reader.read_u32()?;
        let header_end = reader.position()?;
        if end < header_end || end > region.len() {
            return Err(Error::invalid_data(
                "UnityFS header size is outside the input",
            ));
        }
        if packed.max(unpacked) > limits.max_blocks_info_size {
            return Err(Error::invalid_data("UnityFS directory exceeds size limit"));
        }
        let legacy = !revision.is_stripped()
            && (revision.components().0 < 2020
                || revision.is_in_range((2020, 0, 0), (2020, 3, 34))
                || revision.is_in_range((2021, 0, 0), (2021, 3, 2))
                || revision.is_in_range((2022, 0, 0), (2022, 1, 1)));
        if !revision.is_stripped() && flags & if legacy { 0x200 } else { 0x1400 } != 0 {
            return Err(Error::unsupported("encrypted UnityFS"));
        }
        let aligned = align(header_end, end)?;
        let start = if format >= 7 {
            aligned
        } else if revision.components() >= (2019, 4, 0) && flags != 0x40 {
            let bytes = region
                .subregion(header_end, aligned - header_end)?
                .read_to_vec(15)?;
            if bytes.iter().all(|byte| *byte == 0) {
                aligned
            } else {
                header_end
            }
        } else {
            header_end
        };
        let tail = flags & 0x80 != 0;
        let directory = if tail {
            end.checked_sub(packed)
        } else {
            Some(start)
        }
        .filter(|pos| *pos >= start && pos.checked_add(packed).is_some_and(|stop| stop <= end))
        .ok_or_else(|| {
            Error::invalid_data("UnityFS directory overlaps the header or exceeds the archive")
        })?;
        let bytes = region
            .subregion(directory, packed)?
            .read_to_vec(limits.max_blocks_info_size)?;
        let index = decode(
            bytes,
            (flags & 0x3f) as u16,
            unpacked as u32,
            limits.max_lzma_memory_kib,
        )?;
        let data_end = if tail { directory } else { end };
        let mut data_start = if tail { start } else { directory + packed };
        if !legacy && flags & 0x200 != 0 {
            data_start = align(data_start, data_end)?;
        }
        let mut index = EndianReader::new(Cursor::new(index), Endian::Big);
        index.read_bytes(16)?; // Directory hash
        let block_count = count(&mut index, limits.max_blocks, 10)?;
        let mut blocks = Vec::with_capacity(block_count);
        let mut packed = data_start;
        let mut unpacked = 0_u64;
        for _ in 0..block_count {
            let size = index.read_u32()?;
            let packed_size = index.read_u32()?;
            let codec = index.read_u16()? & 0x3f;
            if u64::from(size) > limits.max_uncompressed_block_size
                || u64::from(packed_size) > limits.max_compressed_block_size
            {
                return Err(Error::invalid_data("UnityFS block exceeds size limit"));
            }
            if codec == 0 && size != packed_size {
                return Err(Error::invalid_data(
                    "uncompressed UnityFS block has mismatched sizes",
                ));
            }
            blocks.push(Block {
                packed,
                unpacked,
                size,
                packed_size,
                codec,
            });
            packed = end_of(packed, u64::from(packed_size), data_end)?;
            unpacked = end_of(unpacked, u64::from(size), u64::MAX)?;
        }
        let entry_count = count(&mut index, limits.max_entries, 21)?;
        let mut entries = Vec::with_capacity(entry_count);
        for _ in 0..entry_count {
            let offset = nonnegative(index.read_i64()?)?;
            let size = nonnegative(index.read_i64()?)?;
            end_of(offset, size, unpacked)?;
            let flags = index.read_u32()?;
            let path = index.read_c_string_required(limits.max_path_length, "UnityFS path")?;
            entries.push(BundleEntry {
                offset,
                size,
                flags,
                path,
            });
        }
        Ok(Self {
            revision,
            entries,
            storage: Arc::new(Storage {
                input: region.clone(),
                blocks,
                lzma_kib: limits.max_lzma_memory_kib,
                solid_cache: Mutex::new(None),
            }),
        })
    }

    pub fn entry_region(&self, index: usize) -> Result<Region> {
        let entry = self
            .entries
            .get(index)
            .ok_or_else(|| Error::invalid_data("UnityFS entry index out of bounds"))?;
        Region::new(
            Arc::new(Entry {
                storage: Arc::clone(&self.storage),
                start: entry.offset,
                size: entry.size,
                cache: Mutex::new(None),
            }),
            0,
            entry.size,
        )
    }
}

struct Entry {
    storage: Arc<Storage>,
    start: u64,
    size: u64,
    /// At most one decompressed block per open entry (so at most one per
    /// worker thread) when reading multi-block bundles concurrently.
    cache: Mutex<Option<(usize, Vec<u8>)>>,
}

impl Source for Entry {
    fn len(&self) -> u64 {
        self.size
    }

    fn read_exact_at(&self, offset: u64, mut output: &mut [u8]) -> io::Result<()> {
        let error = |_: Error| io::Error::from(io::ErrorKind::InvalidData);
        end_of(offset, output.len() as u64, self.size).map_err(error)?;
        let storage = &self.storage;
        let mut logical = self.start + offset;
        let base = storage
            .blocks
            .partition_point(|block| block.unpacked + u64::from(block.size) <= logical);
        for (index, block) in storage.blocks.iter().enumerate().skip(base) {
            if output.is_empty() {
                break;
            }
            let start = (logical - block.unpacked) as usize;
            let take = (block.size as usize - start).min(output.len());
            if take == 0 {
                continue;
            }
            let (target, rest) = output.split_at_mut(take);
            if block.codec == 0 {
                storage
                    .input
                    .read_exact_at(block.packed + start as u64, target)
                    .map_err(into_io)?;
            } else if storage.blocks.len() == 1 {
                let block_data = {
                    let mut cache = storage
                        .solid_cache
                        .lock()
                        .map_err(|_| io::Error::other("bundle cache was poisoned"))?;
                    if let Some(existing) = cache.as_ref() {
                        Arc::clone(existing)
                    } else {
                        let region = storage
                            .input
                            .subregion(block.packed, u64::from(block.packed_size))
                            .map_err(into_io)?;
                        let input = region
                            .read_to_vec(u64::from(block.packed_size))
                            .map_err(into_io)?;
                        let decoded = Arc::new(
                            decode(input, block.codec, block.size, storage.lzma_kib)
                                .map_err(into_io)?,
                        );
                        *cache = Some(Arc::clone(&decoded));
                        decoded
                    }
                };
                let data = block_data
                    .get(start..start + take)
                    .ok_or(io::ErrorKind::UnexpectedEof)?;
                target.copy_from_slice(data);
            } else {
                let mut cache = self
                    .cache
                    .lock()
                    .map_err(|_| io::Error::other("bundle cache was poisoned"))?;
                if !cache.as_ref().is_some_and(|(cached, _)| *cached == index) {
                    *cache = None;
                    let region = storage
                        .input
                        .subregion(block.packed, u64::from(block.packed_size))
                        .map_err(into_io)?;
                    let input = region
                        .read_to_vec(u64::from(block.packed_size))
                        .map_err(into_io)?;
                    *cache = Some((
                        index,
                        decode(input, block.codec, block.size, storage.lzma_kib)
                            .map_err(into_io)?,
                    ));
                }
                let data = cache
                    .as_ref()
                    .and_then(|(_, data)| data.get(start..start + take))
                    .ok_or(io::ErrorKind::UnexpectedEof)?;
                target.copy_from_slice(data);
            }
            logical += take as u64;
            output = rest;
        }
        if output.is_empty() {
            Ok(())
        } else {
            Err(io::ErrorKind::UnexpectedEof.into())
        }
    }
}

fn into_io(error: Error) -> io::Error {
    match error {
        Error::Io(error) => error,
        Error::InvalidData(_) => io::Error::new(io::ErrorKind::InvalidData, error),
        Error::Unsupported(_) => io::Error::new(io::ErrorKind::Unsupported, error),
    }
}

fn align(start: u64, limit: u64) -> Result<u64> {
    end_of(start, (16 - start % 16) % 16, limit)
}

fn end_of(offset: u64, size: u64, limit: u64) -> Result<u64> {
    offset
        .checked_add(size)
        .filter(|end| *end <= limit)
        .ok_or_else(|| Error::invalid_data("UnityFS data range exceeds its container"))
}

fn nonnegative(value: i64) -> Result<u64> {
    u64::try_from(value).map_err(|_| Error::invalid_data("negative UnityFS offset or size"))
}

fn count(reader: &mut EndianReader<Cursor<Vec<u8>>>, max: usize, min_bytes: u64) -> Result<usize> {
    let value = usize::try_from(reader.read_i32()?)
        .map_err(|_| Error::invalid_data("negative UnityFS record count"))?;
    if value > max {
        return Err(Error::invalid_data("UnityFS record count exceeds limit"));
    }
    if value as u64 > reader.remaining()? / min_bytes {
        return Err(Error::invalid_data(
            "UnityFS record count exceeds directory size",
        ));
    }
    Ok(value)
}

fn decode(input: Vec<u8>, codec: u16, size: u32, lzma_kib: u32) -> Result<Vec<u8>> {
    if codec == 0 && input.len() == size as usize {
        return Ok(input);
    }
    if !matches!(codec, 1..=3) {
        return Err(if codec == 0 {
            Error::invalid_data("UnityFS directory has mismatched sizes")
        } else {
            Error::unsupported(format!("UnityFS compression code {codec}"))
        });
    }
    let mut output = vec![0; size as usize];
    if codec == 1 {
        let [properties, a, b, c, d] = *input
            .first_chunk::<5>()
            .ok_or_else(|| Error::invalid_data("truncated UnityFS LZMA header"))?;
        let dict = u32::from_le_bytes([a, b, c, d]);
        let required = lzma_rust2::lzma_get_memory_usage_by_props(dict, properties)
            .map_err(|_| Error::invalid_data("invalid UnityFS LZMA properties"))?;
        if required > lzma_kib {
            return Err(Error::invalid_data("UnityFS LZMA dictionary exceeds limit"));
        }
        let mut reader = lzma_rust2::LzmaReader::new_with_props(
            &input[5..],
            u64::from(size),
            properties,
            dict,
            None,
        )
        .map_err(|_| Error::invalid_data("invalid UnityFS LZMA stream"))?;
        reader
            .read_exact(&mut output)
            .map_err(|_| Error::invalid_data("truncated UnityFS LZMA stream"))?;
        if reader
            .read(&mut [0])
            .map_err(|_| Error::invalid_data("invalid UnityFS LZMA ending"))?
            != 0
        {
            return Err(Error::invalid_data(
                "UnityFS LZMA output exceeds declared size",
            ));
        }
    } else {
        let written = lz4_flex::block::decompress_into(&input, &mut output)
            .map_err(|_| Error::invalid_data("invalid UnityFS LZ4 block"))?;
        if written != output.len() {
            return Err(Error::invalid_data("UnityFS LZ4 output size mismatch"));
        }
    }
    Ok(output)
}
