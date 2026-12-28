//! Sorting without a copy of the standard sort for each caller.
//!
//! A sort is 4 KB of WebAssembly for each type and each comparison, and
//! collecting into a B-tree is a sort as well.

use std::cmp::Ordering;
use std::collections::BTreeSet;

/// `sort_by` for indices, stable, in one copy for all comparisons.
#[inline(never)]
pub fn sort_indices(indices: &mut [usize], compare: &mut dyn FnMut(usize, usize) -> Ordering) {
    indices.sort_by(|left, right| compare(*left, *right));
}

/// The set of `items`, one inserted after the other.
pub fn set_of<T: Ord>(items: impl IntoIterator<Item = T>) -> BTreeSet<T> {
    let mut set = BTreeSet::new();
    set.extend(items);
    set
}

#[cfg(test)]
mod tests {
    use super::{set_of, sort_indices};

    #[test]
    fn equal_indices_keep_their_order() {
        let keys = [2, 1, 2, 0, 1];
        let mut indices: Vec<usize> = (0..keys.len()).collect();
        sort_indices(&mut indices, &mut |a, b| keys[a].cmp(&keys[b]));
        assert_eq!(indices, [3, 1, 4, 0, 2]);
        assert_eq!(set_of(keys).into_iter().collect::<Vec<_>>(), [0, 1, 2]);
    }
}
