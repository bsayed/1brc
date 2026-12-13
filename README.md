# One Billion Row Challenge in Rust

[![Rust build and tests](https://github.com/bsayed/1brc/actions/workflows/build.yml/badge.svg)](https://github.com/bsayed/1brc/actions/workflows/build.yml)
[![Verus and P](https://github.com/bsayed/1brc/actions/workflows/verification.yml/badge.svg)](https://github.com/bsayed/1brc/actions/workflows/verification.yml)

**One billion readings in 1.062 seconds** on an 18-core Apple M5 Pro,
using a warm file cache. The program reads station names and temperatures,
then prints each station's minimum, mean and maximum in name order.

This [1BRC](https://github.com/gunnarmorling/1brc) solution uses a simple
map and reduce. Each worker reads a slice of the file and updates its
own table. Rayon then merges those tables.
No worker locks a shared table, and the same `Stats::combine` function
handles both a single reading and a whole chunk's worth of readings.

**Three `unsafe` blocks, all in two functions.** One maps the file.
The other two borrow a station name and parse the temperature. The
custom hash table, chunk boundaries, arithmetic and parallel reduction
all use safe Rust. [Review the three blocks](docs/architecture.md#what-needs-a-safety-review).

## Performance

| Measurement | Result |
| --- | ---: |
| Input | 1,000,000,000 rows · 15.88 GB |
| Distinct stations | 8,873 |
| Median of five warm runs | **1.062 s** |
| Range | 1.027–1.066 s |
| Throughput | 942 million rows/s · 14.96 GB/s |

Measured at [fae8152](https://github.com/bsayed/1brc/commit/fae8152)
with Rust 1.97.1 and native CPU optimizations. The timing includes
startup, merging, sorting and writing the result. It excludes data
generation and compilation. A first read from storage can take longer.

[Reproduce the benchmark](docs/benchmarks.md) · [Compare five revisions](docs/optimization-history.md)

## Quick start

Use a recent stable Rust toolchain with Rust 2024 support on macOS or
Linux. Python 3 is only needed to generate a large input.

```sh
git clone https://github.com/bsayed/1brc.git
cd 1brc
RUSTFLAGS="-C target-cpu=native" cargo build --release --locked
```

Try three rows first. This example runs in a temporary directory and
leaves any existing benchmark file alone.

```sh
bin="$PWD/target/release/onebrc"
(
  cd "$(mktemp -d)" || exit 1
  mkdir data
  printf 'London;12.0\nParis;-3.4\nLondon;15.2\n' > data/measurements.txt
  "$bin"
)
```

```text
{London=12.0/13.6/15.2, Paris=-3.4/-3.4/-3.4}
```

For the full challenge, allow about 16 GB for the input. The generator
**overwrites** `data/measurements.txt`. Skip the first command if you
already have a file. Never regenerate it while the program is running.

```sh
(cd data && python3 create_measurements.py 1_000_000_000)
time ./target/release/onebrc > /dev/null
```

## How it works

```mermaid
flowchart TD
    A[Map the file once] --> B[Align cuts to complete rows]
    B --> C[Local table A]
    B --> D[Local table B]
    C --> E[Merge station statistics]
    D --> E
    E --> F[Sort names and print]
```

Two chunks are shown here. The program creates one per Rayon pool thread.
The parallel computation in [main.rs](src/main.rs) fits in a few lines.

```rust
let all_stations: FastTable = (0..num_chunks)
    .into_par_iter()
    .map(|i| {
        let (start, end) = chunk_bounds(&mmap, num_chunks, i);
        process_chunk(&mmap[start..end])
    })
    .reduce(FastTable::new, |mut acc, table| {
        acc.merge(table);
        acc
    });
```

Three choices keep the inner loop small.

- **Borrow station names.** `memchr` finds the semicolon. The name stays
  in the memory mapping, so each row needs no new string allocation.
- **Store tenths as integers.** A reading of −3.4 becomes −34. Each entry
  holds a minimum, maximum, sum and count. Only the final result needs
  division and decimal formatting.
- **Keep updates local.** Each chunk has 65,536 slots. XXH3 selects a
  starting slot and linear probing handles different hashes that land
  in the same slot.

[Follow one row through the parser and table](docs/architecture.md)

## What has been verified?

[Verus](https://github.com/verus-lang/verus) checks the same integer and
partitioning functions that the release binary calls. [P](https://github.com/p-org/P)
explores a small model of worker schedules and merge orders.

| Check | Local result |
| --- | --- |
| Verus · rounding, bounds, merge laws and chunk coverage | 21 verified |
| P · normal execution and separate-chunk collisions | 1,100 schedules passed |
| P · same-chunk collision | Counterexample reproduced |
| Rust regression tests | 5 passed |

```sh
cargo test --locked
# With Verus, P and the .NET 8 SDK installed
./verification/check.sh
```

The final P case deliberately triggers an assertion. The script checks
that the expected counterexample occurred. See the [verification guide](VERIFICATION.md)
for tool versions, proof assumptions and the limits of the model.

## Input and correctness limits

- Use trusted, complete UTF-8 records of the form `London;-3.4` with LF
  line endings, no header and exactly one decimal place. Temperatures
  range from −99.9 to 99.9. The arithmetic proofs assume at most one
  billion readings. The table targets at most 10,000 distinct stations.
- Keep the mapped file unchanged. The parser reads digits through raw
  pointers. A malformed or truncated value can cause an out-of-bounds
  read. The proofs do not cover those reads.
- Local updates compare full 64-bit hashes without checking name bytes.
  Two different names with the same full hash in one chunk will be
  combined. The merge step cannot undo that mistake.

## Experiments and next steps

A [fused delimiter scanner and hash](docs/experiments/fused-scanning.md)
took 0.990 s against 0.986 s for the library calls in an earlier test.
The extra code bought no clear speedup, so the library calls stayed.

The next experiments are to benchmark a bounds-checked parser, reduce
the cost of checking names on hash matches, and prove that table probing
terminates under the station limit.
