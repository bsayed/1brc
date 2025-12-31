use memchr::memchr;
use memmap2::Mmap;
use rayon::prelude::*;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::sync::Arc;

#[derive(Clone)]
struct StationStats<'a> {
    name: &'a [u8],
    hash: u64,
    min: i64,
    max: i64,
    sum: i64,
    count: u64,
}

const TABLE_SIZE: usize = 16384; // Must be power of 2
const MASK: usize = TABLE_SIZE - 1;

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

    pub fn update(&mut self, name: &'a [u8], hash: u64, value: i64) {
        // 1. Initial index calculation
        let mut idx = (hash as usize) & MASK;

        loop {
            match &mut self.entries[idx] {
                // Case A: Found an existing entry
                Some(entry) => {
                    if entry.hash == hash && entry.name == name {
                        entry.min = entry.min.min(value);
                        entry.max = entry.max.max(value);
                        entry.sum += value;
                        entry.count += 1;
                        return;
                    }
                    // Collision! Move to the next slot (Linear Probing)
                    idx = (idx + 1) & MASK;
                }
                // Case B: Found an empty slot
                None => {
                    self.entries[idx] = Some(StationStats {
                        hash,
                        name,
                        min: value,
                        max: value,
                        sum: value,
                        count: 1,
                    });
                    return;
                }
            }
        }
    }

    pub fn merge(&mut self, other: FastTable<'a>) {
        for other_entry in other.entries.into_iter().flatten() {
            // We use the same update logic to merge
            // This handles finding the right slot in the current table
            self.merge_entry(other_entry);
        }
    }

    fn merge_entry(&mut self, incoming: StationStats<'a>) {
        let mut idx = (incoming.hash as usize) & MASK;
        loop {
            match &mut self.entries[idx] {
                Some(existing) => {
                    if existing.hash == incoming.hash && existing.name == incoming.name {
                        // Combine the stats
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
    let file = File::open("data/measurements-10000-unique-keys.txt")
        .expect("Unable to open measurements.txt file");
    let mmap =
        Arc::new(unsafe { Mmap::map(&file).expect("Unable to map the measurements.txt file") });
    let file_size = mmap.len();

    // let num_chunks = rayon::current_num_threads();
    let num_chunks = 2;
    let chunk_size = file_size / num_chunks;

    let all_stations: FastTable = (0..num_chunks)
        .into_par_iter()
        .map(|i| {
            let start = i * chunk_size;
            let mut end = if i == num_chunks - 1 {
                file_size
            } else {
                (i + 1) * chunk_size
            };

            // 1. Align the START: Skip the first partial line
            // (Thread 0 doesn't skip)
            let current_pos = if i == 0 {
                0
            } else {
                find_next_newline(&mmap, start)
            };

            // 2. Align the END: Capture the last partial line
            // (The last thread already goes to file_size)
            if i != num_chunks - 1 {
                end = find_next_newline(&mmap, end);
            }

            // 3. Process the actual assigned chunk
            process_chunk(&mmap[current_pos..end])
        })
        .reduce(FastTable::new, |mut acc, table| {
            acc.merge(table);
            acc
        });

    let mut results = all_stations
        .entries
        .into_iter()
        .flatten()
        .collect::<Vec<StationStats>>();
    results.sort_unstable_by(|a, b| a.name.cmp(b.name));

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
            "{}={:.1}/{:.1}/{:.1}", // Use / for avg as per typical 1BRC rules
            name,
            e.min as f64 / 10.0,
            avg,
            e.max as f64 / 10.0,
        )?;
    }
    writeln!(writer, "}}")?;
    Ok(())
}

fn fast_hash(input: &[u8]) -> u64 {
    let len = input.len();
    if len >= 8 {
        u64::from_le_bytes(input[0..8].try_into().unwrap())
    } else {
        let mut buf = [0u8; 8];
        unsafe {
            std::ptr::copy_nonoverlapping(input.as_ptr(), buf.as_mut_ptr(), len);
        }
        u64::from_le_bytes(buf)
    }
}

fn parse_temp(input: &[u8]) -> i64 {
    let mut idx = 0;
    let mut negative = false;

    if input.first() == Some(&b'-') {
        negative = true;
        idx += 1;
    }

    let mut value = 0i64;
    while idx < input.len() && input[idx] != b'.' {
        value = value * 10 + (input[idx] - b'0') as i64;
        idx += 1;
    }
    // skip the dot
    idx += 1;
    // add the digit after the dot
    if idx < input.len() {
        value = value * 10 + (input[idx] - b'0') as i64;
    }
    if negative { -value } else { value }
}

fn find_next_newline(mmap: &[u8], mut pos: usize) -> usize {
    while pos < mmap.len() && mmap[pos] != b'\n' {
        pos += 1;
    }
    // Return the position right after the newline
    if pos < mmap.len() { pos + 1 } else { pos }
}

fn process_chunk(mut data: &[u8]) -> FastTable<'_> {
    let mut local_table = FastTable::new();

    while !data.is_empty() {
        // Find semicolon using SIMD-accelerated memchr
        if let Some(semi) = memchr(b';', data) {
            let station = &data[..semi];

            // Find newline
            if let Some(nl) = memchr(b'\n', &data[semi..]) {
                let val_bytes = &data[semi + 1..semi + nl];
                let val = parse_temp(val_bytes);

                // Hash and Update
                let h = fast_hash(station);
                local_table.update(station, h, val);

                // Move pointer forward
                data = &data[semi + nl + 1..];
            } else {
                break;
            }
        } else {
            break;
        }
    }
    local_table
}
