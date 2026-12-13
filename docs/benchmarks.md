# Reproducing the benchmark

[README](../README.md) · [Revision comparison](optimization-history.md)

The headline result is elapsed time for a complete process with the file
already in the OS cache. This measures startup, mapping, processing, merge,
sort, formatting, writing stdout and exit. It excludes compilation and
input generation. CPU time summed across threads can exceed elapsed time.

## Recorded environment

| Setting | Value |
| --- | --- |
| Revision | [fae8152](https://github.com/bsayed/1brc/commit/fae8152) |
| Machine | Apple M5 Pro, 18 cores |
| OS | macOS 27.2.1, arm64 |
| Compiler | Rust 1.97.1, release, native CPU |
| Parallelism | Rayon default pool |
| File | 15,882,441,604 bytes, 1,000,000,000 rows |
| Station names | 8,873 distinct |
| Warm runs in seconds | 1.06285, 1.06194, 1.03438, 1.06645, 1.02675 |

The median was 1.06194 seconds. Divide the input size in decimal GB
by that median to get 14.96 GB/s. Dividing the row count by the same
time gives about 942 million rows/s.

We built five archived revisions with their own Cargo.lock files. Each
had one untimed pass before five timed rounds. The starting revision
rotated each round. The final output for fae8152 matched the saved
reference output byte for byte. The reference used a separate sequential
implementation with a standard HashMap keyed by station names.

## Run on your machine

Use the [quick start](../README.md#quick-start) to build and generate
the file. The Python generator chooses stations and temperatures randomly.
It samples 10,000 names with replacement, so the distinct count and file
length vary. It writes complete batches of 10,000 rows. Keep the same
file when comparing binaries. Do not generate it between runs.

From the project root, this Python 3 snippet times one build with the
same wall clock and regular-file output used in the comparison.

```sh
python3 - <<'PY'
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

size = Path("data/measurements.txt").stat().st_size
times = []
with tempfile.TemporaryDirectory() as directory:
    output = Path(directory) / "result.txt"
    for run in range(6):
        with output.open("wb") as stream:
            start = time.perf_counter()
            subprocess.run(["target/release/onebrc"], stdout=stream, check=True)
            elapsed = time.perf_counter() - start
        if run == 0:
            reference = output.read_bytes()
        else:
            assert output.read_bytes() == reference, "output changed between runs"
            times.append(elapsed)
        print("warm-up" if run == 0 else f"run {run}", f"{elapsed:.5f} s")
median = statistics.median(times)
print(f"Median {median:.3f} s, {size / 1e9 / median:.2f} GB/s")
PY
```

In a separate run of this exact snippet, the warm-up took 2.834 s and
the five measured runs took 1.009, 1.018, 1.009, 1.018 and 1.013 s.
The median was **1.013 s**. The README uses the multi-revision session
so its timing is directly comparable with the historical builds.

The output check above detects differences between runs. It cannot
establish correctness independently. Run the regression tests as well.

## Interpreting a slower first run

Mapping a file does not load all its pages immediately. When pages have
to be read from storage, workers may spend time waiting. The first run
after generating a file may already have cached pages, so treat it as a
warm-up unless you have established the cache state independently.

For a fair comparison, keep the input, compiler, build flags, worker
count and output destination fixed. Record the run times and range
alongside the median. Check for memory pressure or other busy jobs
before attributing a small difference to a code change.
