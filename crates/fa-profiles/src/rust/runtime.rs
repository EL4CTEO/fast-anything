//! Fast Anything's timer runtime for a Rust profile build. Generated: it lives only in a private
//! build and is never part of the project. `COUNT` is appended by the profiler.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Per function: calls, own ns, total ns, direct child calls, all nested calls.
const FIELDS: usize = 5;

struct Frame {
    id: usize,
    start: Instant,
    children: u64,
    nested: u64,
}

struct Local {
    /// One writer (this thread); the dump reads it from the main thread.
    stats: Arc<Vec<AtomicU64>>,
    active: Vec<u32>,
    stack: Vec<Frame>,
}

static THREADS: Mutex<Vec<Arc<Vec<AtomicU64>>>> = Mutex::new(Vec::new());

fn table() -> Arc<Vec<AtomicU64>> {
    Arc::new((0..COUNT * FIELDS).map(|_| AtomicU64::new(0)).collect())
}

thread_local! {
    static LOCAL: RefCell<Local> = {
        let stats = table();
        if let Ok(mut all) = THREADS.lock() {
            all.push(stats.clone());
        }
        RefCell::new(Local { stats, active: vec![0; COUNT], stack: Vec::with_capacity(64) })
    };
}

fn add(stats: &[AtomicU64], id: usize, field: usize, by: u64) {
    let cell = &stats[id * FIELDS + field];
    cell.store(cell.load(Relaxed).wrapping_add(by), Relaxed);
}

/// Ends the timing of one call when it goes out of scope.
pub struct Guard(PhantomData<*const ()>);

#[inline]
pub fn enter(id: u32) -> Guard {
    let id = id as usize;
    let _ = LOCAL.try_with(|l| {
        if let Ok(mut l) = l.try_borrow_mut() {
            if id < COUNT {
                l.active[id] += 1;
                if let Some(parent) = l.stack.last().map(|f| f.id) {
                    add(&l.stats, parent, 3, 1);
                }
                l.stack.push(Frame { id, start: Instant::now(), children: 0, nested: 0 });
            }
        }
    });
    Guard(PhantomData)
}

impl Drop for Guard {
    #[inline]
    fn drop(&mut self) {
        let _ = LOCAL.try_with(|l| {
            let Ok(mut l) = l.try_borrow_mut() else { return };
            let Some(frame) = l.stack.pop() else { return };
            let elapsed = frame.start.elapsed().as_nanos() as u64;
            let l = &mut *l;
            add(&l.stats, frame.id, 0, 1);
            add(&l.stats, frame.id, 1, elapsed.saturating_sub(frame.children));
            l.active[frame.id] = l.active[frame.id].saturating_sub(1);
            // A recursive call is already inside the total of its outermost call.
            if l.active[frame.id] == 0 {
                add(&l.stats, frame.id, 2, elapsed);
            }
            add(&l.stats, frame.id, 4, frame.nested);
            if let Some(parent) = l.stack.last_mut() {
                parent.children += elapsed;
                parent.nested += frame.nested + 1;
            }
        });
    }
}

/// Writes the profile when `main` returns.
pub struct Main(Instant);

pub fn main() -> Main {
    Main(Instant::now())
}

/// What one timed call costs: nanoseconds inside its own interval, and outside it.
fn timer_cost() -> (f64, f64) {
    const N: u32 = 200_000;
    std::thread::spawn(|| {
        if COUNT == 0 {
            return (0.0, 0.0);
        }
        let stats = table();
        let local = Local { stats: stats.clone(), active: vec![0; COUNT], stack: Vec::with_capacity(8) };
        // A private table: the calibration must not show up in the profile.
        let _ = LOCAL.try_with(|l| *l.borrow_mut() = local);
        let start = Instant::now();
        for _ in 0..N {
            std::hint::black_box(enter(0));
        }
        let pair = start.elapsed().as_nanos() as f64 / N as f64;
        let inside = stats[1].load(Relaxed) as f64 / N as f64;
        (inside.min(pair), (pair - inside).max(0.0))
    })
    .join()
    .unwrap_or((0.0, 0.0))
}

impl Drop for Main {
    fn drop(&mut self) {
        let wall = self.0.elapsed().as_secs_f64();
        let Some(out) = std::env::var_os("FAST_ANYTHING_PROF_OUT") else { return };
        let mut total = vec![0u64; COUNT * FIELDS];
        if let Ok(all) = THREADS.lock() {
            for stats in all.iter() {
                for (sum, cell) in total.iter_mut().zip(stats.iter()) {
                    *sum += cell.load(Relaxed);
                }
            }
        }
        let (inside, outside) = timer_cost();
        let mut text = format!("{{\"wall\":{wall},\"inside_ns\":{inside},\"outside_ns\":{outside},\"stats\":{{");
        let mut first = true;
        for (id, s) in total.chunks(FIELDS).enumerate() {
            if s[0] == 0 {
                continue;
            }
            if !first {
                text.push(',');
            }
            first = false;
            text.push_str(&format!("\"{id}\":[{},{},{},{},{}]", s[0], s[1], s[2], s[3], s[4]));
        }
        text.push_str("}}");
        let _ = std::fs::write(out, text);
    }
}
