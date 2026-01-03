use memmap2::{Advice, Mmap};
use rayon::prelude::*;
use std::fs::File;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, BufWriter, Write};
use std::sync::Arc;

#[derive(Clone)]
struct StationStats<'a> {
    name: &'a [u8],
    hash: u64,
    min: i32,
    max: i32,
    sum: i64,
    count: u32,
}

const TABLE_SIZE: usize = 131_072; // Must be power of 2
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

    pub fn update(&mut self, name: &'a [u8], hash: u64, value: i32) {
        // 1. Initial index calculation
        let mut idx = (hash as usize) & MASK;

        loop {
            match &mut self.entries[idx] {
                // Case A: Found an existing entry
                Some(entry) => {
                    // if entry.hash == hash && entry.name == name {
                    if entry.hash == hash {
                        entry.min = entry.min.min(value);
                        entry.max = entry.max.max(value);
                        entry.sum += value as i64;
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
    let file = File::open("data/measurements.txt").expect("Unable to open measurements.txt file");
    let mmap =
        Arc::new(unsafe { Mmap::map(&file).expect("Unable to map the measurements.txt file") });
    // After mapping, tell the kernel to read ahead aggressively
    mmap.advise(Advice::Sequential)?;
    //mmap.advise(Advice::WillNeed)?;
    let file_size = mmap.len();

    let num_chunks = rayon::current_num_threads();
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
            process_chunk_ahash_no_hash_one(&mmap[current_pos..end])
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

#[allow(dead_code)]
/// Fast hash function for byte slices (up to 8 bytes)
/// using little-endian conversion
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

/// Branchless temperature parser using the 1BRC SWAR trick
/// Handles formats: -X.X, X.X, -XX.X, XX.X (len 3-5)
#[inline(always)]
#[allow(dead_code)]
fn parse_temp(input: &[u8]) -> i32 {
    // Use unsafe for maximum speed - we know input is valid
    unsafe {
        let len = input.len();
        let ptr = input.as_ptr();

        // Check sign
        let neg = *ptr == b'-';
        let neg_mask = neg as i32;
        let start = ptr.add(neg as usize);

        // Read digits based on length accounting for sign
        let alen = len - neg as usize; // adjusted length without sign

        let value = match alen {
            3 => {
                // X.X
                let d0 = (*start - b'0') as i32;
                let d1 = (*start.add(2) - b'0') as i32;
                d0 * 10 + d1
            }
            4 => {
                // XX.X
                let d0 = (*start - b'0') as i32;
                let d1 = (*start.add(1) - b'0') as i32;
                let d2 = (*start.add(3) - b'0') as i32;
                d0 * 100 + d1 * 10 + d2
            }
            _ => 0, // shouldn't happen
        };

        // Branchless negate: (value ^ -neg_mask) + neg_mask
        (value ^ -neg_mask) + neg_mask
    }
}

fn find_next_newline(mmap: &[u8], mut pos: usize) -> usize {
    while pos < mmap.len() && mmap[pos] != b'\n' {
        pos += 1;
    }
    // Return the position right after the newline
    if pos < mmap.len() { pos + 1 } else { pos }
}

#[inline(always)]
#[allow(dead_code)]
fn find_semicolon_swar(data: &[u8]) -> Option<usize> {
    const SEMICOLON: u64 = 0x3B3B3B3B3B3B3B3B; // ';' broadcast
    const LO: u64 = 0x0101010101010101;
    const HI: u64 = 0x8080808080808080;

    let mut pos = 0;

    // Process 8 bytes at a time
    while pos + 8 <= data.len() {
        let chunk = u64::from_le_bytes(data[pos..pos + 8].try_into().unwrap());
        let xored = chunk ^ SEMICOLON; // Zeros where ';' exists

        let mask = (xored.wrapping_sub(LO)) & !xored & HI;
        if mask != 0 {
            // Found! Return exact position
            return Some(pos + (mask.trailing_zeros() / 8) as usize);
        }
        pos += 8;
    }

    // Handle remaining bytes (<8)
    (pos..data.len()).find(|&i| data[i] == b';')
}

#[allow(dead_code)]
fn process_chunk(data: &[u8]) -> FastTable<'_> {
    let mut local_table = FastTable::new();
    let hasher = ahash::RandomState::with_seeds(1, 2, 3, 4);

    let mut pos = 0;
    let len = data.len();
    let base = data.as_ptr();

    while pos < len {
        // Find semicolon
        let semi_idx = match find_semicolon_swar(&data[pos..]) {
            Some(idx) => pos + idx,
            None => break,
        };
        // let semi_idx = match memchr::memchr(b';', &data[pos..]) {
        //     Some(idx) => pos + idx,
        //     None => break,
        // };

        let name = &data[pos..semi_idx];
        let hash = hasher.hash_one(name);

        // Parse temperature inline - format: [-]D[D].D\n
        let (val, next_pos) = unsafe {
            let p = base.add(semi_idx + 1);

            // Check for negative
            let neg = *p == b'-';
            let start = p.add(neg as usize);

            // Check if second char is '.' to determine format
            let (value, temp_len) = if *start.add(1) == b'.' {
                // X.X format (3 chars)
                let d0 = (*start - b'0') as i32;
                let d1 = (*start.add(2) - b'0') as i32;
                (d0 * 10 + d1, 3)
            } else {
                // XX.X format (4 chars)
                let d0 = (*start - b'0') as i32;
                let d1 = (*start.add(1) - b'0') as i32;
                let d2 = (*start.add(3) - b'0') as i32;
                (d0 * 100 + d1 * 10 + d2, 4)
            };

            let neg_mask = neg as i32;
            let final_val = (value ^ -neg_mask) + neg_mask;

            // +1 for semicolon, +temp_len, +neg sign, +1 for newline
            (final_val, semi_idx + 1 + neg as usize + temp_len + 1)
        };

        local_table.update(name, hash, val);
        pos = next_pos;
    }
    local_table
}

#[inline(always)]
#[allow(dead_code)]
fn process_chunk_ahash_no_hash_one(mut data: &[u8]) -> FastTable<'_> {
    let mut local_table = FastTable::new();
    let build_hasher = ahash::RandomState::with_seeds(1, 2, 3, 4);

    while !data.is_empty() {
        // Use the memchr crate - it's highly optimized for Apple Silicon NEON
        if let Some(semi_idx) = memchr::memchr(b';', data) {
            let name = unsafe { data.get_unchecked(..semi_idx) };
            // Build hasher and hash manually - avoids hash_one overhead
            let mut hasher = build_hasher.build_hasher();
            hasher.write(name);
            let hash = hasher.finish();

            unsafe {
                // Skip semicolon
                let ptr = data.as_ptr().add(semi_idx + 1);

                // Optimized temperature parsing
                let neg = *ptr == b'-';
                let p = ptr.add(neg as usize);

                let mut val: i32;
                let skip: usize;

                // SWAR-lite check for the dot position
                if *p.add(1) == b'.' {
                    // X.X format
                    val = (*p - b'0') as i32 * 10 + (*p.add(2) - b'0') as i32;
                    skip = semi_idx + 1 + neg as usize + 3 + 1; // +1 for \n
                } else {
                    // XX.X format
                    val = (*p - b'0') as i32 * 100
                        + (*p.add(1) - b'0') as i32 * 10
                        + (*p.add(3) - b'0') as i32;
                    skip = semi_idx + 1 + neg as usize + 4 + 1;
                }

                if neg {
                    val = -val;
                }

                local_table.update(name, hash, val);

                // Advanced pointer slicing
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
