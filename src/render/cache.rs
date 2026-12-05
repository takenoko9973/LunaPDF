use std::collections::HashMap;
use std::hash::Hash;

#[derive(Debug)]
struct Entry<K, V> {
    key: K,
    value: V,
    weight: usize,
    older: Option<usize>,
    newer: Option<usize>,
}

/// 重み付き値を1つ挿入したときの変更内容を表す。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct InsertOutcome<K, V> {
    /// 新しい値がキャッシュに保持されたかどうか。
    pub(crate) inserted: bool,
    /// キーがすでに存在していた場合に、挿入によって置き換えられた値。
    pub(crate) replaced: Option<(K, V)>,
    /// バイト予算を満たすために古い順から追い出された値。
    pub(crate) evicted: Vec<(K, V)>,
}

/// エントリのバイト重みの合計で制約されるLRUキャッシュ。
///
/// [`Self::get`]の成功時にキーへアクセス時刻を付ける。挿入とアクセスの順序は決定的で、
/// 内部順序の先頭が最古のエントリとなり、バイト予算のために追い出されたエントリもその順で返す。
pub(crate) struct WeightedLruCache<K, V>
where
    K: Clone + Eq + Hash,
{
    budget: usize,
    current_bytes: usize,
    indices: HashMap<K, usize>,
    entries: Vec<Option<Entry<K, V>>>,
    free_indices: Vec<usize>,
    oldest: Option<usize>,
    newest: Option<usize>,
}

