//! O(1) per-key reactive entity store built on Dioxus 0.7 `SelectorScope`.
//!
//! In `dioxus-stores 0.7.10`, `Store<HashMap<K, V>>::get(&key)` calls
//! `contains_key()` -> `track_shallow()`, subscribing every reader to every
//! insertion/removal of any key in the map (O(N) fan-out). Conversely,
//! `get_unchecked(key)` subscribes per key via `hash_child_unmapped(&key)`,
//! but `HashMap::remove` / `clear` / `retain` do not mark the removed key's
//! hashed child dirty.
//!
//! [`EntityMap`] + [`EntityStoreExt`] solve both:
//! - [`EntityStoreExt::get_tracked`] subscribes strictly to
//!   `hash_child_unmapped(&key)` (O(1)) without tracking the root map.
//! - [`EntityStoreExt::insert_entry`] skips dirtying when the value is
//!   unchanged (`PartialEq`), dirties ONLY the inserted key (and any evicted
//!   key if over capacity), and never dirties the root map.
//! - [`EntityStoreExt::remove_entry`] explicitly dirties `hash_child_unmapped(&key)`.
//! - [`EntityStoreExt::clear_entries`] recursively dirties the root selector so
//!   every live subscriber observes removal cleanly.

use dioxus::prelude::*;
use dioxus_stores::{GlobalStore, Store};
use lru::LruCache;
use std::borrow::Borrow;
use std::cell::RefCell;
use std::hash::Hash;
use std::num::NonZeroUsize;

/// Bounded O(1) LRU entity storage.
///
/// Uses `RefCell<LruCache<K, V>>` inside the single-threaded Dioxus `Store` so
/// tracked reads (`get_tracked`) promote hot keys to MRU in O(1) without
/// triggering reactive writes, and `remove_entry` / eviction run in O(1).
pub struct EntityMap<K: Hash + Eq, V> {
    entries: RefCell<LruCache<K, V>>,
    cap: usize,
}

impl<K: Hash + Eq + Clone, V: Clone> Clone for EntityMap<K, V> {
    fn clone(&self) -> Self {
        let cap = self.cap.max(1);
        let mut cloned = LruCache::new(NonZeroUsize::new(cap).expect("cap >= 1"));
        let guard = self.entries.borrow();
        // Iterate oldest -> newest (`iter().rev()`) so recency order is preserved.
        for (k, v) in guard.iter().rev() {
            cloned.put(k.clone(), v.clone());
        }
        Self {
            entries: RefCell::new(cloned),
            cap,
        }
    }
}

impl<K: Hash + Eq + std::fmt::Debug, V: std::fmt::Debug> std::fmt::Debug for EntityMap<K, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EntityMap")
            .field("len", &self.entries.borrow().len())
            .field("cap", &self.cap)
            .finish()
    }
}

impl<K: Hash + Eq, V> EntityMap<K, V> {
    pub fn new(cap: usize) -> Self {
        let cap = cap.max(1);
        Self {
            entries: RefCell::new(LruCache::new(NonZeroUsize::new(cap).expect("cap >= 1"))),
            cap,
        }
    }
}

/// Idiomatic global reactive entity store (`dioxus_stores::GlobalStore`).
pub type GlobalEntityStore<K, V> = GlobalStore<EntityMap<K, V>>;

