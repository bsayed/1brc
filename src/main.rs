//! # One Billion Row Challenge - Rust Implementation
//!
//! A high-performance solution for processing 1 billion temperature measurements.
//!
//! ## Architecture
//!
//! The solution uses a parallel map-reduce approach:
//! 1. Memory-map the input file for zero-copy access
//! 2. Divide the file into chunks (one per CPU thread)
//! 3. Process each chunk in parallel, building per-thread hash tables
//! 4. Merge all hash tables into a single result
//! 5. Sort and output the results
//!
//! ## Key Optimizations
//!
//! - **Memory mapping**: Avoids copying data from kernel to user space
//! - **xxHash3**: Fast hashing optimized for short strings (~10-15 bytes)
//! - **Hash-only comparison**: Skips string comparison in hot path
//! - **SIMD semicolon search**: Uses NEON on ARM via `memchr`
//! - **Inline temperature parsing**: Avoids function call overhead
//! - **Integer arithmetic**: Temperatures scaled by 10 to avoid floats
//!
//! ## Performance
//!
//! - ~1.5 seconds on Apple M4 Max (10P + 4E cores)
//! - ~10.6 GB/s throughput for 15.9 GB file

mod verified;
use verified::{Stats, chunk_bounds};

use memmap2::{Advice, Mmap};
use rayon::prelude::*;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::sync::Arc;
use xxhash_rust::xxh3::xxh3_64;

/// Statistics for a single weather station.
///
/// All temperature values are stored as integers scaled by 10 to avoid
/// floating-point arithmetic in the hot path. For example, 15.2°C is stored as 152.
///
/// The `name` field is a zero-copy reference into the memory-mapped file,
/// avoiding string allocation for the ~10K unique station names.
#[derive(Clone)]
struct StationStats<'a> {
    /// Station name as a byte slice reference into the mmap
    name: &'a [u8],
    /// Cached hash value for fast lookup (xxHash3)
    hash: u64,
    stats: Stats,
}

/// Hash table size - must be a power of 2 for fast modulo via bitmask.
///
/// With 65,536 slots and ~10,000 unique stations, the load factor is ~15%,
/// resulting in minimal collisions with linear probing.
const TABLE_SIZE: usize = 65_536; // 2^16

/// Bitmask for fast modulo operation: `hash & MASK` is equivalent to `hash % TABLE_SIZE`
const MASK: usize = TABLE_SIZE - 1;

/// A fast, open-addressed hash table optimized for the 1BRC workload.
///
/// ## Design Decisions
///
/// - **Open addressing with linear probing**: Cache-friendly for sequential access
/// - **Hash-only comparison**: In `update()`, we only compare hashes, not names.
///   Distinct station names must have distinct full hashes within a chunk.
/// - Empty slots are represented by `None`.
///
/// Total table size: ~3 MB (65,536 × 48 bytes)
#[derive(Default)]
pub struct FastTable<'a> {
    entries: Vec<Option<StationStats<'a>>>,
}

impl<'a> FastTable<'a> {
    /// Creates a new hash table with `TABLE_SIZE` empty slots.
    pub fn new() -> Self {
        Self {
            entries: vec![None; TABLE_SIZE],
        }
    }

    /// Updates statistics for a station, inserting if not present.
    ///
    /// ## Algorithm
    ///
    /// 1. Compute initial index: `hash & MASK`
    /// 2. If slot is occupied with matching hash: update min/max/sum/count
    /// 3. If slot is occupied with different hash: linear probe to next slot
    /// 4. If slot is empty: insert new entry
    ///
    /// ## Performance Notes
    ///
    /// - `#[inline(always)]` ensures no function call overhead
    /// - Hash-only comparison avoids expensive byte-by-byte name comparison
    /// - Branch prediction works well since most calls hit existing entries
    ///
    /// Two distinct names with the same full hash in a chunk will be
    /// combined irreversibly. See the tcCollision model in verification/p.
    #[inline(always)]
    pub fn update(&mut self, name: &'a [u8], hash: u64, value: i32) {
        let mut idx = (hash as usize) & MASK;

        loop {
            match &mut self.entries[idx] {
                Some(entry) => {
                    // Hash-only comparison for speed (no name comparison)
                    if entry.hash == hash {
                        entry.stats = entry.stats.combine(Stats::single(value));
                        return;
                    }
                    // Hash collision - use linear probing
                    idx = (idx + 1) & MASK;
                }
                None => {
                    // Empty slot - insert new entry
                    self.entries[idx] = Some(StationStats {
                        hash,
                        name,
                        stats: Stats::single(value),
                    });
                    return;
                }
            }
        }
    }

    /// Merges another table into this one.
    ///
    /// Called during the reduce phase to combine per-thread results.
    /// Unlike `update()`, this distinguishes colliding names across tables.
    pub fn merge(&mut self, other: FastTable<'a>) {
        for other_entry in other.entries.into_iter().flatten() {
            self.merge_entry(other_entry);
        }
    }

