//! Pick a bounded set for testing the sensitivity of the recording.
//! Every case already passed the ordinary original-versus-candidate check.
use fa_core::capture::{Case, CaseOrigin};
use serde::Serialize;

const LIMIT: usize = 40;
const POSITIONS: usize = 4;
const BUDGET: usize = 2 * 1024 * 1024;
// Two successful integer extrema per argument, plus the smallest and largest
// affordable successes for each real source. A protected call may use its
// fair share of the wire budget. Even twelve distinct ones use at most 30%.
const RESERVABLE: usize = BUDGET / LIMIT;

struct Entry<T> {
    bytes: usize,
    origin: CaseOrigin,
    raised: bool,
    coordinates: [Option<i128>; POSITIONS],
    item: T,
}

#[derive(Default, Debug, Serialize)]
pub struct Composition {
    pub recorded: usize,
    pub test: usize,
    pub edge: usize,
    pub fuzz: usize,
    pub raised: usize,
}

pub struct Witnesses<T> {
    entries: Vec<Entry<T>>,
    bytes: usize,
}

impl<T> Witnesses<T> {
    pub fn new() -> Self {
        Self { entries: Vec::new(), bytes: 0 }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = (CaseOrigin, &T)> {
        self.entries.iter().map(|e| (e.origin, &e.item))
    }

    pub fn composition(&self) -> Composition {
        let mut totals = Composition::default();
        for entry in &self.entries {
            match entry.origin {
                CaseOrigin::Recorded => totals.recorded += 1,
                CaseOrigin::Test => totals.test += 1,
                CaseOrigin::Edge => totals.edge += 1,
                CaseOrigin::Fuzz => totals.fuzz += 1,
            }
            totals.raised += usize::from(entry.raised);
        }
        totals
    }

    pub fn insert(&mut self, case: &Case, raised: bool, bytes: usize, item: T) {
        // If every case is oversized, try just the smallest one.
        if bytes > BUDGET && self.entries.first().is_some_and(|e| e.bytes <= bytes) {
            return;
        }
        let coordinates = std::array::from_fn(|i| {
            let v = case.args.get(i)?;
            v.as_i64().map(i128::from).or_else(|| v.as_u64().map(i128::from))
        });
        let at = self.entries.partition_point(|e| e.bytes <= bytes);
        self.entries.insert(at, Entry { bytes, origin: case.origin, raised, coordinates, item });
        self.bytes = self.bytes.saturating_add(bytes);
        if self.len() <= LIMIT && self.bytes <= BUDGET {
            return;
        }

        // Entries are sorted by cost. Ties keep the cheapest representative
        // and then the first encountered. No case payloads enter the report.
        let mut protect = [false; LIMIT + 1];
        let reservable = |e: &Entry<T>| !e.raised && e.bytes <= RESERVABLE;
        for origin in [CaseOrigin::Recorded, CaseOrigin::Test] {
            if let Some(i) = self.entries.iter().position(|e| reservable(e) && e.origin == origin) {
                protect[i] = true;
            }
            // A structured call has no integer coordinates. Picking only the
            // cheapest calls can leave, for example, forty singleton lists and
            // no input that ever enters a loop. Preserve cost order for replay.
            if let Some((i, _)) = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| reservable(e) && e.origin == origin)
                .min_by_key(|(_, e)| std::cmp::Reverse(e.bytes))
            {
                protect[i] = true;
            }
        }
        for j in 0..POSITIONS {
            let eligible = self.entries.iter().enumerate().filter_map(|(i, e)| {
                if !reservable(e) {
                    return None;
                }
                Some((i, e.coordinates[j]?))
            });
            if let Some((i, _)) = eligible.clone().min_by_key(|&(_, value)| value) {
                protect[i] = true;
            }
            // Invert the ordering instead of negating a possibly large value.
            if let Some((i, _)) = eligible.min_by_key(|&(_, value)| std::cmp::Reverse(value)) {
                protect[i] = true;
            }
        }
        for i in (0..self.len()).rev() {
            if self.len() <= LIMIT && (self.bytes <= BUDGET || self.len() == 1) {
                break;
            }
            if !protect[i] {
                self.bytes -= self.entries.remove(i).bytes;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn protecting_structured_calls_does_not_evict_a_large_integer_boundary() {
        let mut pool = Witnesses::new();
        let mut edge = Case { origin: CaseOrigin::Edge, ..Case::default() };
        for value in 1..=LIMIT {
            edge.args = vec![json!(value)];
            pool.insert(&edge, false, 100, "small");
        }
        edge.args = vec![json!(4096)];
        pool.insert(&edge, false, 48_000, "large");
        assert!(pool.iter().any(|(_, &item)| item == "large"));
        assert_eq!(pool.len(), LIMIT);
        assert!(pool.bytes <= BUDGET);
    }

    #[test]
    fn structured_calls_keep_a_nontrivial_example_from_each_real_source() {
        let mut pool = Witnesses::new();
        for origin in [CaseOrigin::Recorded, CaseOrigin::Test] {
            let mut case = Case { args: vec![json!({"mass": [1, 2, 3]})], origin, ..Case::default() };
            pool.insert(&case, false, 16_614, "full");
            case.args = vec![json!({"mass": [1]})];
            for _ in 0..LIMIT {
                pool.insert(&case, false, 450, "constant");
            }
            pool.insert(&case, true, 18_000, "raised");
            pool.insert(&case, false, RESERVABLE + 1, "too large");
        }
        for origin in [CaseOrigin::Recorded, CaseOrigin::Test] {
            for name in ["full", "constant"] {
                assert!(pool.iter().any(|(source, &item)| source == origin && item == name), "{origin:?} {name}");
            }
        }
        assert_eq!(pool.len(), LIMIT);
        assert!(pool.bytes <= BUDGET);
        assert_eq!(pool.composition().raised, 0);
    }

    #[test]
    fn large_successful_boundaries_survive_a_flood_of_short_errors() {
        let mut pool = Witnesses::new();
        let record = Case { args: vec![json!(4096), json!(42)], ..Default::default() };
        pool.insert(&record, false, 149, "real");
        let project = Case { origin: CaseOrigin::Test, args: vec![json!(110), json!(97)], ..Default::default() };
        pool.insert(&project, false, 130, "test");
        let mut edge = Case { origin: CaseOrigin::Edge, ..Default::default() };
        for i in 1..=85 {
            edge.args = vec![json!(i), json!(0)];
            pool.insert(&edge, false, 100, "small");
        }
        edge.args = vec![json!(4096), json!(0)];
        pool.insert(&edge, false, 101, "high");
        for i in 0..100 {
            edge.args = vec![json!(9999), json!(-i)];
            pool.insert(&edge, true, 80, "invalid");
        }
        assert_eq!(pool.len(), LIMIT);
        for needed in ["test", "small", "high", "real"] {
            assert!(pool.iter().any(|(_, &item)| item == needed));
        }
        assert!(pool.entries.windows(2).all(|p| p[0].bytes <= p[1].bytes));
        let mix = pool.composition();
        assert_eq!(mix.recorded + mix.test + mix.edge + mix.fuzz, LIMIT);
        assert!(mix.raised < LIMIT);
    }

    #[test]
    fn respects_wire_budget_and_keeps_only_the_smallest_oversized_fallback() {
        let mut pool = Witnesses::new();
        let case = Case::default();
        pool.insert(&case, false, BUDGET + 100, 1);
        pool.insert(&case, false, BUDGET + 50, 2);
        assert_eq!(pool.len(), 1);
        assert_eq!(pool.entries[0].item, 2);
        for n in 0..100 {
            pool.insert(&case, false, BUDGET / 5, n);
        }
        assert_eq!(pool.len(), 5);
        assert!(pool.bytes <= BUDGET);
        for _ in 0..100 {
            pool.insert(&case, false, 1, 0);
        }
        assert_eq!(pool.len(), LIMIT);
        assert_eq!(pool.bytes, LIMIT);
    }

    #[test]
    fn preserves_full_width_integer_extremes_on_both_sides_of_zero() {
        let mut pool = Witnesses::new();
        for i in 0..70 {
            let case = Case { args: vec![json!("x"), json!(i)], origin: CaseOrigin::Fuzz, ..Default::default() };
            pool.insert(&case, false, 30, 0);
        }
        for (x, id) in [(json!(u64::MAX), 1), (json!(i64::MIN), 2)] {
            let case = Case { args: vec![json!("x"), x], origin: CaseOrigin::Fuzz, ..Default::default() };
            pool.insert(&case, false, 60, id);
        }
        for id in [1, 2] {
            assert!(pool.iter().any(|(_, &item)| item == id));
        }
    }
}
