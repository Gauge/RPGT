//! Scan-wide and per-file memoisation of validated [`TypeTreeLayout`]s.
//!
//! Keyed by `(class_id, script_id, old_type_hash, node_count)` with node-level
//! verification so forged or colliding hashes never reuse a mismatched layout.

use std::collections::HashMap;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use super::serialized::{SerializedType, TypeTreeNode};
use super::type_tree::TypeTreeLayout;
use super::Result;

const MAX_CACHED_LAYOUTS: usize = 8192;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TypeTreeLayoutKey {
    class_id: i32,
    script_id: Option<[u8; 16]>,
    old_type_hash: Option<[u8; 16]>,
    node_count: usize,
}

type LayoutBucket = Vec<(Arc<[u32]>, TypeTreeLayout)>;

#[derive(Default)]
struct LayoutCacheInner {
    entries: HashMap<TypeTreeLayoutKey, LayoutBucket>,
    total: usize,
}

/// Scan-wide memoisation of validated [`TypeTreeLayout`]s.
#[derive(Default)]
pub(crate) struct TypeTreeLayoutCache {
    inner: RwLock<LayoutCacheInner>,
    #[cfg(test)]
    builds: AtomicUsize,
}

impl TypeTreeLayoutCache {
    #[cfg(test)]
    pub(crate) fn build_count(&self) -> usize {
        self.builds.load(Ordering::Relaxed)
    }

    pub(super) fn get_or_build(
        &self,
        kind: &SerializedType,
        nodes: &[TypeTreeNode],
        maximum_bytes: usize,
    ) -> Result<(TypeTreeLayout, usize)> {
        let index_bytes =
            TypeTreeLayout::check_budget(nodes.len(), 0, maximum_bytes, "TypeTree subtree index")?;
        let key = TypeTreeLayoutKey {
            class_id: kind.class_id,
            script_id: kind.script_id,
            old_type_hash: kind.old_type_hash,
            node_count: nodes.len(),
        };
        if let Ok(guard) = self.inner.read() {
            if let Some(bucket) = guard.entries.get(&key) {
                for (levels, layout) in bucket {
                    if levels.len() == nodes.len()
                        && levels
                            .iter()
                            .zip(nodes)
                            .all(|(&level, node)| level == node.level)
                    {
                        return Ok((layout.clone(), index_bytes));
                    }
                }
            }
        }
        let layout = TypeTreeLayout::new(nodes)?;
        #[cfg(test)]
        self.builds.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut guard) = self.inner.write() {
            if guard.total < MAX_CACHED_LAYOUTS {
                let bucket = guard.entries.entry(key).or_default();
                let already_present = bucket.iter().any(|(levels, _)| {
                    levels.len() == nodes.len()
                        && levels
                            .iter()
                            .zip(nodes)
                            .all(|(&level, node)| level == node.level)
                });
                if !already_present {
                    let levels: Arc<[u32]> = nodes.iter().map(|node| node.level).collect();
                    bucket.push((levels, layout.clone()));
                    guard.total += 1;
                }
            }
        }
        Ok((layout, index_bytes))
    }
}

/// Per-file layout cache backed by a scan-wide [`TypeTreeLayoutCache`].
/// Within a file, each `serialized_type_index` resolves in O(1) without locking
/// or re-verifying node levels.
pub(crate) struct FileLayoutCache<'a> {
    scan_cache: &'a TypeTreeLayoutCache,
    by_type: Vec<Option<TypeTreeLayout>>,
}

impl<'a> FileLayoutCache<'a> {
    pub(crate) fn new(scan_cache: &'a TypeTreeLayoutCache, type_count: usize) -> Self {
        Self {
            scan_cache,
            by_type: vec![None; type_count],
        }
    }

    pub(super) fn get_or_build(
        &mut self,
        type_index: usize,
        kind: &SerializedType,
        nodes: &[TypeTreeNode],
        maximum_bytes: usize,
    ) -> Result<(TypeTreeLayout, usize)> {
        if let Some(Some(layout)) = self.by_type.get(type_index) {
            let index_bytes = TypeTreeLayout::check_budget(
                nodes.len(),
                0,
                maximum_bytes,
                "TypeTree subtree index",
            )?;
            return Ok((layout.clone(), index_bytes));
        }
        let (layout, index_bytes) = self.scan_cache.get_or_build(kind, nodes, maximum_bytes)?;
        if let Some(slot) = self.by_type.get_mut(type_index) {
            *slot = Some(layout.clone());
        }
        Ok((layout, index_bytes))
    }
}
