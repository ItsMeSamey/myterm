//! Sparse viewport-only overflow scalars; ordinary cells stay 24 bytes.
//! Ghostty's pinned page.grapheme_max_len is 64 suffix scalars plus base.
use std::collections::BTreeMap;
pub(crate) const OVERFLOW: u32 = 1 << 9;
pub(crate) const MAX_CLUSTER: usize = 65;
#[derive(Default)]
pub struct MytermGraphemes {
    // Only the suffix beyond the three inline scalars is duplicated.
    entries: BTreeMap<usize, Vec<u32>>,
}

impl MytermGraphemes {
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    // Returns true when the suffix changes, even if the inline cell is equal.
    // Allocation is confined to newly occupied/changed long cells.
    pub(crate) fn set(&mut self, index: usize, suffix: &[u32]) -> bool {
        if suffix.is_empty() {
            return self.entries.remove(&index).is_some();
        }
        let value = self.entries.entry(index).or_default();
        if value.as_slice() == suffix {
            return false;
        }
        value.clear();
        value.extend_from_slice(suffix);
        if value.capacity() > 16 && value.capacity() > value.len() * 3 {
            value.shrink_to_fit();
        }
        true
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_graphemes_free(store: *mut MytermGraphemes) {
    if !store.is_null() {
        drop(unsafe { Box::from_raw(store) });
    }
}

/// Borrowed until the next snapshot/free of this GUI-owned store.
/// No session or PTY lock is taken by paint.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_graphemes_suffix(
    store: *const MytermGraphemes,
    index: usize,
    len: *mut usize,
) -> *const u32 {
    let Some(len) = (unsafe { len.as_mut() }) else {
        return std::ptr::null();
    };
    *len = 0;
    let Some(value) = (unsafe { store.as_ref() }).and_then(|s| s.entries.get(&index)) else {
        return std::ptr::null();
    };
    *len = value.len();
    value.as_ptr()
}

/// Conservative retained bytes for the sparse preview budget (payload
/// capacity plus per-entry tree/Vec allowance; not a whole-process RSS).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_graphemes_bytes(store: *const MytermGraphemes) -> usize {
    unsafe { store.as_ref() }.map_or(0, |s| {
        s.entries.values().fold(0usize, |n, v| {
            n.saturating_add(64)
                .saturating_add(v.capacity().saturating_mul(std::mem::size_of::<u32>()))
        })
    })
}
// Transfer a GUI-owned opaque handle into a Rust owner during a snapshot,
// then restore it. A viewport containing only inline cells has a null handle.
pub(crate) unsafe fn with_store<T>(
    handle: *mut *mut MytermGraphemes,
    f: impl FnOnce(Option<&mut Option<Box<MytermGraphemes>>>) -> T,
) -> T {
    let Some(handle) = (unsafe { handle.as_mut() }) else {
        return f(None);
    };
    let mut store = if (*handle).is_null() {
        None
    } else {
        Some(unsafe { Box::from_raw(*handle) })
    };
    *handle = std::ptr::null_mut();
    let result = f(Some(&mut store));
    if let Some(store) = store.filter(|s| !s.is_empty()) {
        *handle = Box::into_raw(store);
    }
    result
}
