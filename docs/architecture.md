# How one row moves through the program

[README](../README.md) · [Verified properties](../VERIFICATION.md)

Follow `London;15.2` through [main.rs](../src/main.rs). The two functions
worth reading first are `main` and `process_chunk`. Everything a worker
needs to update a station lives in its own table or the shared read-only
file mapping.

## Divide the file without splitting a row

The main thread opens `data/measurements.txt`, maps it with `memmap2`
and requests sequential access advice. Rayon distributes one chunk per
pool thread. Each task computes its own start and end using the same
[boundary function](../src/verified.rs).

For a small example, take a file containing three rows with two cuts
inside the second row. Both cuts advance to the same newline.

```text
Input        A;1.0\nLondon;15.2\nB;2.0\n
Byte range   [0,6)  [6,18)      [18,24)
Raw cuts          8      16
Aligned      [0,18)  [18,18)  [18,24)
```

The first task owns the entire London row. The second has an empty
slice. The third starts at B. Empty chunks are valid, even when there
are more workers than bytes. The last boundary is always the file length.

## The loop inside each chunk

```mermaid
flowchart TD
    A[Find the semicolon with memchr] --> B[Borrow London from the mapping]
    B --> C[Compute the 64-bit XXH3 hash]
    C --> D[Read 15.2 as 152 tenths]
    D --> E[Update the local station table]
    E --> F[Advance to the next row]
```

The loop borrows the name as a byte slice. It never needs to allocate a
String for each reading. The delimiter search and hashing use library
routines, so the program has no architecture-specific SIMD implementation
to maintain. The parser reads an optional minus sign, one or two whole
digits, a decimal point and one fractional digit. It can advance directly
to the next row without a second delimiter search.

## One table per chunk

`FastTable` is a vector of 65,536 optional entries. An occupied entry
holds the borrowed name, full hash and a `Stats` value. At 10,000 names
the table is about 15% full. The low 16 bits select the first slot.

| Slot contents | Local update |
| --- | --- |
| Empty | Insert the name, hash and first measurement |
| Different full hash | Move one slot forward and wrap at the end |
| Same full hash | Combine statistics without comparing names |

Two hashes can share a starting slot and still be distinguished. If two
**full hashes** match, a local update treats the names as identical.
Cross-table merges compare both name and hash. They cannot recover a name
already lost in a local update. The [P model](../verification/p/Reduction.p)
demonstrates both cases with the same pair of synthetic hashes.

## Reduce before dividing

The same `Stats::combine` function handles another sample and a whole
partial aggregate. It takes the lower minimum, higher maximum and adds
sums and counts. That makes the merge independent of chunk sizes.

For example, if one chunk has 12.0 and 15.2 and another has 18.1, the
combined sum is 453 tenths and the count is 3. The mean is 15.1.
Averaging the two chunk means would give the lone reading too much weight.

Only the final output stage converts tenths to floating point. It sorts
station names by their UTF-8 bytes and writes through a buffered stdout
lock. With one billion rows and temperatures bounded by 99.9 in magnitude,
the sum fits in an i64 and the count fits in a u32.

## What needs a safety review

There are three explicit unsafe blocks in the application source. The
scope of a block and the number of unsafe operations differ.

| Site | Why it needs care |
| --- | --- |
| `main` maps the file | Changes or truncation during the run can invalidate reads. |
| `process_chunk` borrows the name | The unchecked slice ends at the index returned by memchr on that same slice. |
| `process_chunk` reads the value and advances | Raw digit reads rely on a complete, well-formed record. The unchecked suffix is taken only when the computed offset is in bounds. |

Unsafe code does not implement scheduling, table probing, aggregation,
rounding or sorting. The parser still trusts its input. A truncated value
can cause an out-of-bounds read before the next offset is checked. Do not
feed the binary arbitrary files or replace a file while it is mapped.
The [proofs](../src/verified.rs) cover integer operations and chunk cuts.
They do not establish the safety of the memory mapping or parser.
