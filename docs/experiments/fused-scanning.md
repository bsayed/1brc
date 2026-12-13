# Is it faster to find the delimiter and hash the name together?

[README](../../README.md) · [Optimization history](../optimization-history.md)

**Decision** — Keep `memchr` and XXH3. The prototype needed a custom
scanning loop, a rolling hash and special handling for the last few bytes.
The benchmark showed no clear benefit.

## Why try it?

An early profile attributed about 57% of runtime to hashing, 22% to
delimiter search, 18% to table updates and 3% to other work. The original
profiling command and machine details weren't recorded. Those figures
motivated the experiment and shouldn't be read as a current profile.

A single pass could avoid rereading the name. On short names, the second
pass may already hit the CPU cache. The experiment also changed the hash,
which can affect table probe lengths independently of the scan.

## Two comparisons on the same input

| Lookup policy | memchr + XXH3 | Fused scanner | Change |
| --- | ---: | ---: | ---: |
| Full hash only | 0.986 s | 0.990 s | +0.4% |
| Hash and name | 1.360 s | 1.489 s | +9.5% |

The two rows came from separate sessions on an Apple M5 Pro before the
Verus refactor. Each cell is the median of five warm runs after one
warm-up, rotating run order. Builds used Rust 1.97.1 in release mode
with `-C target-cpu=native`. All variants matched an independent
name-keyed HashMap implementation on the same 15,882,441,604-byte file
with 8,873 station names. The 4 ms gap in the first row is smaller than
the variation between runs.

## Prototype design

The temporary prototype used 8-byte little-endian words. XOR with a
repeated semicolon byte turns matching bytes into zeros. The following
Rust expressions locate the first match using word-level parallelism
(SWAR).

```rust
let x = word ^ 0x3b3b3b3b3b3b3b3b;
let mask = x.wrapping_sub(0x0101010101010101) & !x & 0x8080808080808080;
```

For a nonzero mask, `mask.trailing_zeros() / 8` gives the first delimiter's
byte index. Starting from `0x9e3779b97f4a7c15`, the prototype mixed each
complete name word with the following operation.

```rust
h = (h ^ word).rotate_left(5).wrapping_mul(0x517cc1b727220a95);
```

It zero-padded the bytes before the delimiter in the final word, mixed
that word, then mixed the total name length. A scalar tail handled fewer
than eight remaining bytes. The same name must hash identically regardless
of the temperature following it.

The prototype was exploratory and isn't shipped. A repeat study should
measure probe lengths as well as wall time and include a control using
the same rolling hash with separate delimiter search. That would help
distinguish the cost of fusion from the choice of hash.
