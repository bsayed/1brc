# Verifying the One Billion Row Challenge

**Goal** — For every valid input and positive worker count, the parallel
implementation should produce the same station statistics as a sequential
implementation keyed by station name.

## Running the checks

```sh
./verification/check.sh
```

Run from the repository root with Cargo, Verus, P and the .NET 8 SDK on
PATH. Tested with Verus 0.2026.11.29.f823b28 and P 3.1.0.0. Cargo pins
the matching vstd release. A normal Cargo build erases the proof code
and does not require the Verus executable.

| Check | Observed result |
| --- | --- |
| Verus on src/verified.rs | 21 verified, 0 errors |
| Rust regression tests | 5 passed |
| tcNormal | 1,000 schedules, no bugs found |
| tcSplit | 100 schedules, no bugs found |
| tcCollision | Expected assertion on the first schedule |

The final P run **should report one bug**. The script checks for the
specific assertion in a fresh trace under `target/p/negative.*/`. It fails
if the assertion disappears or another error occurs. If lookup semantics
change, update the model and this expectation together.

## Where P and Verus fit

```mermaid
flowchart TD
    A[Mapped input] --> B[Verus - align chunks]
    B --> C[P - schedule workers]
    C --> D[Verus - aggregate]
    D --> E[P - vary the merge tree]
    E --> F[Verus - round means]
    F --> G[Compare with sequential result]
```

The release binary imports the integer aggregation, rounding and chunk
boundary functions directly from [src/verified.rs](src/verified.rs).

## P model of parallel reduction

[Reduction.p](verification/p/Reduction.p) assigns contiguous row ranges
to workers. A monitor records row IDs and worker IDs independently of the
station maps. The coordinator chooses pairs of partial tables to merge
and compares the final map against a name-keyed sequential loop.

The ordinary case uses six rows and two to four workers. P varies cuts,
including empty ranges, worker schedules and merge choices. These runs
sample a bounded model with seed 42. They do not exhaust every schedule
or execute Rayon. The model abstracts byte alignment into row cuts.

```mermaid
flowchart TD
    A[Workers A and B] --> AB[Merge AB]
    C[Workers C and D] --> CD[Merge CD]
    AB --> R[Merge ABCD]
    CD --> R
    R --> S[Check against sequential map]
```

Compare the balanced tree above with a left fold such as
`(((A + B) + C) + D)`. Check the logical contents of each station map,
since equivalent tables can place entries in different slots.

| Monitor | Example violation |
| --- | --- |
| Exactly once | A row is missing or processed twice |
| Completion | Output appears before all chunks contribute |
| Equivalence | A station's min, max, sum or count differs |
| Progress | Processing stalls despite fair scheduling |

**Reproduced counterexample** — Give A and B the same synthetic hash.
Put `A;10.0` and `B;20.0` in one chunk. FastTable::update merges the two
stations. Put them in separate chunks and merge_entry compares names,
keeping them separate. This exposes a dependency on chunk placement.
It does not require finding a real xxHash3 collision.

## Verified Rust properties

1. **rounded_tenths** — The verified kernel returns integer tenths. For sum s,
   positive count n and rounded result r, the contract is
   `2*r*n - n <= 2*s < 2*r*n + n` over mathematical integers.
   This makes ties round toward positive infinity. The verified Stats::mean also
   stays within the recorded minimum and maximum. Rust tests cover
   decimal rendering, including positive zero.
2. **Stats** — Every valid aggregate satisfies
   `min * count <= sum <= max * count`. With at most one billion rows
   and readings in [-999, 999] tenths, the absolute sum is at most
   999,000,000,000. Verus checks both sum and count additions for overflow.
3. **Stats::combine** — The logical merge satisfies associativity, commutativity and the empty
   identity for logical aggregates under the combined count bound.
4. **chunk_bounds** — The proof shows aligned boundaries are nondecreasing
   from zero to file length. Adjacent half-open ranges cover every byte
   exactly once. Equal boundaries allow empty chunks.

## Remaining proof work

1. **process_chunk** — Prove each digit access is in bounds, each parsed
   value matches the signed decimal, and each iteration consumes one row.
   Connect those bounds to the actual unsafe reads in the release code.
2. **FastTable** — Prove wraparound stays in range and probing finds an
   entry or empty slot within 65,536 probes when capacity remains.
   Treat full hash equality and initial slot equality separately.

## How the evidence fits together

```mermaid
flowchart TD
    A[Coverage] --> C[Exactly once]
    B[Workers] --> C
    D[Parsing] --> E[Local maps]
    C --> F[Sequential equivalence]
    E --> F
    G[Merging] --> F
    F --> H[Correct rounded means]
```

**Trust boundary** — Assume an immutable mapping, valid row grammar,
at most 10,000 distinct stations and Rayon's execution contract. The
current hash-only update also needs distinct hashes for distinct input
names. Comparing bytes on a hash match removes that assumption.

P checks the modeled executions. Verus proofs apply to the functions
actually verified. The surrounding Rust callers must meet their preconditions,
including the one-billion-row limit and values in [-999, 999] tenths.
A complete proof still needs to connect the model to
the Rust implementation and cover the final sorting and formatting.

[Guide to P](https://p-org.github.io/P/) · [Verus guide](https://verus-lang.github.io/verus/guide/)