impl<K, V> WeightedLruCache<K, V>
where
    K: Clone + Eq + Hash,
{
    /// 指定された最大バイト数で空のキャッシュを作成する。
    pub(crate) fn new(budget: usize) -> Self {
        Self {
            budget,
            current_bytes: 0,
            indices: HashMap::new(),
            entries: Vec::new(),
            free_indices: Vec::new(),
            oldest: None,
            newest: None,
        }
    }

    // 予算と件数は診断パネル専用なので、リリース版ではアクセサも生成しない。
    /// このキャッシュが保持できる最大バイト数を返す。
    #[cfg(debug_assertions)]
    pub(crate) fn budget(&self) -> usize {
        self.budget
    }

    /// 保持中の全エントリの重みの合計を返す。
    // 追い出し後の不変条件をリリーステストでも検証するため、この値はテスト時に残す。
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    /// 保持中のエントリ数を返す。
    #[cfg(debug_assertions)]
    pub(crate) fn len(&self) -> usize {
        self.indices.len()
    }

    /// キャッシュに保持中のエントリがないかどうかを返す。
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    /// バイト重み付きで値を挿入し、置換と追い出しを報告する。
    ///
    /// 予算全体より重いエントリは、同じキーの以前の値を削除した後に拒否される（`inserted == false`）。
    /// これにより置換も他の挿入と同じように扱われ、キャッシュの不変条件を決して満たせない
    /// エントリを保持しない。
    pub(crate) fn insert(&mut self, key: K, value: V, weight: usize) -> InsertOutcome<K, V> {
        let replaced = self
            .remove_entry(&key)
            .map(|(old_key, entry)| (old_key, entry.value));
        let mut outcome = InsertOutcome {
            inserted: false,
            replaced,
            evicted: Vec::new(),
        };

        if weight > self.budget {
            return outcome;
        }

        while self.current_bytes > self.budget - weight {
            let index = self.oldest.expect("positive byte count requires an entry");
            let entry = self.take_entry(index);
            self.indices.remove(&entry.key);
            outcome.evicted.push((entry.key, entry.value));
        }

        let index = self.free_indices.pop().unwrap_or(self.entries.len());
        self.indices.insert(key.clone(), index);
        let entry = Some(Entry {
            key,
            value,
            weight,
            older: None,
            newer: None,
        });
        if index == self.entries.len() {
            self.entries.push(entry);
        } else {
            self.entries[index] = entry;
        }
        self.append_newest(index);
        self.current_bytes += weight;
        outcome.inserted = true;
        outcome
    }

    /// 保持中の値を返し、そのキーを最も最近使われたものとして記録する。
    pub(crate) fn get(&mut self, key: &K) -> Option<&V> {
        let index = *self.indices.get(key)?;
        self.promote(index);
        Some(&self.entry(index).value)
    }

    /// 保持中のキーを最も最近使われたものとして記録し、存在するかを返す。
    pub(crate) fn touch(&mut self, key: &K) -> bool {
        let Some(&index) = self.indices.get(key) else {
            return false;
        };
        self.promote(index);
        true
    }

    /// 保持中のキーを削除し、その値とバイト重みを返す。
    pub(crate) fn remove(&mut self, key: &K) -> Option<(V, usize)> {
        self.remove_entry(key)
            .map(|(_, entry)| (entry.value, entry.weight))
    }

    fn remove_entry(&mut self, key: &K) -> Option<(K, Entry<K, V>)> {
        let (key, index) = self.indices.remove_entry(key)?;
        Some((key, self.take_entry(index)))
    }

    fn take_entry(&mut self, index: usize) -> Entry<K, V> {
        self.unlink(index);
        let entry = self.entries[index].take().expect("occupied cache slot");
        self.current_bytes -= entry.weight;
        self.free_indices.push(index);
        entry
    }

    fn entry(&self, index: usize) -> &Entry<K, V> {
        self.entries[index].as_ref().expect("occupied cache slot")
    }

    fn entry_mut(&mut self, index: usize) -> &mut Entry<K, V> {
        self.entries[index].as_mut().expect("occupied cache slot")
    }

    fn promote(&mut self, index: usize) {
        if self.newest != Some(index) {
            self.unlink(index);
            self.append_newest(index);
        }
    }

    fn unlink(&mut self, index: usize) {
        let entry = self.entry(index);
        let (older, newer) = (entry.older, entry.newer);
        if let Some(older) = older {
            self.entry_mut(older).newer = newer;
        } else {
            self.oldest = newer;
        }
        if let Some(newer) = newer {
            self.entry_mut(newer).older = older;
        } else {
            self.newest = older;
        }
    }

    fn append_newest(&mut self, index: usize) {
        let older = self.newest;
        let entry = self.entry_mut(index);
        entry.older = older;
        entry.newer = None;
        if let Some(older) = older {
            self.entry_mut(older).newer = Some(index);
        } else {
            self.oldest = Some(index);
        }
        self.newest = Some(index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removing_middle_and_newest_preserves_eviction_order_after_slot_reuse() {
        let mut cache = WeightedLruCache::new(4);
        for key in 1..=4 {
            cache.insert(key, key, 1);
        }
        assert_eq!(cache.remove(&2), Some((2, 1)));
        assert_eq!(cache.remove(&4), Some((4, 1)));
        assert_eq!(cache.get(&2), None);
        assert!(cache.touch(&1));
        assert!(cache.touch(&1));
        cache.insert(5, 5, 1);
        cache.insert(6, 6, 1);

        assert_eq!(cache.insert(7, 7, 3).evicted, [(3, 3), (1, 1), (5, 5)]);
        assert_eq!(cache.remove(&6), Some((6, 1)));
        assert_eq!(cache.remove(&7), Some((7, 3)));
        assert!(cache.is_empty());
        cache.insert(8, 8, 4);
        assert_eq!(cache.get(&8), Some(&8));
    }

    #[test]
    fn oversized_replacement_removes_only_the_previous_value() {
        let mut cache = WeightedLruCache::new(3);
        cache.insert("a", 1, 1);
        cache.insert("b", 2, 2);

        let outcome = cache.insert("a", 3, 4);

        assert!(!outcome.inserted);
        assert_eq!(outcome.replaced, Some(("a", 1)));
        assert!(outcome.evicted.is_empty());
        assert_eq!(cache.get(&"a"), None);
        assert_eq!(cache.get(&"b"), Some(&2));
        assert_eq!(cache.current_bytes(), 2);
    }

    #[test]
    fn insertion_evicts_oldest_entries_to_stay_under_byte_budget() {
        let mut cache = WeightedLruCache::new(10);
        assert!(cache.insert("a", "A", 6).inserted);
        assert!(cache.insert("b", "B", 4).inserted);

        let outcome = cache.insert("c", "C", 5);

        assert_eq!(outcome.evicted, vec![("a", "A")]);
        assert_eq!(cache.current_bytes(), 9);
        assert_eq!(cache.get(&"b"), Some(&"B"));
        assert_eq!(cache.get(&"c"), Some(&"C"));
    }

    #[test]
    fn access_updates_lru_order() {
        let mut cache = WeightedLruCache::new(10);
        cache.insert("a", "A", 4);
        cache.insert("b", "B", 4);
        assert_eq!(cache.get(&"a"), Some(&"A"));

        let outcome = cache.insert("c", "C", 4);

        assert_eq!(outcome.evicted, vec![("b", "B")]);
        assert!(cache.get(&"a").is_some());
        assert!(cache.get(&"c").is_some());
    }

    #[test]
    fn replacement_subtracts_old_weight_before_admitting_new_value() {
        let mut cache = WeightedLruCache::new(10);
        cache.insert("a", "old", 8);

        let outcome = cache.insert("a", "new", 3);

        assert_eq!(outcome.replaced, Some(("a", "old")));
        assert!(outcome.evicted.is_empty());
        assert_eq!(cache.current_bytes(), 3);
        assert_eq!(cache.get(&"a"), Some(&"new"));
    }

    #[test]
    fn oversized_entry_is_reported_and_not_retained() {
        let mut cache = WeightedLruCache::new(4);
        let outcome = cache.insert("a", "A", 5);

        assert!(!outcome.inserted);
        assert!(outcome.replaced.is_none());
        assert!(outcome.evicted.is_empty());
        assert!(cache.is_empty());
        assert_eq!(cache.current_bytes(), 0);
    }

    #[test]
    fn byte_count_overflow_is_treated_as_budget_excess() {
        let mut cache = WeightedLruCache::new(usize::MAX);
        cache.insert("old", "O", usize::MAX);

        let outcome = cache.insert("new", "N", 1);

        assert_eq!(outcome.evicted, vec![("old", "O")]);
        assert_eq!(cache.current_bytes(), 1);
        assert_eq!(cache.get(&"new"), Some(&"N"));
    }
}
