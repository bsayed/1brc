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
    /// Minimum temperature (scaled by 10)
    min: i32,
    /// Maximum temperature (scaled by 10)
    max: i32,
    /// Sum of all temperatures for average calculation (scaled by 10)
    sum: i64,
    /// Number of temperature readings
    count: u32,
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
///   This is safe because:
///   1. xxHash3 has excellent distribution
///   2. With 65K slots and 10K stations, collision probability is negligible
///   3. Each thread has its own table, further reducing collision chance
/// - **`Option<StationStats>`**: Uses discriminant for empty slot detection
///
/// ## Memory Layout
///
/// Each entry is approximately 48 bytes:
/// - `name`: 16 bytes (ptr + len)
/// - `hash`: 8 bytes
/// - `min`/`max`: 4 bytes each
/// - `sum`: 8 bytes
/// - `count`: 4 bytes
/// - `Option` discriminant + padding: ~4 bytes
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
    /// ## Safety
    ///
    /// The hash-only comparison assumes no hash collisions for different names.
    /// This is acceptable because:
    /// - xxHash3 has 64-bit output with excellent distribution
    /// - Only ~10K unique station names exist
    /// - Probability of collision: ~10K² / 2^64 ≈ 0 (negligible)
    #[inline(always)]
    pub fn update(&mut self, name: &'a [u8], hash: u64, value: i32) {
        let mut idx = (hash as usize) & MASK;

        loop {
            match &mut self.entries[idx] {
                Some(entry) => {
                    // Hash-only comparison for speed (no name comparison)
                    // Safe due to xxHash3's excellent collision resistance
                    if entry.hash == hash {
                        entry.min = entry.min.min(value);
                        entry.max = entry.max.max(value);
                        entry.sum += value as i64;
                        entry.count += 1;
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

    /// Merges another table into this one.
    ///
    /// Called during the reduce phase to combine per-thread results.
    /// Unlike `update()`, this uses both hash AND name comparison because
    /// different threads may have assigned different slots to the same station.
    pub fn merge(&mut self, other: FastTable<'a>) {
        for other_entry in other.entries.into_iter().flatten() {
            self.merge_entry(other_entry);
        }
    }

    /// Merges a single entry into this table.
    ///
    /// Uses hash + name comparison to handle the case where the same station
    /// may be at different indices in different tables.
    fn merge_entry(&mut self, incoming: StationStats<'a>) {
        let mut idx = (incoming.hash as usize) & MASK;
        loop {
            match &mut self.entries[idx] {
                Some(existing) => {
                    // Full comparison needed during merge phase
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
    let file_size = mmap.len();

    // Divide work among available CPU threads
    let num_chunks = rayon::current_num_threads();
    let chunk_size = file_size / num_chunks;

    // Parallel map-reduce: each thread processes its chunk independently
    let all_stations: FastTable = (0..num_chunks)
        .into_par_iter()
        .map(|i| {
            let start = i * chunk_size;
            let mut end = if i == num_chunks - 1 {
                file_size
            } else {
                (i + 1) * chunk_size
            };

            // Align chunk boundaries to line endings to avoid splitting lines
            // Thread 0 starts at byte 0 (beginning of file)
            // Other threads find the next newline after their start position
            let current_pos = if i == 0 {
                0
            } else {
                find_next_newline(&mmap, start)
            };

            // Extend end to include the complete last line
            // (Last thread already processes to file end)
            if i != num_chunks - 1 {
                end = find_next_newline(&mmap, end);
            }

            // Process this thread's chunk
            process_chunk(&mmap[current_pos..end])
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

        let avg = rounded_mean(e.sum, e.count);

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

/// Round the mean in tenths, breaking ties toward positive infinity like Java Math.round.
fn rounded_mean(sum: i64, count: u32) -> f64 {
    let count = i64::from(count);
    // Euclidean division rounds down even for negative sums. Adding half
    // the count first rounds to nearest and keeps a rounded zero positive.
    (sum + count / 2).div_euclid(count) as f64 / 10.0
}

/// Finds the position immediately after the next newline character.
///
/// Used to align chunk boundaries to line endings, ensuring each thread
/// processes complete lines only.
///
/// # Arguments
///
/// * `mmap` - The memory-mapped file data
/// * `pos` - Starting position to search from
///
/// # Returns
///
/// Position of the byte immediately after the newline, or `pos` if at end of file.
#[inline(always)]
fn find_next_newline(mmap: &[u8], mut pos: usize) -> usize {
    while pos < mmap.len() && mmap[pos] != b'\n' {
        pos += 1;
    }
    if pos < mmap.len() { pos + 1 } else { pos }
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
    use super::rounded_mean;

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
