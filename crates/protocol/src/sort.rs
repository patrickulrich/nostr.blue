//! Code-size-compact stable sorting helpers that avoid per-type / per-closure
//! `core::slice::sort::stable` (`driftsort` + `quicksort` + `smallsort`)
//! monomorphization bloat in WebAssembly binaries.
//!
//! Calling `slice.sort_by(...)` or `slice.sort_by_key(...)` instantiates ~3–4 KiB
//! of sorting machinery per unique `(T, Closure)` pair. Across 500+ UI feed and
//! store sorts, that adds >1.7 MiB of raw WASM code.
//!
//! [`sort_by_compact`] and [`sort_by_key_compact`] instead sort a permutation of
//! `0..slice.len()` using a single non-generic `usize` stable sort, then apply
//! the permutation in-place in O(n) swaps — preserving exact stability while
//! collapsing ~500 sort instantiations down to ONE.

use std::cmp::Ordering;

#[inline(never)]
fn sort_indices_by(len: usize, cmp: &mut dyn FnMut(usize, usize) -> Ordering) -> Vec<usize> {
    let mut indices: Vec<usize> = (0..len).collect();
    indices.sort_by(|&a, &b| cmp(a, b));
    indices
}

#[inline(never)]
fn apply_permutation<T>(slice: &mut [T], perm: &mut [usize]) {
    for i in 0..slice.len() {
        let mut current = i;
        while perm[current] != i {
            let next = perm[current];
            slice.swap(current, next);
            perm[current] = current;
            current = next;
        }
        perm[current] = current;
    }
}

/// Stably sort `slice` in-place using `cmp`, without monomorphizing
/// `core::slice::sort::stable` for `T` or the comparator closure.
pub fn sort_by_compact<T, F>(slice: &mut [T], mut cmp: F)
where
    F: FnMut(&T, &T) -> Ordering,
{
    if slice.len() <= 1 {
        return;
    }
    let mut indices = sort_indices_by(slice.len(), &mut |i, j| cmp(&slice[i], &slice[j]));
    apply_permutation(slice, &mut indices);
}

/// Stably sort `slice` in-place by key `key`, without monomorphizing
/// `core::slice::sort::stable` for `T`, `K`, or the key closure.
pub fn sort_by_key_compact<T, K, F>(slice: &mut [T], mut key: F)
where
    K: Ord,
    F: FnMut(&T) -> K,
{
    sort_by_compact(slice, |a, b| key(a).cmp(&key(b)));
}

/// Extension trait providing code-size-compact stable sorting for slices.
///
/// Drop-in replacement for `slice::sort_by` and `slice::sort_by_key` that
/// avoids per-`(T, Closure)` monomorphization of `core::slice::sort::stable`.
pub trait CompactSortExt<T> {
    fn sort_compact_by<F>(&mut self, cmp: F)
    where
        F: FnMut(&T, &T) -> Ordering;

    fn sort_compact_by_key<K, F>(&mut self, key: F)
    where
        K: Ord,
        F: FnMut(&T) -> K;
}

impl<T> CompactSortExt<T> for [T] {
    #[inline]
    fn sort_compact_by<F>(&mut self, cmp: F)
    where
        F: FnMut(&T, &T) -> Ordering,
    {
        sort_by_compact(self, cmp);
    }

    #[inline]
    fn sort_compact_by_key<K, F>(&mut self, key: F)
    where
        K: Ord,
        F: FnMut(&T) -> K,
    {
        sort_by_key_compact(self, key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_sort_matches_std_and_preserves_stability() {
        let mut items = vec![
            (2u32, "a"),
            (1, "b"),
            (2, "c"),
            (0, "d"),
            (1, "e"),
            (2, "f"),
        ];
        let mut expected = items.clone();
        expected.sort_by_key(|x| x.0);
        sort_by_key_compact(&mut items, |x| x.0);
        assert_eq!(items, expected);
    }

    #[test]
    fn compact_sort_handles_empty_singleton_and_reverse() {
        let mut empty: Vec<i32> = vec![];
        sort_by_compact(&mut empty, |a, b| b.cmp(a));
        assert!(empty.is_empty());

        let mut one = vec![42];
        sort_by_compact(&mut one, |a, b| b.cmp(a));
        assert_eq!(one, [42]);

        let mut nums = vec![3, 1, 4, 1, 5, 9, 2, 6];
        sort_by_compact(&mut nums, |a, b| b.cmp(a));
        assert_eq!(nums, [9, 6, 5, 4, 3, 2, 1, 1]);
    }
}
