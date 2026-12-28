//! Pure-`std` insertion-order-preserving hash map and set replacing `indexmap`.

use std::borrow::Borrow;
use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hash, Hasher};
use std::ops::{Index, IndexMut};

/// Trait matching `indexmap::Equivalent` so borrowed keys (e.g. `&str` vs `JsString`) can look up entries.
pub trait Equivalent<K: ?Sized> {
    fn equivalent(&self, key: &K) -> bool;
}

impl<Q: ?Sized + Eq, K: ?Sized + Borrow<Q>> Equivalent<K> for Q {
    fn equivalent(&self, key: &K) -> bool {
        self == key.borrow()
    }
}

#[derive(Clone)]
struct BucketEntry<K, V> {
    hash: u64,
    key: K,
    value: V,
}

/// Insertion-order-preserving hash map with O(1) amortized lookup.
#[derive(Clone)]
pub struct OrderMap<K, V, S = RandomState> {
    entries: Vec<BucketEntry<K, V>>,
    buckets: Vec<usize>, // usize::MAX = empty slot, else index into `entries`
    hash_builder: S,
}

const EMPTY: usize = usize::MAX;

impl<K, V> OrderMap<K, V, RandomState> {
    pub fn new() -> Self {
        Self::with_hasher(RandomState::new())
    }

    pub fn with_capacity(n: usize) -> Self {
        Self::with_capacity_and_hasher(n, RandomState::new())
    }
}

impl<K, V> Default for OrderMap<K, V, RandomState> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V, S: Default> OrderMap<K, V, S> {
    pub fn default_with_hasher() -> Self {
        Self::with_hasher(S::default())
    }
}

impl<K, V, S> OrderMap<K, V, S> {
    pub fn with_hasher(hash_builder: S) -> Self {
        Self {
            entries: Vec::new(),
            buckets: Vec::new(),
            hash_builder,
        }
    }

    pub fn with_capacity_and_hasher(n: usize, hash_builder: S) -> Self {
        let cap = if n == 0 {
            0
        } else {
            (n * 2).next_power_of_two().max(8)
        };
        Self {
            entries: Vec::with_capacity(n),
            buckets: vec![EMPTY; cap],
            hash_builder,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.buckets.fill(EMPTY);
    }

    pub fn iter(&self) -> Iter<'_, K, V> {
        Iter {
            inner: self.entries.iter(),
        }
    }

    pub fn iter_mut(&mut self) -> IterMut<'_, K, V> {
        IterMut {
            inner: self.entries.iter_mut(),
        }
    }

    pub fn keys(&self) -> Keys<'_, K, V> {
        Keys {
            inner: self.entries.iter(),
        }
    }

    pub fn values(&self) -> Values<'_, K, V> {
        Values {
            inner: self.entries.iter(),
        }
    }

    pub fn values_mut(&mut self) -> ValuesMut<'_, K, V> {
        ValuesMut {
            inner: self.entries.iter_mut(),
        }
    }

    pub fn into_values(self) -> IntoValues<K, V> {
        IntoValues {
            inner: self.entries.into_iter(),
        }
    }

    pub fn into_keys(self) -> IntoKeys<K, V> {
        IntoKeys {
            inner: self.entries.into_iter(),
        }
    }

    pub fn get_index(&self, index: usize) -> Option<(&K, &V)> {
        self.entries.get(index).map(|e| (&e.key, &e.value))
    }

    pub fn get_index_mut(&mut self, index: usize) -> Option<(&mut K, &mut V)> {
        self.entries.get_mut(index).map(|e| (&mut e.key, &mut e.value))
    }

    pub fn first(&self) -> Option<(&K, &V)> {
        self.entries.first().map(|e| (&e.key, &e.value))
    }

    pub fn last(&self) -> Option<(&K, &V)> {
        self.entries.last().map(|e| (&e.key, &e.value))
    }
}

impl<K: Eq + Hash, V, S: BuildHasher> OrderMap<K, V, S> {
    fn hash_key<Q: Hash + ?Sized>(&self, key: &Q) -> u64 {
        let mut h = self.hash_builder.build_hasher();
        key.hash(&mut h);
        h.finish()
    }

    fn rebuild_buckets(&mut self, new_cap: usize) {
        self.buckets = vec![EMPTY; new_cap];
        let mask = new_cap - 1;
        for (idx, entry) in self.entries.iter().enumerate() {
            let mut slot = (entry.hash as usize) & mask;
            while self.buckets[slot] != EMPTY {
                slot = (slot + 1) & mask;
            }
            self.buckets[slot] = idx;
        }
    }

