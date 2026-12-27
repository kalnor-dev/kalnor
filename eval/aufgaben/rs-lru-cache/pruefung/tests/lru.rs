use lru::LruCache;

#[test]
fn grundlagen() {
    let mut c = LruCache::new(2);
    assert!(c.is_empty());
    assert_eq!(c.put("a", 1), None);
    assert_eq!(c.put("b", 2), None);
    assert_eq!(c.len(), 2);
    assert_eq!(c.get(&"a"), Some(&1));
    assert_eq!(c.get(&"x"), None);
}

#[test]
fn verdraengt_laengst_unbenutzten() {
    let mut c = LruCache::new(2);
    c.put(1, "a");
    c.put(2, "b");
    c.put(3, "c");
    assert_eq!(c.len(), 2);
    assert_eq!(c.peek(&1), None);
    assert_eq!(c.peek(&2), Some(&"b"));
    assert_eq!(c.peek(&3), Some(&"c"));
}

#[test]
fn get_aktualisiert_reihenfolge() {
    let mut c = LruCache::new(2);
    c.put(1, "a");
    c.put(2, "b");
    c.get(&1);
    c.put(3, "c");
    assert_eq!(c.peek(&2), None);
    assert_eq!(c.peek(&1), Some(&"a"));
}

#[test]
fn peek_aendert_nichts() {
    let mut c = LruCache::new(2);
    c.put(1, "a");
    c.put(2, "b");
    assert_eq!(c.peek(&1), Some(&"a"));
    c.put(3, "c");
    assert_eq!(c.peek(&1), None);
}

#[test]
fn put_ersetzt_und_zaehlt_als_nutzung() {
    let mut c = LruCache::new(2);
    c.put(1, "a");
    c.put(2, "b");
    assert_eq!(c.put(1, "neu"), Some("a"));
    assert_eq!(c.len(), 2);
    c.put(3, "c");
    assert_eq!(c.peek(&2), None);
    assert_eq!(c.peek(&1), Some(&"neu"));
}

#[test]
fn reihenfolge_und_remove() {
    let mut c = LruCache::new(3);
    c.put('a', 1);
    c.put('b', 2);
    c.put('c', 3);
    c.get(&'a');
    assert_eq!(c.keys_by_recency(), vec!['a', 'c', 'b']);
    assert_eq!(c.remove(&'c'), Some(3));
    assert_eq!(c.remove(&'c'), None);
    assert_eq!(c.keys_by_recency(), vec!['a', 'b']);
    assert_eq!(c.len(), 2);
}

#[test]
fn kapazitaet_eins() {
    let mut c = LruCache::new(1);
    c.put(1, 1);
    c.put(2, 2);
    assert_eq!(c.len(), 1);
    assert_eq!(c.peek(&2), Some(&2));
}

#[test]
#[should_panic]
fn kapazitaet_null() {
    let _ = LruCache::<u8, u8>::new(0);
}
