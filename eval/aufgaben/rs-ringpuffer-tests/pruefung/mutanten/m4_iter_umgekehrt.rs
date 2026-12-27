use std::collections::VecDeque;

/// Ringpuffer fester Kapazitaet. Ist er voll, verdraengt `push` den aeltesten Wert.
pub struct RingBuffer<T> {
    daten: VecDeque<T>,
    kapazitaet: usize,
}

impl<T> RingBuffer<T> {
    /// Legt einen Puffer an. Panic, wenn `kapazitaet` 0 ist.
    pub fn new(kapazitaet: usize) -> Self {
        assert!(kapazitaet > 0, "Kapazitaet muss > 0 sein");
        RingBuffer { daten: VecDeque::with_capacity(kapazitaet), kapazitaet }
    }

    /// Haengt einen Wert an. Ist der Puffer voll, wird der aelteste Wert
    /// entfernt und zurueckgegeben, sonst `None`.
    pub fn push(&mut self, wert: T) -> Option<T> {
        let verdraengt = if self.daten.len() == self.kapazitaet { self.daten.pop_front() } else { None };
        self.daten.push_back(wert);
        verdraengt
    }

    /// Entfernt und liefert den aeltesten Wert.
    pub fn pop(&mut self) -> Option<T> {
        self.daten.pop_front()
    }

    /// Der zuletzt eingefuegte Wert, ohne ihn zu entfernen.
    pub fn neuester(&self) -> Option<&T> {
        self.daten.back()
    }

    pub fn len(&self) -> usize {
        self.daten.len()
    }

    pub fn is_empty(&self) -> bool {
        self.daten.is_empty()
    }

    pub fn is_full(&self) -> bool {
        self.daten.len() == self.kapazitaet
    }

    /// Iteriert vom aeltesten zum neuesten Wert.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.daten.iter().rev()
    }
}
