use memmap2::{Advice, Mmap};
use rayon::prelude::*;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::sync::Arc;
use xxhash_rust::xxh3::xxh3_64;

#[derive(Clone)]
struct StationStats<'a> {
    name: &'a [u8],
    hash: u64,
    min: i32,
    max: i32,
    sum: i64,
    count: u32,
}

const TABLE_SIZE: usize = 65_536; // 2^16 - optimal for ~10K stations
const MASK: usize = TABLE_SIZE - 1;

/// Open-addressed hash table with linear probing
/// Optimized for the 1BRC workload with hash-only comparison
#[derive(Default)]
pub struct FastTable<'a> {
    entries: Vec<Option<StationStats<'a>>>,
}

impl<'a> FastTable<'a> {
    pub fn new() -> Self {
        Self {
            entries: vec![None; TABLE_SIZE],
        }
    }

    #[inline(always)]
    pub fn update(&mut self, name: &'a [u8], hash: u64, value: i32) {
        let mut idx = (hash as usize) & MASK;

        loop {
            match &mut self.entries[idx] {
                Some(entry) => {
                    // Hash-only comparison for speed (no name comparison)
                    if entry.hash == hash {
                        entry.min = entry.min.min(value);
                        entry.max = entry.max.max(value);
                        entry.sum += value as i64;
                        entry.count += 1;
                        return;
                    }
                    // Collision - linear probing
                    idx = (idx + 1) & MASK;
                }
                None => {
                    self.entries[idx] = Some(StationStats {
                        hash,
                        name,
                        min: value,
                        max: value,
                        sum: value as i64,
                        count: 1,
                    });
                    return;
                }
            }
        }
    }

    pub fn merge(&mut self, other: FastTable<'a>) {
        for other_entry in other.entries.into_iter().flatten() {
            self.merge_entry(other_entry);
        }
    }

    fn merge_entry(&mut self, incoming: StationStats<'a>) {
        let mut idx = (incoming.hash as usize) & MASK;
        loop {
            match &mut self.entries[idx] {
                Some(existing) => {
                    if existing.hash == incoming.hash && existing.name == incoming.name {
                        existing.min = existing.min.min(incoming.min);
                        existing.max = existing.max.max(incoming.max);
                        existing.sum += incoming.sum;
                        existing.count += incoming.count;
                        return;
                    }
                    idx = (idx + 1) & MASK;
                }
                None => {
                    self.entries[idx] = Some(incoming);
                    return;
                }
            }
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let file = File::open("data/measurements.txt").expect("Unable to open measurements.txt file");
    let mmap =
        Arc::new(unsafe { Mmap::map(&file).expect("Unable to map the measurements.txt file") });

    // Sequential read hint for kernel read-ahead optimization
    mmap.advise(Advice::Sequential)?;
    let file_size = mmap.len();

    let num_chunks = rayon::current_num_threads();
    let chunk_size = file_size / num_chunks;

    // Process chunks in parallel
    let all_stations: FastTable = (0..num_chunks)
        .into_par_iter()
        .map(|i| {
            let start = i * chunk_size;
            let mut end = if i == num_chunks - 1 {
                file_size
            } else {
                (i + 1) * chunk_size
            };

            // Align chunk boundaries to line endings
            let current_pos = if i == 0 {
                0
            } else {
                find_next_newline(&mmap, start)
            };

            if i != num_chunks - 1 {
                end = find_next_newline(&mmap, end);
            }

            process_chunk(&mmap[current_pos..end])
        })
        .reduce(FastTable::new, |mut acc, table| {
            acc.merge(table);
            acc
        });

    // Sort results by station name and output
    let mut results: Vec<StationStats> = all_stations.entries.into_iter().flatten().collect();
    results.par_sort_unstable_by(|a, b| a.name.cmp(b.name));

    let stdout = io::stdout();
    let mut writer = BufWriter::new(stdout.lock());

    write!(writer, "{{")?;
    let mut first = true;
    for e in &results {
        if !first {
            write!(writer, ", ")?;
        }
        first = false;

        let name = std::str::from_utf8(e.name).map_err(|e| e.to_string())?;
        let avg = (e.sum as f64 / e.count as f64).round() / 10.0;

        write!(
            writer,
            "{}={:.1}/{:.1}/{:.1}",
            name,
            e.min as f64 / 10.0,
            avg,
            e.max as f64 / 10.0,
        )?;
    }
    writeln!(writer, "}}")?;
    Ok(())
}

#[inline(always)]
fn find_next_newline(mmap: &[u8], mut pos: usize) -> usize {
    while pos < mmap.len() && mmap[pos] != b'\n' {
        pos += 1;
    }
    if pos < mmap.len() {
        pos + 1
    } else {
        pos
    }
}

#[inline(always)]
fn process_chunk(mut data: &[u8]) -> FastTable<'_> {
    let mut local_table = FastTable::new();

    while !data.is_empty() {
        // Find semicolon using SIMD-optimized memchr
        if let Some(semi_idx) = memchr::memchr(b';', data) {
            let name = unsafe { data.get_unchecked(..semi_idx) };

            // xxHash3 - fast hash with minimal setup overhead
            let hash = xxh3_64(name);

            unsafe {
                let ptr = data.as_ptr().add(semi_idx + 1);
                let neg = *ptr == b'-';
                let p = ptr.add(neg as usize);

                let mut val: i32;
                let skip: usize;

                // Parse temperature: X.X or XX.X format
                if *p.add(1) == b'.' {
                    // X.X format (3 chars)
                    val = (*p - b'0') as i32 * 10 + (*p.add(2) - b'0') as i32;
                    skip = semi_idx + 1 + neg as usize + 3 + 1;
                } else {
                    // XX.X format (4 chars)
                    val = (*p - b'0') as i32 * 100
                        + (*p.add(1) - b'0') as i32 * 10
                        + (*p.add(3) - b'0') as i32;
                    skip = semi_idx + 1 + neg as usize + 4 + 1;
                }

                if neg {
                    val = -val;
                }

                local_table.update(name, hash, val);

                if skip < data.len() {
                    data = data.get_unchecked(skip..);
                } else {
                    break;
                }
            }
        } else {
            break;
        }
    }
    local_table
}