/// O(1) per-key reactive operations on `Store<EntityMap<K, V>>`.
pub trait EntityStoreExt<K, V> {
    /// Tracked read for a single `key`: subscribes ONLY to `key`'s hashed child
    /// selector, so writes to other keys never re-render this reader.
    fn get_tracked<Q>(&self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: ?Sized + Hash + Eq;

    /// Untracked read for a single `key`.
    fn peek_entry<Q>(&self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: ?Sized + Hash + Eq;

    /// Insert or update `key`. Returns `true` if the stored value changed.
    /// Dirties ONLY `key` (plus any evicted key if the map exceeded `cap`).
    fn insert_entry(&self, key: K, value: V) -> bool;

    /// Remove `key` and explicitly dirty `key`'s hashed child selector so
    /// existing subscribers re-render and observe `None`.
    #[allow(dead_code)]
    fn remove_entry<Q>(&self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: ?Sized + Hash + Eq;

    /// Retain only entries satisfying `keep`, explicitly dirtying every removed
    /// key's hashed child selector so live subscribers observe removal cleanly.
    fn retain_entries<F>(&self, keep: F) -> usize
    where
        F: FnMut(&K, &V) -> bool;

    /// Evict least-recently-used entries until at most `keep_cap` remain,
    /// explicitly dirtying each evicted key's hashed child selector.
    fn trim_lru(&self, keep_cap: usize) -> usize;

    /// Clear all entries and mark the root selector dirty recursively so every
    /// live subscriber re-renders.
    fn clear_entries(&self);

    /// Untracked snapshot of all stored entries (e.g. for encrypted persistence).
    fn snapshot_entries(&self) -> std::collections::HashMap<K, V>;
}

impl<K, V> EntityStoreExt<K, V> for Store<EntityMap<K, V>>
where
    K: Eq + Hash + Clone + 'static,
    V: Clone + PartialEq + 'static,
{
    fn get_tracked<Q>(&self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: ?Sized + Hash + Eq,
    {
        (*self.selector()).hash_child_unmapped(&key).track();
        self.selector()
            .peek()
            .entries
            .borrow_mut()
            .get(key)
            .cloned()
    }

    fn peek_entry<Q>(&self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: ?Sized + Hash + Eq,
    {
        self.selector().peek().entries.borrow().peek(key).cloned()
    }

    fn insert_entry(&self, key: K, value: V) -> bool {
        {
            let map = self.selector().peek();
            let mut lru = map.entries.borrow_mut();
            if lru.peek(&key) == Some(&value) {
                // Promote hot key on unchanged touch without dirtying subscribers.
                let _ = lru.get(&key);
                return false;
            }
        }
        let evicted = {
            let map = self.selector().write_untracked();
            let mut lru = map.entries.borrow_mut();
            match lru.push(key.clone(), value) {
                Some((evicted_key, _)) if evicted_key != key => Some(evicted_key),
                _ => None,
            }
        };
        (*self.selector()).hash_child_unmapped(&key).mark_dirty();
        if let Some(evicted) = evicted {
            (*self.selector())
                .hash_child_unmapped(&evicted)
                .mark_dirty();
        }
        true
    }

    fn remove_entry<Q>(&self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: ?Sized + Hash + Eq,
    {
        let removed = {
            let map = self.selector().write_untracked();
            map.entries.borrow_mut().pop(key)
        };
        if removed.is_some() {
            (*self.selector()).hash_child_unmapped(&key).mark_dirty();
        }
        removed
    }

    fn retain_entries<F>(&self, mut keep: F) -> usize
    where
        F: FnMut(&K, &V) -> bool,
    {
        // Phase 1: snapshot entries under a brief read borrow and release it before
        // invoking the caller's predicate (so `keep` can safely inspect signals or
        // even this store without triggering RefCell AlreadyBorrowed panics).
        let snapshot: Vec<(K, V)> = {
            let map = self.selector().peek();
            let lru = map.entries.borrow();
            lru.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        // Phase 2: evaluate predicate with zero borrows held.
        let to_remove: Vec<K> = snapshot
            .into_iter()
            .filter_map(|(k, v)| (!keep(&k, &v)).then_some(k))
            .collect();
        if to_remove.is_empty() {
            return 0;
        }
        // Phase 3: remove keys and mark only actually removed entries dirty.
        let removed_keys: Vec<K> = {
            let map = self.selector().write_untracked();
            let mut lru = map.entries.borrow_mut();
            let mut removed = Vec::with_capacity(to_remove.len());
            for k in to_remove {
                if lru.pop(&k).is_some() {
                    removed.push(k);
                }
            }
            removed
        };
        for k in &removed_keys {
            (*self.selector()).hash_child_unmapped(k).mark_dirty();
        }
        removed_keys.len()
    }

    fn trim_lru(&self, keep_cap: usize) -> usize {
        let removed_keys: Vec<K> = {
            let map = self.selector().write_untracked();
            let mut lru = map.entries.borrow_mut();
            let mut evicted = Vec::new();
            while lru.len() > keep_cap {
                let Some((k, _)) = lru.pop_lru() else {
                    break;
                };
                evicted.push(k);
            }
            evicted
        };
        for k in &removed_keys {
            (*self.selector()).hash_child_unmapped(k).mark_dirty();
        }
        removed_keys.len()
    }

    fn clear_entries(&self) {
        let had_any = {
            let map = self.selector().write_untracked();
            let mut lru = map.entries.borrow_mut();
            let had = !lru.is_empty();
            lru.clear();
            had
        };
        if had_any {
            self.selector().mark_dirty();
        }
    }

    fn snapshot_entries(&self) -> std::collections::HashMap<K, V> {
        self.selector()
            .peek()
            .entries
            .borrow()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dioxus::core::NoOpMutations;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn updating_other_key_does_not_rerender_unrelated_subscriber() {
        type StringStore = Store<EntityMap<String, String>>;
        type StoreSlot = std::rc::Rc<std::cell::RefCell<Option<StringStore>>>;

        let renders_a = Arc::new(AtomicUsize::new(0));
        let renders_b = Arc::new(AtomicUsize::new(0));
        let store_slot: StoreSlot = std::rc::Rc::new(std::cell::RefCell::new(None));

        #[derive(Props, Clone)]
        struct LeafProps {
            store: StringStore,
            key_name: String,
            renders: Arc<AtomicUsize>,
        }
        impl PartialEq for LeafProps {
            fn eq(&self, other: &Self) -> bool {
                self.store == other.store && self.key_name == other.key_name
            }
        }

        #[component]
        fn Leaf(props: LeafProps) -> Element {
            props.renders.fetch_add(1, Ordering::SeqCst);
            let val = props.store.get_tracked(props.key_name.as_str()).unwrap_or_default();
            rsx! { span { "{val}" } }
        }

        #[derive(Props, Clone)]
        struct RootProps {
            renders_a: Arc<AtomicUsize>,
            renders_b: Arc<AtomicUsize>,
            store_slot: StoreSlot,
        }
        impl PartialEq for RootProps {
            fn eq(&self, _other: &Self) -> bool {
                true
            }
        }

        #[component]
        fn Root(props: RootProps) -> Element {
            let store = dioxus_stores::use_store(|| EntityMap::<String, String>::new(16));
            *props.store_slot.borrow_mut() = Some(store);
            rsx! {
                div {
                    Leaf { store, key_name: "a".to_string(), renders: props.renders_a.clone() }
                    Leaf { store, key_name: "b".to_string(), renders: props.renders_b.clone() }
                }
            }
        }

        let mut dom = VirtualDom::new_with_props(
            Root,
            RootProps {
                renders_a: renders_a.clone(),
                renders_b: renders_b.clone(),
                store_slot: store_slot.clone(),
            },
        );
        dom.rebuild_in_place();
        assert_eq!(renders_a.load(Ordering::SeqCst), 1);
        assert_eq!(renders_b.load(Ordering::SeqCst), 1);

        let store = std::cell::RefCell::borrow(&store_slot).expect("store mounted");
        let rt = dom.runtime();
        let _guard = dioxus::core::RuntimeGuard::new(rt.clone());
        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            assert!(store.insert_entry("b".to_string(), "hello-b".to_string()));
        });
        dom.render_immediate(&mut NoOpMutations);

        assert_eq!(
            renders_a.load(Ordering::SeqCst),
            1,
            "subscriber for key 'a' must NOT re-render when key 'b' changes"
        );
        assert_eq!(
            renders_b.load(Ordering::SeqCst),
            2,
            "subscriber for key 'b' must re-render when key 'b' changes"
        );

        // Inserting the identical value for 'b' is a no-op (zero extra renders).
        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            assert!(!store.insert_entry("b".to_string(), "hello-b".to_string()));
        });
        dom.render_immediate(&mut NoOpMutations);
        assert_eq!(renders_b.load(Ordering::SeqCst), 2);

        // Removing 'b' MUST dirty 'b' so its subscriber re-renders (unlike raw HashMap::remove).
        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            assert_eq!(store.remove_entry(&"b".to_string()), Some("hello-b".to_string()));
        });
        dom.render_immediate(&mut NoOpMutations);
        assert_eq!(renders_a.load(Ordering::SeqCst), 1);
        assert_eq!(renders_b.load(Ordering::SeqCst), 3);

        // Re-insert both and verify `clear_entries` wakes both subscribers.
        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            store.insert_entry("a".to_string(), "v1".to_string());
            store.insert_entry("b".to_string(), "v2".to_string());
        });
        dom.render_immediate(&mut NoOpMutations);
        assert_eq!(renders_a.load(Ordering::SeqCst), 2);
        assert_eq!(renders_b.load(Ordering::SeqCst), 4);

        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            store.clear_entries();
        });
        dom.render_immediate(&mut NoOpMutations);
        assert_eq!(renders_a.load(Ordering::SeqCst), 3);
        assert_eq!(renders_b.load(Ordering::SeqCst), 5);
    }

    #[test]
    fn lru_eviction_keeps_recently_read_entries_alive() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let rt = vdom.runtime();
        let _guard = dioxus::core::RuntimeGuard::new(rt.clone());
        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            let store = Store::new(EntityMap::<String, String>::new(2));
            store.insert_entry("a".to_string(), "1".to_string());
            store.insert_entry("b".to_string(), "2".to_string());
            // Touch "a" via tracked read so "b" becomes LRU.
            assert_eq!(store.get_tracked("a"), Some("1".to_string()));
            // Inserting "c" must evict "b", NOT "a".
            store.insert_entry("c".to_string(), "3".to_string());
            assert_eq!(store.peek_entry("a"), Some("1".to_string()));
            assert_eq!(store.peek_entry("b"), None);
            assert_eq!(store.peek_entry("c"), Some("3".to_string()));
        });
    }
}
