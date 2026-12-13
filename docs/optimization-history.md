# How the implementation evolved

[README](../README.md) · [Benchmark method](benchmarks.md)

The largest measured change came between the two aHash revisions.
The later one changed the table size, lookup policy and hashing call.
This comparison measures those changes together. It cannot attribute
the improvement to a single optimization.

## Warm elapsed time by revision

Shorter bars indicate less time. Each block represents about 50 ms.

```text
1b5693c  █████████████████████████████████  1.635 s
f13d790  █████████████████████              1.071 s
ef65f42  █████████████████████              1.042 s
1271e66  █████████████████████              1.035 s
fae8152  █████████████████████              1.062 s
```

| Revision | Main changes | Five-run range |
| --- | --- | ---: |
| [1b5693c](https://github.com/bsayed/1brc/commit/1b5693c) | aHash, 16,384 slots, full name checks | 1.596–1.659 s |
| [f13d790](https://github.com/bsayed/1brc/commit/f13d790) | 131,072 slots, hash-only updates, sequential advice | 1.019–1.124 s |
| [ef65f42](https://github.com/bsayed/1brc/commit/ef65f42) | XXH3, 65,536 slots, simpler hashing call | 1.031–1.101 s |
| [1271e66](https://github.com/bsayed/1brc/commit/1271e66) | Integer rounding fix included | 1.026–1.057 s |
| [fae8152](https://github.com/bsayed/1brc/commit/fae8152) | Shared verified arithmetic and chunk boundaries | 1.027–1.066 s |

The first implementation, [18bc628](https://github.com/bsayed/1brc/commit/18bc628),
already used memory mapping and local tables. It fixed the chunk count
at two and selected the starting slot from the first bytes of each name.
Its initial pass was stopped before completion. There is no timing for it.

All five completed builds used the same billion-row file. The three
earliest timed versions printed 1,005 means as `-0.0`. Replacing just
those with `0.0` yielded exactly the reference output. The two later
versions matched without changes. The regression suite also tests
negative ties, which need a separate rounding check.

## Why the simpler implementation stayed

The XXH3 version hashes a borrowed slice with one call. The earlier
version built a hasher, wrote the name and extracted the hash. Their
timing ranges overlap. The single call is easier to follow.

The [fused scanning experiment](experiments/fused-scanning.md) also
failed to show a clear speedup. The library search and hash remain
separate. The overlap between the last two revisions' timings likewise
doesn't establish a runtime cost for verification. The proof code is
erased, although the executable arithmetic and chunk functions changed.
