use std::collections::HashMap;
use std::hash::Hash;

/// Cache mit fester Kapazitaet, der bei Ueberlauf den am laengsten
/// ungenutzten Eintrag verdraengt (Least Recently Used).
pub struct LruCache<K, V> {
    kapazitaet: usize,
    eintraege: HashMap<K, V>,
}

impl<K: Hash + Eq + Clone, V> LruCache<K, V> {
    /// Panic, wenn `kapazitaet` 0 ist.
    pub fn new(kapazitaet: usize) -> Self {
        todo!()
    }

    /// Liefert den Wert und markiert den Eintrag als gerade benutzt.
    pub fn get(&mut self, key: &K) -> Option<&V> {
        todo!()
    }

    /// Liefert den Wert, ohne die Nutzungsreihenfolge zu aendern.
    pub fn peek(&self, key: &K) -> Option<&V> {
        todo!()
    }

    /// Fuegt ein oder ersetzt den Wert (der Eintrag zaehlt dann als gerade
    /// benutzt) und gibt bei Ersetzung den alten Wert zurueck. Wird dadurch die
    /// Kapazitaet ueberschritten, faellt der am laengsten ungenutzte Eintrag raus.
    pub fn put(&mut self, key: K, value: V) -> Option<V> {
        todo!()
    }

    /// Entfernt einen Eintrag und gibt dessen Wert zurueck.
    pub fn remove(&mut self, key: &K) -> Option<V> {
        todo!()
    }

    pub fn len(&self) -> usize {
        todo!()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Alle Schluessel, zuletzt benutzter zuerst.
    pub fn keys_by_recency(&self) -> Vec<K> {
        todo!()
    }
}
