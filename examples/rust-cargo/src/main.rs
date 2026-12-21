// One slow function in a small Cargo project: `unique_count` scans a growing list for every id.
fn unique_count(ids: &[i32]) -> usize {
    let mut seen = Vec::new();
    for id in ids {
        if !seen.contains(id) {
            seen.push(*id);
        }
    }
    seen.len()
}

fn make_ids(count: i32) -> Vec<i32> {
    (0..count).map(|i| (i * 97) % 100_000).collect()
}

fn main() {
    let ids = make_ids(200_000);
    println!("{}", unique_count(&ids));
}