    fn ensure_capacity(&mut self) {
        if self.buckets.is_empty() {
            self.rebuild_buckets(8);
        } else if (self.entries.len() + 1) * 4 >= self.buckets.len() * 3 {
            self.rebuild_buckets(self.buckets.len() * 2);
        }
    }

    fn find_slot<Q: Hash + Equivalent<K> + ?Sized>(&self, key: &Q) -> Option<(usize, usize)> {
        if self.buckets.is_empty() {
            return None;
        }
        let hash = self.hash_key(key);
        let mask = self.buckets.len() - 1;
        let mut slot = (hash as usize) & mask;
        loop {
            let idx = self.buckets[slot];
            if idx == EMPTY {
                return None;
            }
            let e = &self.entries[idx];
            if e.hash == hash && key.equivalent(&e.key) {
                return Some((slot, idx));
            }
            slot = (slot + 1) & mask;
        }
    }

    pub fn contains_key<Q: Hash + Equivalent<K> + ?Sized>(&self, key: &Q) -> bool {
        self.find_slot(key).is_some()
    }

    pub fn get<Q: Hash + Equivalent<K> + ?Sized>(&self, key: &Q) -> Option<&V> {
        self.find_slot(key).map(|(_, idx)| &self.entries[idx].value)
    }

    pub fn get_mut<Q: Hash + Equivalent<K> + ?Sized>(&mut self, key: &Q) -> Option<&mut V> {
        self.find_slot(key)
            .map(|(_, idx)| &mut self.entries[idx].value)
    }

    pub fn get_full<Q: Hash + Equivalent<K> + ?Sized>(&self, key: &Q) -> Option<(usize, &K, &V)> {
        self.find_slot(key)
            .map(|(_, idx)| (idx, &self.entries[idx].key, &self.entries[idx].value))
    }

    pub fn get_index_of<Q: Hash + Equivalent<K> + ?Sized>(&self, key: &Q) -> Option<usize> {
        self.find_slot(key).map(|(_, idx)| idx)
    }

    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        self.insert_full(key, value).1
    }

    pub fn insert_full(&mut self, key: K, value: V) -> (usize, Option<V>) {
        if let Some((_, idx)) = self.find_slot(&key) {
            return (idx, Some(std::mem::replace(&mut self.entries[idx].value, value)));
        }
        self.ensure_capacity();
        let hash = self.hash_key(&key);
        let idx = self.entries.len();
        self.entries.push(BucketEntry { hash, key, value });
        let mask = self.buckets.len() - 1;
        let mut slot = (hash as usize) & mask;
        while self.buckets[slot] != EMPTY {
            slot = (slot + 1) & mask;
        }
        self.buckets[slot] = idx;
        (idx, None)
    }

    pub fn shift_insert(&mut self, index: usize, key: K, value: V) -> Option<V> {
        if let Some((_, old_idx)) = self.find_slot(&key) {
            let old = std::mem::replace(&mut self.entries[old_idx].value, value);
            if old_idx != index {
                let entry = self.entries.remove(old_idx);
                let target = index.min(self.entries.len());
                self.entries.insert(target, entry);
                let cap = self.buckets.len();
                self.rebuild_buckets(cap);
            }
            return Some(old);
        }
        assert!(index <= self.entries.len(), "shift_insert index out of bounds");
        self.ensure_capacity();
        let hash = self.hash_key(&key);
        self.entries.insert(index, BucketEntry { hash, key, value });
        let cap = self.buckets.len();
        self.rebuild_buckets(cap);
        None
    }

    pub fn entry(&mut self, key: K) -> Entry<'_, K, V, S> {
        if let Some((_, idx)) = self.find_slot(&key) {
            Entry::Occupied(OccupiedEntry { map: self, idx })
        } else {
            Entry::Vacant(VacantEntry { map: self, key })
        }
    }

    pub fn shift_remove<Q: Hash + Equivalent<K> + ?Sized>(&mut self, key: &Q) -> Option<V> {
        self.shift_remove_full(key).map(|(_, _, v)| v)
    }

    pub fn shift_remove_full<Q: Hash + Equivalent<K> + ?Sized>(
        &mut self,
        key: &Q,
    ) -> Option<(usize, K, V)> {
        let (_, idx) = self.find_slot(key)?;
        let removed = self.entries.remove(idx);
        let cap = self.buckets.len();
        self.rebuild_buckets(cap);
        Some((idx, removed.key, removed.value))
    }

    pub fn shift_remove_index(&mut self, index: usize) -> Option<(K, V)> {
        if index >= self.entries.len() {
            return None;
        }
        let removed = self.entries.remove(index);
        let cap = self.buckets.len();
        self.rebuild_buckets(cap);
        Some((removed.key, removed.value))
    }

    pub fn swap_remove<Q: Hash + Equivalent<K> + ?Sized>(&mut self, key: &Q) -> Option<V> {
        self.swap_remove_full(key).map(|(_, _, v)| v)
    }

    pub fn swap_remove_full<Q: Hash + Equivalent<K> + ?Sized>(
        &mut self,
        key: &Q,
    ) -> Option<(usize, K, V)> {
        let (_, idx) = self.find_slot(key)?;
        let removed = self.entries.swap_remove(idx);
        let cap = self.buckets.len();
        self.rebuild_buckets(cap);
        Some((idx, removed.key, removed.value))
    }

    pub fn swap_remove_index(&mut self, index: usize) -> Option<(K, V)> {
        if index >= self.entries.len() {
            return None;
        }
        let removed = self.entries.swap_remove(index);
        let cap = self.buckets.len();
        self.rebuild_buckets(cap);
        Some((removed.key, removed.value))
    }

    pub fn retain<F>(&mut self, mut keep: F)
    where
        F: FnMut(&K, &mut V) -> bool,
    {
        self.entries.retain_mut(|e| keep(&e.key, &mut e.value));
        if !self.buckets.is_empty() {
            let cap = self.buckets.len();
            self.rebuild_buckets(cap);
        }
    }

    pub fn sort_keys(&mut self)
    where
        K: Ord,
    {
        self.entries.sort_by(|a, b| a.key.cmp(&b.key));
        if !self.buckets.is_empty() {
            let cap = self.buckets.len();
            self.rebuild_buckets(cap);
        }
    }
}