    /// Merges a single entry into this table.
    ///
    /// Probe past distinct names even if their full hashes match.
    fn merge_entry(&mut self, incoming: StationStats<'a>) {
        let mut idx = (incoming.hash as usize) & MASK;
        loop {
            match &mut self.entries[idx] {
                Some(existing) => {
                    // Full comparison needed during merge phase
                    if existing.hash == incoming.hash && existing.name == incoming.name {
                        existing.stats = existing.stats.combine(incoming.stats);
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

/// Entry point for the 1BRC solution.
///
/// ## Processing Pipeline
///
/// ```text
/// ┌─────────────┐     ┌──────────────┐     ┌─────────────┐
/// │  mmap file  │ --> │  split into  │ --> │  parallel   │
/// │  (15.9 GB)  │     │  N chunks    │     │  process    │
/// └─────────────┘     └──────────────┘     └─────────────┘
///                                                 │
///                                                 v
/// ┌─────────────┐     ┌──────────────┐     ┌─────────────┐
/// │   output    │ <-- │    sort      │ <-- │   reduce/   │
/// │   results   │     │  by name     │     │   merge     │
/// └─────────────┘     └──────────────┘     └─────────────┘
/// ```
fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Memory-map the input file for zero-copy access
    // SAFETY: File must not be modified while mapped
    let file = File::open("data/measurements.txt").expect("Unable to open measurements.txt file");
    let mmap =
        Arc::new(unsafe { Mmap::map(&file).expect("Unable to map the measurements.txt file") });

    // Hint to the kernel that we'll read sequentially
    // This enables read-ahead prefetching, significantly improving I/O performance
    mmap.advise(Advice::Sequential)?;

    // Divide work among available CPU threads
    let num_chunks = rayon::current_num_threads();

    // Parallel map-reduce: each thread processes its chunk independently
    let all_stations: FastTable = (0..num_chunks)
        .into_par_iter()
        .map(|i| {
            let (start, end) = chunk_bounds(&mmap, num_chunks, i);
            process_chunk(&mmap[start..end])
        })
        // Reduce: merge all per-thread tables into one
        .reduce(FastTable::new, |mut acc, table| {
            acc.merge(table);
            acc
        });

    // Extract results and sort alphabetically by station name
    let mut results: Vec<StationStats> = all_stations.entries.into_iter().flatten().collect();
    results.par_sort_unstable_by(|a, b| a.name.cmp(b.name));

    // Output results in the required format: {name=min/avg/max, ...}
    let stdout = io::stdout();
    let mut writer = BufWriter::new(stdout.lock());

    write!(writer, "{{")?;
    let mut first = true;
    for e in &results {
        if !first {
            write!(writer, ", ")?;
        }
        first = false;

        // Convert name bytes to UTF-8 string
        let name = std::str::from_utf8(e.name).map_err(|e| e.to_string())?;

        let avg = e.stats.mean() as f64 / 10.0;

        write!(
            writer,
            "{}={:.1}/{:.1}/{:.1}",
            name,
            e.stats.min as f64 / 10.0,
            avg,
            e.stats.max as f64 / 10.0,
        )?;
    }
    writeln!(writer, "}}")?;
    Ok(())
}

/// Processes a chunk of the input file, building a local hash table.
///
/// This is the hot path - called billions of times across all threads.
/// Every optimization here has measurable impact.
///
/// ## Line Format
///
/// ```text
/// StationName;Temperature\n
/// ```
///
/// Where Temperature is one of:
/// - `X.X` (e.g., "1.2")
/// - `-X.X` (e.g., "-1.2")
/// - `XX.X` (e.g., "12.3")
/// - `-XX.X` (e.g., "-12.3")
///
/// ## Algorithm
///
/// For each line:
/// 1. Find semicolon using SIMD-optimized `memchr` (NEON on ARM)
/// 2. Extract station name as zero-copy slice
/// 3. Compute hash using xxHash3 (optimized for short strings)
/// 4. Parse temperature using unsafe pointer arithmetic
/// 5. Update hash table
///
/// ## Safety
///
/// Uses `unsafe` for performance-critical operations:
/// - `get_unchecked()`: Bounds already validated by `memchr` result
/// - Raw pointer arithmetic: Format is guaranteed by input specification
///
/// ## Performance Breakdown (from profiling)
///
/// - ~57% in xxHash3 hashing
/// - ~22% in memchr semicolon search
/// - ~18% in FastTable::update
/// - ~3% other
#[inline(always)]
fn process_chunk(mut data: &[u8]) -> FastTable<'_> {
    let mut local_table = FastTable::new();

    while !data.is_empty() {
        // Find semicolon using SIMD-optimized search (NEON on ARM)
        // memchr is faster than manual byte-by-byte scanning
        if let Some(semi_idx) = memchr::memchr(b';', data) {
            // Extract station name (zero-copy slice into mmap)
            // SAFETY: semi_idx is valid from memchr result
            let name = unsafe { data.get_unchecked(..semi_idx) };

            // Compute hash using xxHash3
            // xxHash3 is optimized for short strings (our names are ~10-15 bytes)
            // Single function call with no state setup overhead
            let hash = xxh3_64(name);

            // Parse temperature using unsafe pointer arithmetic
            // This avoids bounds checking and is safe because:
            // 1. We know the format: [-]D[D].D\n
            // 2. Temperature is always 3-5 characters
            // SAFETY: Input format is guaranteed by problem specification
            unsafe {
                // Point to first byte after semicolon
                let ptr = data.as_ptr().add(semi_idx + 1);

                // Check for negative sign
                let neg = *ptr == b'-';
                // Skip negative sign if present
                let p = ptr.add(neg as usize);

                let mut val: i32;
                let skip: usize;

                // Determine format by checking position of decimal point
                // If second char is '.', format is X.X (single digit before decimal)
                // Otherwise, format is XX.X (two digits before decimal)
                if *p.add(1) == b'.' {
                    // X.X format (e.g., "1.2" -> 12)
                    // Multiply first digit by 10, add second digit
                    val = (*p - b'0') as i32 * 10 + (*p.add(2) - b'0') as i32;
                    // Skip: semicolon(1) + sign(0/1) + digits(3) + newline(1)
                    skip = semi_idx + 1 + neg as usize + 3 + 1;
                } else {
                    // XX.X format (e.g., "12.3" -> 123)
                    // First digit * 100 + second digit * 10 + third digit
                    val = (*p - b'0') as i32 * 100
                        + (*p.add(1) - b'0') as i32 * 10
                        + (*p.add(3) - b'0') as i32;
                    // Skip: semicolon(1) + sign(0/1) + digits(4) + newline(1)
                    skip = semi_idx + 1 + neg as usize + 4 + 1;
                }

                // Apply negative sign if present
                if neg {
                    val = -val;
                }

                // Update hash table with this reading
                local_table.update(name, hash, val);

                // Advance to next line
                // SAFETY: skip is calculated to point to start of next line
                if skip < data.len() {
                    data = data.get_unchecked(skip..);
                } else {
                    break;
                }
            }
        } else {
            // No more semicolons - end of chunk
            break;
        }
    }
    local_table
}

#[cfg(test)]
mod tests {
    use super::{Stats, chunk_bounds, process_chunk};

    fn rounded_mean(sum: i64, count: u32) -> f64 {
        Stats {
            min: -999,
            max: 999,
            sum,
            count,
        }
        .mean() as f64
            / 10.0
    }

    #[test]
    fn boundaries_partition_complete_rows() {
        for data in [
            b"".as_slice(),
            b"A;1.0\n",
            "É;-3.0\nB;22.5\nA;0.1".as_bytes(),
        ] {
            for n in 1..=data.len() + 3 {
                let mut cursor = 0;
                for i in 0..n {
                    let (a, b) = chunk_bounds(data, n, i);
                    assert_eq!(a, cursor);
                    assert!(a <= b && b <= data.len());
                    assert!(b == data.len() || data[b - 1] == b'\n');
                    cursor = b;
                }
                assert_eq!(cursor, data.len());
            }
        }
    }

    #[test]
    fn merge_combines_local_updates_by_name() {
        let mut table = process_chunk(b"A;-99.9\nB;1.0\nA;0.0\n");
        table.merge(process_chunk(b"A;99.9\n"));
        let a = table
            .entries
            .iter()
            .flatten()
            .find(|e| e.name == b"A")
            .unwrap()
            .stats;
        assert_eq!((a.min, a.max, a.sum, a.count), (-999, 999, 0, 3));
    }

    #[test]
    fn billion_readings_at_the_temperature_limits() {
        for value in [-999, 999] {
            let half = Stats {
                min: value,
                max: value,
                sum: i64::from(value) * 500_000_000,
                count: 500_000_000,
            };
            let all = half.combine(half);
            assert_eq!(all.count, 1_000_000_000);
            assert_eq!(all.mean(), i64::from(value));
        }
    }

    #[test]
    fn ties_round_toward_positive_infinity() {
        assert_eq!(rounded_mean(-21, 2), -1.0);
        assert_eq!(rounded_mean(21, 2), 1.1);
        assert_eq!(format!("{:.1}", rounded_mean(-1, 2)), "0.0");
    }

    #[test]
    fn odd_counts_round_to_nearest_without_negative_zero() {
        assert_eq!(format!("{:.1}", rounded_mean(-1, 3)), "0.0");
        assert_eq!(rounded_mean(-2, 3), -0.1);
        assert_eq!(rounded_mean(1, 3), 0.0);
        assert_eq!(rounded_mean(2, 3), 0.1);
    }
}
