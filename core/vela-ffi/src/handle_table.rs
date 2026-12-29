//! Generic, thread-safe, poison-safe opaque handle table shared across C-ABI (`lib.rs`,
//! `updater_ffi.rs`) and Android JNI (`android_jni.rs`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

/// Maps monotonic non-zero `usize` handle IDs to `Arc<T>` instances.
///
/// Guarantees:
/// - Handle ID `0` is never issued (even across wrap-around), keeping `0` / `NULL` reserved
///   for invalid handles.
/// - All lock acquisitions recover cleanly from lock poisoning so a panic elsewhere cannot
///   brick subsequent handle lookups or teardown.
/// - `get()` returns an `Arc<T>` clone under a brief read lock, preventing raw-pointer UAF
///   and double-free races during concurrent shutdown.
pub(crate) struct HandleTable<T> {
    next_id: AtomicUsize,
    entries: RwLock<HashMap<usize, Arc<T>>>,
}

impl<T> HandleTable<T> {
    pub(crate) fn new() -> Self {
        Self {
            next_id: AtomicUsize::new(1),
            entries: RwLock::new(HashMap::new()),
        }
    }

    fn allocate_id(&self) -> usize {
        loop {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            if id != 0 {
                return id;
            }
        }
    }

    pub(crate) fn insert(&self, value: Arc<T>) -> usize {
        let id = self.allocate_id();
        self.entries
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, value);
        id
    }

    pub(crate) fn get(&self, id: usize) -> Option<Arc<T>> {
        if id == 0 {
            return None;
        }
        self.entries
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .cloned()
    }

    pub(crate) fn remove(&self, id: usize) -> Option<Arc<T>> {
        if id == 0 {
            return None;
        }
        self.entries
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id)
    }

    #[allow(dead_code)]
    pub(crate) fn len(&self) -> usize {
        self.entries.read().unwrap_or_else(|e| e.into_inner()).len()
    }

    #[allow(dead_code)]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn insert_ptr<H>(&self, value: Arc<T>) -> *mut H {
        self.insert(value) as *mut H
    }

    pub(crate) fn get_ptr<H>(&self, handle: *const H) -> Option<Arc<T>> {
        self.get(handle as usize)
    }

    pub(crate) fn remove_ptr<H>(&self, handle: *mut H) -> Option<Arc<T>> {
        self.remove(handle as usize)
    }

    #[cfg(target_os = "android")]
    pub(crate) fn insert_jlong(&self, value: Arc<T>) -> jni::sys::jlong {
        self.insert(value) as jni::sys::jlong
    }

    #[cfg(target_os = "android")]
    pub(crate) fn get_jlong(&self, handle: jni::sys::jlong) -> Option<Arc<T>> {
        if handle <= 0 {
            return None;
        }
        self.get(handle as usize)
    }

    #[cfg(target_os = "android")]
    pub(crate) fn remove_jlong(&self, handle: jni::sys::jlong) -> Option<Arc<T>> {
        if handle <= 0 {
            return None;
        }
        self.remove(handle as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::HandleTable;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[repr(C)]
    struct OpaqueTestHandle {
        _private: [u8; 0],
    }

    #[test]
    fn insert_get_remove_len_and_zero_sentinel() {
        let table = HandleTable::<String>::new();
        assert!(table.is_empty());
        assert_eq!(table.len(), 0);
        assert!(table.get(0).is_none());
        assert!(table.remove(0).is_none());
        assert!(
            table
                .get_ptr::<OpaqueTestHandle>(std::ptr::null())
                .is_none()
        );
        assert!(
            table
                .remove_ptr::<OpaqueTestHandle>(std::ptr::null_mut())
                .is_none()
        );

        let id1 = table.insert(Arc::new("alpha".to_string()));
        let ptr2 = table.insert_ptr::<OpaqueTestHandle>(Arc::new("beta".to_string()));
        assert_ne!(id1, 0);
        assert!(!ptr2.is_null());
        assert_ne!(id1, ptr2 as usize);
        assert_eq!(table.len(), 2);
        assert!(!table.is_empty());

        assert_eq!(table.get(id1).as_deref().map(String::as_str), Some("alpha"));
        assert_eq!(
            table.get_ptr(ptr2).as_deref().map(String::as_str),
            Some("beta")
        );

        let removed1 = table.remove(id1);
        assert_eq!(removed1.as_deref().map(String::as_str), Some("alpha"));
        assert!(table.get(id1).is_none());
        assert!(table.remove(id1).is_none(), "double remove must be a no-op");
        assert_eq!(table.len(), 1);

        let removed2 = table.remove_ptr(ptr2);
        assert_eq!(removed2.as_deref().map(String::as_str), Some("beta"));
        assert!(table.remove_ptr(ptr2).is_none());
        assert_eq!(table.len(), 0);
        assert!(table.is_empty());
    }

    #[test]
    fn allocate_id_skips_zero_on_wraparound() {
        let table = HandleTable::<u32>::new();
        table.next_id.store(usize::MAX, Ordering::Relaxed);

        let id_max = table.insert(Arc::new(1));
        let id_after_wrap = table.insert(Arc::new(2));
        assert_eq!(id_max, usize::MAX);
        assert_eq!(
            id_after_wrap, 1,
            "wraparound must skip 0 and issue non-zero ID"
        );
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn concurrent_insert_lookup_remove_preserves_arc_lifetime() {
        let table = Arc::new(HandleTable::<AtomicUsize>::new());
        let mut threads = Vec::new();
        for tid in 0..8usize {
            let t = table.clone();
            threads.push(std::thread::spawn(move || {
                for iter in 0..100usize {
                    let val = Arc::new(AtomicUsize::new(tid * 1000 + iter));
                    let id = t.insert(val);
                    let looked_up = t.get(id).expect("freshly inserted handle must exist");
                    assert_eq!(looked_up.load(Ordering::Relaxed), tid * 1000 + iter);
                    let removed = t.remove(id).expect("single remove must succeed");
                    assert!(Arc::ptr_eq(&looked_up, &removed));
                    assert!(t.remove(id).is_none());
                    // Existing Arc clone remains valid after removal from table.
                    assert_eq!(looked_up.load(Ordering::Relaxed), tid * 1000 + iter);
                }
            }));
        }
        for jh in threads {
            jh.join().unwrap();
        }
        assert_eq!(table.len(), 0);
    }

    #[test]
    fn poison_recovery_keeps_table_operational() {
        let table = Arc::new(HandleTable::<u64>::new());
        let existing_id = table.insert(Arc::new(42));

        let t_poison = table.clone();
        let res = std::thread::spawn(move || {
            let _guard = t_poison.entries.write().unwrap();
            panic!("intentional write-lock poison");
        })
        .join();
        assert!(res.is_err());

        assert_eq!(table.get(existing_id).as_deref(), Some(&42));
        let new_id = table.insert(Arc::new(99));
        assert_eq!(table.len(), 2);
        assert_eq!(table.remove(new_id).as_deref(), Some(&99));
        assert_eq!(table.remove(existing_id).as_deref(), Some(&42));
        assert_eq!(table.len(), 0);
    }
}