pub enum Entry<'a, K, V, S = RandomState> {
    Occupied(OccupiedEntry<'a, K, V, S>),
    Vacant(VacantEntry<'a, K, V, S>),
}

pub struct OccupiedEntry<'a, K, V, S> {
    map: &'a mut OrderMap<K, V, S>,
    idx: usize,
}

impl<'a, K, V, S> OccupiedEntry<'a, K, V, S> {
    pub fn key(&self) -> &K {
        &self.map.entries[self.idx].key
    }

    pub fn get(&self) -> &V {
        &self.map.entries[self.idx].value
    }

    pub fn get_mut(&mut self) -> &mut V {
        &mut self.map.entries[self.idx].value
    }

    pub fn into_mut(self) -> &'a mut V {
        &mut self.map.entries[self.idx].value
    }

    pub fn insert(&mut self, value: V) -> V {
        std::mem::replace(&mut self.map.entries[self.idx].value, value)
    }
}

pub struct VacantEntry<'a, K, V, S> {
    map: &'a mut OrderMap<K, V, S>,
    key: K,
}

impl<'a, K: Eq + Hash, V, S: BuildHasher> VacantEntry<'a, K, V, S> {
    pub fn key(&self) -> &K {
        &self.key
    }

    pub fn insert(self, value: V) -> &'a mut V {
        self.map.ensure_capacity();
        let hash = self.map.hash_key(&self.key);
        let idx = self.map.entries.len();
        self.map.entries.push(BucketEntry {
            hash,
            key: self.key,
            value,
        });
        let mask = self.map.buckets.len() - 1;
        let mut slot = (hash as usize) & mask;
        while self.map.buckets[slot] != EMPTY {
            slot = (slot + 1) & mask;
        }
        self.map.buckets[slot] = idx;
        &mut self.map.entries[idx].value
    }
}

impl<'a, K: Eq + Hash, V, S: BuildHasher> Entry<'a, K, V, S> {
    pub fn or_insert(self, default: V) -> &'a mut V {
        match self {
            Self::Occupied(e) => e.into_mut(),
            Self::Vacant(e) => e.insert(default),
        }
    }

    pub fn or_insert_with<F: FnOnce() -> V>(self, default: F) -> &'a mut V {
        match self {
            Self::Occupied(e) => e.into_mut(),
            Self::Vacant(e) => e.insert(default()),
        }
    }

    pub fn or_default(self) -> &'a mut V
    where
        V: Default,
    {
        self.or_insert_with(V::default)
    }

    pub fn and_modify<F: FnOnce(&mut V)>(mut self, f: F) -> Self {
        if let Self::Occupied(ref mut e) = self {
            f(e.get_mut());
        }
        self
    }
}

