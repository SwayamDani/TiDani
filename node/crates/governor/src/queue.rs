//! The queue's data structure, without threads or locks so it can be tested
//! directly. Jobs live in a map by id; lanes (priority tier x class) hold ids
//! in submission order. Cancelling and coalescing touch the map and one lane
//! (a scan of at most `capacity` integers).

use std::collections::{HashMap, VecDeque};

use crate::job::{Class, JobSpec, Key, Priority, Work};

/// After this many consecutive picks from a tier that has a lower tier
/// waiting, the lower tier gets one.
pub(crate) const AGEING: u32 = 8;

pub(crate) struct Entry {
    pub spec: JobSpec,
    pub work: Work,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Pushed {
    Queued,
    /// An equal job was already waiting; its work was replaced.
    Coalesced,
}

pub(crate) struct Queue {
    capacity: usize,
    entries: HashMap<u64, Entry>,
    lanes: [[VecDeque<u64>; Class::COUNT]; Priority::COUNT],
    ident: HashMap<(Class, Key), u64>,
    /// Next class to look at in each tier.
    cursor: [usize; Priority::COUNT],
    streak: u32,
    next_id: u64,
}

impl Queue {
    pub fn new(capacity: usize) -> Queue {
        Queue {
            capacity: capacity.max(1),
            entries: HashMap::new(),
            lanes: Default::default(),
            ident: HashMap::new(),
            cursor: [0; Priority::COUNT],
            streak: 0,
            next_id: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_full(&self) -> bool {
        self.entries.len() >= self.capacity
    }

    /// Add a job. Coalesces with a waiting job of the same class and key: the
    /// newer work replaces the older, the more urgent priority wins, and the
    /// job keeps its place unless the priority rose. Returns the work back
    /// when the queue is full.
    pub fn push(&mut self, spec: JobSpec, work: Work) -> Result<Pushed, Work> {
        let ident = (spec.class, spec.key.clone());
        if let Some(&id) = self.ident.get(&ident) {
            let Some(e) = self.entries.get_mut(&id) else { return Err(work) };
            e.work = work;
            if spec.priority < e.spec.priority {
                let (old, class) = (e.spec.priority, e.spec.class);
                e.spec.priority = spec.priority;
                self.lanes[old.index()][class.index()].retain(|&i| i != id);
                self.lanes[spec.priority.index()][class.index()].push_back(id);
            }
            return Ok(Pushed::Coalesced);
        }
        if self.is_full() {
            return Err(work);
        }
        let id = self.next_id;
        self.next_id += 1;
        self.lanes[spec.priority.index()][spec.class.index()].push_back(id);
        self.ident.insert(ident, id);
        self.entries.insert(id, Entry { spec, work });
        Ok(Pushed::Queued)
    }

    fn remove(&mut self, id: u64) -> Option<Entry> {
        let e = self.entries.remove(&id)?;
        self.ident.remove(&(e.spec.class, e.spec.key.clone()));
        self.lanes[e.spec.priority.index()][e.spec.class.index()].retain(|&i| i != id);
        Some(e)
    }

    /// Remove every waiting job for `key`, whatever its class. Returns how many.
    pub fn cancel(&mut self, key: &Key) -> usize {
        let ids: Vec<u64> = self.entries.iter().filter(|(_, e)| &e.spec.key == key).map(|(&i, _)| i).collect();
        ids.into_iter().filter_map(|i| self.remove(i)).count()
    }

    /// Remove the waiting job with this class and key.
    pub fn cancel_one(&mut self, class: Class, key: &Key) -> bool {
        match self.ident.get(&(class, key.clone())).copied() {
            Some(id) => self.remove(id).is_some(),
            None => false,
        }
    }

    /// Drop everything; returns how many were waiting.
    pub fn clear(&mut self) -> usize {
        let n = self.entries.len();
        self.entries = HashMap::new();
        self.ident.clear();
        for tier in &mut self.lanes {
            for lane in tier {
                lane.clear();
            }
        }
        n
    }

    /// Take the next job. `busy(key)` says whether a job for that key is
    /// running; such jobs are skipped (one file is never worked on twice at
    /// once) and stay queued.
    pub fn pick(&mut self, busy: impl Fn(&Key) -> bool) -> Option<Entry> {
        let nonempty: Vec<usize> =
            (0..Priority::COUNT).filter(|&t| self.lanes[t].iter().any(|l| !l.is_empty())).collect();
        let first = *nonempty.first()?;
        let mut order = nonempty.clone();
        if self.streak >= AGEING && order.len() > 1 {
            order.swap(0, 1);
        }
        for tier in order {
            if let Some(id) = self.pick_in_tier(tier, &busy) {
                let lower_waiting = nonempty.iter().any(|&t| t > tier);
                self.streak = if tier == first && lower_waiting { self.streak + 1 } else { 0 };
                return self.remove(id);
            }
        }
        None
    }

    /// Round robin over the classes of one tier; first job in a lane whose key
    /// is not busy.
    fn pick_in_tier(&mut self, tier: usize, busy: &impl Fn(&Key) -> bool) -> Option<u64> {
        for step in 0..Class::COUNT {
            let class = (self.cursor[tier] + step) % Class::COUNT;
            let found = self.lanes[tier][class]
                .iter()
                .copied()
                .find(|id| self.entries.get(id).is_some_and(|e| !busy(&e.spec.key)));
            if let Some(id) = found {
                self.cursor[tier] = (class + 1) % Class::COUNT;
                return Some(id);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job::Outcome;

    fn work() -> Work {
        Box::new(|_| Outcome::Done)
    }

    fn spec(class: Class, key: &str, p: Priority) -> JobSpec {
        JobSpec::new(class, key).priority(p)
    }

    fn drain(q: &mut Queue) -> Vec<(Class, String)> {
        let mut out = Vec::new();
        while let Some(e) = q.pick(|_| false) {
            out.push((e.spec.class, e.spec.key.0));
        }
        out
    }

    #[test]
    fn fifo_within_a_lane_and_priority_across_tiers() {
        let mut q = Queue::new(10);
        for (k, p) in [("a", Priority::Low), ("b", Priority::Normal), ("c", Priority::High), ("d", Priority::Normal)] {
            assert!(q.push(spec(Class::IndexFile, k, p), work()).is_ok());
        }
        let keys: Vec<String> = drain(&mut q).into_iter().map(|(_, k)| k).collect();
        assert_eq!(keys, ["c", "b", "d", "a"]);
    }

    #[test]
    fn classes_in_one_tier_take_turns() {
        let mut q = Queue::new(100);
        for i in 0..4 {
            assert!(q.push(spec(Class::IndexFile, &format!("f{i}"), Priority::Normal), work()).is_ok());
        }
        assert!(q.push(spec(Class::Compact, "c", Priority::Normal), work()).is_ok());
        assert!(q.push(spec(Class::Reconcile, "r", Priority::Normal), work()).is_ok());
        let order = drain(&mut q);
        // Reconcile, then IndexFile, then Compact, then back to IndexFile: the
        // lone compaction does not wait behind four files.
        let classes: Vec<Class> = order.iter().map(|(c, _)| *c).collect();
        let compact_at = classes.iter().position(|c| *c == Class::Compact);
        assert!(compact_at.is_some_and(|i| i <= 2), "{classes:?}");
        assert_eq!(order.iter().filter(|(c, _)| *c == Class::IndexFile).count(), 4);
    }

    #[test]
    fn low_priority_is_aged_in_not_starved() {
        let mut q = Queue::new(100);
        assert!(q.push(spec(Class::Compact, "low", Priority::Low), work()).is_ok());
        for i in 0..30 {
            assert!(q.push(spec(Class::IndexFile, &format!("n{i}"), Priority::Normal), work()).is_ok());
        }
        let keys: Vec<String> = drain(&mut q).into_iter().map(|(_, k)| k).collect();
        let at = keys.iter().position(|k| k == "low");
        assert_eq!(at, Some(AGEING as usize));
    }

    #[test]
    fn capacity_bounds_and_hands_the_work_back() {
        let mut q = Queue::new(2);
        assert_eq!(q.push(spec(Class::IndexFile, "a", Priority::Normal), work()).ok(), Some(Pushed::Queued));
        assert_eq!(q.push(spec(Class::IndexFile, "b", Priority::Normal), work()).ok(), Some(Pushed::Queued));
        assert!(q.is_full());
        assert!(q.push(spec(Class::IndexFile, "c", Priority::Normal), work()).is_err());
        assert_eq!(q.len(), 2);
        // A duplicate needs no space.
        assert_eq!(q.push(spec(Class::IndexFile, "a", Priority::Normal), work()).ok(), Some(Pushed::Coalesced));
        assert_eq!(q.len(), 2);
    }

    #[test]
    fn coalescing_replaces_work_and_keeps_position_unless_more_urgent() {
        let mut q = Queue::new(10);
        let tagged = |tag: u8| -> Work { Box::new(move |_| if tag == 2 { Outcome::Done } else { Outcome::Cancelled }) };
        assert!(q.push(spec(Class::IndexFile, "a", Priority::Normal), tagged(1)).is_ok());
        assert!(q.push(spec(Class::IndexFile, "b", Priority::Normal), work()).is_ok());
        assert_eq!(q.push(spec(Class::IndexFile, "a", Priority::Normal), tagged(2)).ok(), Some(Pushed::Coalesced));
        let first = q.pick(|_| false);
        assert_eq!(first.as_ref().map(|e| e.spec.key.0.as_str()), Some("a"));
        // The replaced closure is the new one.
        let mut ctx = test_ctx();
        let out = first.map(|e| (e.work)(&mut ctx));
        assert_eq!(out, Some(Outcome::Done));

        // Priority only rises.
        assert!(q.push(spec(Class::Compact, "x", Priority::Low), work()).is_ok());
        assert_eq!(q.push(spec(Class::Compact, "x", Priority::High), work()).ok(), Some(Pushed::Coalesced));
        assert_eq!(q.push(spec(Class::Compact, "x", Priority::Low), work()).ok(), Some(Pushed::Coalesced));
        let e = q.pick(|_| false);
        assert_eq!(e.map(|e| (e.spec.key.0, e.spec.priority)), Some(("x".to_string(), Priority::High)));
    }

    fn test_ctx() -> crate::job::JobContext {
        crate::job::JobContext {
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            clock: std::sync::Arc::new(crate::clock::FakeClock::new()),
            deadline: None,
            timeout: std::time::Duration::ZERO,
            memory_limit: 0,
            reserved: 0,
        }
    }

    #[test]
    fn same_key_different_class_are_different_jobs_but_cancel_takes_both() {
        let mut q = Queue::new(10);
        assert_eq!(q.push(spec(Class::IndexFile, "f", Priority::Normal), work()).ok(), Some(Pushed::Queued));
        assert_eq!(q.push(spec(Class::ReEmbed, "f", Priority::Normal), work()).ok(), Some(Pushed::Queued));
        assert!(q.push(spec(Class::IndexFile, "g", Priority::Normal), work()).is_ok());
        assert_eq!(q.cancel(&Key::new("f")), 2);
        assert_eq!(q.cancel(&Key::new("f")), 0);
        assert_eq!(q.len(), 1);
        assert!(q.cancel_one(Class::IndexFile, &Key::new("g")));
        assert!(!q.cancel_one(Class::IndexFile, &Key::new("g")));
        assert_eq!(q.len(), 0);
        assert!(q.pick(|_| false).is_none());
    }

    #[test]
    fn busy_keys_are_skipped_and_stay_queued() {
        let mut q = Queue::new(10);
        assert!(q.push(spec(Class::IndexFile, "a", Priority::High), work()).is_ok());
        assert!(q.push(spec(Class::Compact, "b", Priority::Low), work()).is_ok());
        let e = q.pick(|k| k.0 == "a");
        assert_eq!(e.map(|e| e.spec.key.0), Some("b".to_string()));
        assert_eq!(q.len(), 1);
        assert!(q.pick(|k| k.0 == "a").is_none());
        assert!(q.pick(|_| false).is_some());
    }

    #[test]
    fn clear_empties_everything() {
        let mut q = Queue::new(10);
        assert!(q.push(spec(Class::IndexFile, "a", Priority::Normal), work()).is_ok());
        assert!(q.push(spec(Class::Compact, "b", Priority::Low), work()).is_ok());
        assert_eq!(q.clear(), 2);
        assert!(q.pick(|_| false).is_none());
    }
}