impl<K: fmt::Debug, V: fmt::Debug, S> fmt::Debug for OrderMap<K, V, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl<K: Eq + Hash, V: PartialEq, S: BuildHasher> PartialEq for OrderMap<K, V, S> {
    fn eq(&self, other: &Self) -> bool {
        if self.len() != other.len() {
            return false;
        }
        self.iter()
            .all(|(k, v)| other.get(k).is_some_and(|ov| ov == v))
    }
}

impl<K: Eq + Hash, V: Eq, S: BuildHasher> Eq for OrderMap<K, V, S> {}

impl<K: Eq + Hash, V, Q: Hash + Equivalent<K> + ?Sized, S: BuildHasher> Index<&Q>
    for OrderMap<K, V, S>
{
    type Output = V;
    fn index(&self, key: &Q) -> &Self::Output {
        self.get(key).expect("no entry found for key")
    }
}

impl<K: Eq + Hash, V, Q: Hash + Equivalent<K> + ?Sized, S: BuildHasher> IndexMut<&Q>
    for OrderMap<K, V, S>
{
    fn index_mut(&mut self, key: &Q) -> &mut Self::Output {
        self.get_mut(key).expect("no entry found for key")
    }
}

impl<K: Eq + Hash, V, S: BuildHasher + Default> FromIterator<(K, V)> for OrderMap<K, V, S> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let (low, _) = iter.size_hint();
        let mut map = Self::with_capacity_and_hasher(low, S::default());
        for (k, v) in iter {
            map.insert(k, v);
        }
        map
    }
}

impl<K: Eq + Hash, V, S: BuildHasher> Extend<(K, V)> for OrderMap<K, V, S> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, iter: I) {
        for (k, v) in iter {
            self.insert(k, v);
        }
    }
}

impl<K: Eq + Hash, V, S: BuildHasher + Default, const N: usize> From<[(K, V); N]>
    for OrderMap<K, V, S>
{
    fn from(arr: [(K, V); N]) -> Self {
        arr.into_iter().collect()
    }
}

pub struct IntoValues<K, V> {
    inner: std::vec::IntoIter<BucketEntry<K, V>>,
}

impl<K, V> Iterator for IntoValues<K, V> {
    type Item = V;
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|e| e.value)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

pub struct IntoKeys<K, V> {
    inner: std::vec::IntoIter<BucketEntry<K, V>>,
}

impl<K, V> Iterator for IntoKeys<K, V> {
    type Item = K;
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|e| e.key)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

pub struct Iter<'a, K, V> {
    inner: std::slice::Iter<'a, BucketEntry<K, V>>,
}

impl<'a, K, V> Iterator for Iter<'a, K, V> {
    type Item = (&'a K, &'a V);
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|e| (&e.key, &e.value))
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<K, V> ExactSizeIterator for Iter<'_, K, V> {}

pub struct IterMut<'a, K, V> {
    inner: std::slice::IterMut<'a, BucketEntry<K, V>>,
}

impl<'a, K, V> Iterator for IterMut<'a, K, V> {
    type Item = (&'a K, &'a mut V);
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|e| (&e.key, &mut e.value))
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

pub struct Keys<'a, K, V> {
    inner: std::slice::Iter<'a, BucketEntry<K, V>>,
}

impl<'a, K, V> Iterator for Keys<'a, K, V> {
    type Item = &'a K;
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|e| &e.key)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

pub struct Values<'a, K, V> {
    inner: std::slice::Iter<'a, BucketEntry<K, V>>,
}

impl<'a, K, V> Iterator for Values<'a, K, V> {
    type Item = &'a V;
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|e| &e.value)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

pub struct ValuesMut<'a, K, V> {
    inner: std::slice::IterMut<'a, BucketEntry<K, V>>,
}

impl<'a, K, V> Iterator for ValuesMut<'a, K, V> {
    type Item = &'a mut V;
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|e| &mut e.value)
    }
}

pub struct IntoIter<K, V> {
    inner: std::vec::IntoIter<BucketEntry<K, V>>,
}

impl<K, V> Iterator for IntoIter<K, V> {
    type Item = (K, V);
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|e| (e.key, e.value))
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<'a, K, V, S> IntoIterator for &'a OrderMap<K, V, S> {
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, K, V>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, K, V, S> IntoIterator for &'a mut OrderMap<K, V, S> {
    type Item = (&'a K, &'a mut V);
    type IntoIter = IterMut<'a, K, V>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<K, V, S> IntoIterator for OrderMap<K, V, S> {
    type Item = (K, V);
    type IntoIter = IntoIter<K, V>;
    fn into_iter(self) -> Self::IntoIter {
        IntoIter {
            inner: self.entries.into_iter(),
        }
    }
}

/// Insertion-order-preserving hash set backed by [`OrderMap`].
#[derive(Clone)]
pub struct OrderSet<T, S = RandomState> {
    map: OrderMap<T, (), S>,
}

impl<T> OrderSet<T, RandomState> {
    pub fn new() -> Self {
        Self {
            map: OrderMap::new(),
        }
    }

    pub fn with_capacity(n: usize) -> Self {
        Self {
            map: OrderMap::with_capacity(n),
        }
    }
}

impl<T> Default for OrderSet<T, RandomState> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, S> OrderSet<T, S> {
    pub fn with_hasher(hash_builder: S) -> Self {
        Self {
            map: OrderMap::with_hasher(hash_builder),
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn clear(&mut self) {
        self.map.clear();
    }

    pub fn iter(&self) -> Keys<'_, T, ()> {
        self.map.keys()
    }

    pub fn first(&self) -> Option<&T> {
        self.map.first().map(|(k, _)| k)
    }

    pub fn last(&self) -> Option<&T> {
        self.map.last().map(|(k, _)| k)
    }
}

impl<T: Eq + Hash, S: BuildHasher> OrderSet<T, S> {
    pub fn contains<Q: Hash + Equivalent<T> + ?Sized>(&self, value: &Q) -> bool {
        self.map.contains_key(value)
    }

    pub fn insert(&mut self, value: T) -> bool {
        self.map.insert(value, ()).is_none()
    }

    pub fn shift_remove<Q: Hash + Equivalent<T> + ?Sized>(&mut self, value: &Q) -> bool {
        self.map.shift_remove(value).is_some()
    }

    pub fn swap_remove<Q: Hash + Equivalent<T> + ?Sized>(&mut self, value: &Q) -> bool {
        self.map.swap_remove(value).is_some()
    }
}

impl<T: fmt::Debug, S> fmt::Debug for OrderSet<T, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

impl<T: Eq + Hash, S: BuildHasher> PartialEq for OrderSet<T, S> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().all(|v| other.contains(v))
    }
}

impl<T: Eq + Hash, S: BuildHasher> Eq for OrderSet<T, S> {}

impl<T: Eq + Hash, S: BuildHasher + Default> FromIterator<T> for OrderSet<T, S> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut set = Self {
            map: OrderMap::with_hasher(S::default()),
        };
        for item in iter {
            set.insert(item);
        }
        set
    }
}

impl<T: Eq + Hash, S: BuildHasher> Extend<T> for OrderSet<T, S> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        for item in iter {
            self.insert(item);
        }
    }
}

impl<T: Eq + Hash, S: BuildHasher + Default, const N: usize> From<[T; N]> for OrderSet<T, S> {
    fn from(arr: [T; N]) -> Self {
        arr.into_iter().collect()
    }
}

impl<'a, T, S> IntoIterator for &'a OrderSet<T, S> {
    type Item = &'a T;
    type IntoIter = Keys<'a, T, ()>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

pub struct SetIntoIter<T> {
    inner: IntoIter<T, ()>,
}

impl<T> Iterator for SetIntoIter<T> {
    type Item = T;
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(k, _)| k)
    }
}

impl<T, S> IntoIterator for OrderSet<T, S> {
    type Item = T;
    type IntoIter = SetIntoIter<T>;
    fn into_iter(self) -> Self::IntoIter {
        SetIntoIter {
            inner: self.map.into_iter(),
        }
    }
}

pub type IndexMap<K, V, S = RandomState> = OrderMap<K, V, S>;
pub type IndexSet<T, S = RandomState> = OrderSet<T, S>;

pub mod map {
    pub use super::{Entry, IntoIter, Iter, IterMut, Keys, OccupiedEntry, VacantEntry, Values, ValuesMut};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_insertion_order_and_supports_equivalent_lookup() {
        let mut m = OrderMap::new();
        m.insert("b".to_string(), 2);
        m.insert("a".to_string(), 1);
        m.insert("c".to_string(), 3);
        m.insert("a".to_string(), 10);

        let pairs: Vec<_> = m.iter().map(|(k, v)| (k.as_str(), *v)).collect();
        assert_eq!(pairs, vec![("b", 2), ("a", 10), ("c", 3)]);
        assert_eq!(m.get("a"), Some(&10));
        assert_eq!(m.shift_remove("a"), Some(10));
        let after: Vec<_> = m.keys().map(String::as_str).collect();
        assert_eq!(after, vec!["b", "c"]);

        let mut set = OrderSet::new();
        assert!(set.insert("x"));
        assert!(!set.insert("x"));
        assert!(set.insert("y"));
        assert_eq!(set.iter().copied().collect::<Vec<_>>(), vec!["x", "y"]);
    }
}
