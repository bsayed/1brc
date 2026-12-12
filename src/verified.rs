//! Executable kernels shared by Cargo and the standalone Verus checker.
use vstd::prelude::*;

verus! {

/// All values are in tenths. Adding 999 per reading makes Rust's
/// truncating division equivalent to floor, including for negative sums.
pub fn rounded_tenths(sum: i64, count: u32) -> (r: i64)
    requires
        1 <= count <= 1_000_000_000,
        -999 * count <= sum <= 999 * count,
    ensures
        2 * r * count - count <= 2 * sum < 2 * r * count + count,
        -999 <= r <= 999,
{
    let n = count as i64;
    let shifted = sum + 999 * n + n / 2;
    let q = shifted / n;
    proof {
        vstd::arithmetic::div_mod::lemma_fundamental_div_mod(shifted as int, n as int);
        vstd::arithmetic::div_mod::lemma_mod_bound(shifted as int, n as int);
        assert(q * n == n * q) by (nonlinear_arith);
        assert(2 * (q - 999) * count == 2 * ((q - 999) * count)) by (nonlinear_arith);
        assert(0 <= q <= 1998) by (nonlinear_arith)
            requires 0 < n, 0 <= shifted < 1999 * n,
                q * n <= shifted < q * n + n;
        assert((q - 999) * n == q * n - 999 * n) by (nonlinear_arith);
    }
    q - 999
}

#[derive(Clone, Copy)]
pub struct Stats {
    pub min: i32,
    pub max: i32,
    pub sum: i64,
    pub count: u32,
}

pub open spec fn valid(s: Stats) -> bool {
    &&& 1 <= s.count <= 1_000_000_000
    &&& -999 <= s.min <= s.max <= 999
    &&& s.min * s.count <= s.sum <= s.max * s.count
}

pub proof fn sum_bounds(s: Stats)
    requires valid(s),
    ensures -999 * s.count <= s.sum <= 999 * s.count,
{
    vstd::arithmetic::mul::lemma_mul_inequality(-999, s.min as int, s.count as int);
    vstd::arithmetic::mul::lemma_mul_inequality(s.max as int, 999, s.count as int);
}

// Mathematical aggregates use unbounded integers. None represents no readings.
#[allow(dead_code)]
pub type Aggregate = (int, int, int, int);

pub open spec fn model(s: Stats) -> Option<Aggregate> {
    Some((s.min as int, s.max as int, s.sum as int, s.count as int))
}

pub open spec fn merge(a: Option<Aggregate>, b: Option<Aggregate>) -> Option<Aggregate> {
    match (a, b) {
        (None, _) => b,
        (_, None) => a,
        (Some(x), Some(y)) => Some((
            if x.0 < y.0 { x.0 } else { y.0 },
            if x.1 > y.1 { x.1 } else { y.1 },
            x.2 + y.2, x.3 + y.3,
        )),
    }
}

proof fn merge_laws(a: Option<Aggregate>, b: Option<Aggregate>, c: Option<Aggregate>)
    ensures
        merge(a, None) == a, merge(None, a) == a,
        merge(a, b) == merge(b, a),
        merge(merge(a, b), c) == merge(a, merge(b, c)),
{
}

impl Stats {
    pub fn mean(self) -> (r: i64)
        requires valid(self),
        ensures
            self.min <= r <= self.max,
            2 * r * self.count - self.count <= 2 * self.sum < 2 * r * self.count + self.count,
    {
        proof { sum_bounds(self); }
        let r = rounded_tenths(self.sum, self.count);
        proof {
            assert(self.min <= r <= self.max) by (nonlinear_arith)
                requires
                    self.count > 0,
                    self.min * self.count <= self.sum <= self.max * self.count,
                    2 * r * self.count - self.count <= 2 * self.sum < 2 * r * self.count + self.count;
        }
        r
    }

    #[inline(always)]
    pub fn single(value: i32) -> (s: Self)
        requires -999 <= value <= 999,
        ensures valid(s), model(s) == Some((value as int, value as int, value as int, 1int)),
    {
        Self { min: value, max: value, sum: value as i64, count: 1 }
    }

    #[inline(always)]
    pub fn combine(self, other: Self) -> (s: Self)
        requires valid(self), valid(other), self.count + other.count <= 1_000_000_000,
        ensures valid(s), model(s) == merge(model(self), model(other)),
    {
        proof {
            sum_bounds(self);
            sum_bounds(other);
        }
        let lo = if self.min < other.min { self.min } else { other.min };
        let hi = if self.max > other.max { self.max } else { other.max };
        proof {
            widen(self, lo as int, hi as int);
            widen(other, lo as int, hi as int);
            assert(lo * (self.count + other.count) == lo * self.count + lo * other.count)
                by (nonlinear_arith);
            assert(hi * (self.count + other.count) == hi * self.count + hi * other.count)
                by (nonlinear_arith);
        }
        Self { min: lo, max: hi, sum: self.sum + other.sum, count: self.count + other.count }
    }
}

proof fn widen(s: Stats, lo: int, hi: int)
    requires valid(s), lo <= s.min, s.max <= hi,
    ensures lo * s.count <= s.sum <= hi * s.count,
{
    vstd::arithmetic::mul::lemma_mul_inequality(lo, s.min as int, s.count as int);
    vstd::arithmetic::mul::lemma_mul_inequality(s.max as int, hi, s.count as int);
}

// A cut is the first position after a newline at or beyond the raw
// offset, or EOF. The first chunk starts at zero without scanning.
pub open spec fn aligned(data: Seq<u8>, pos: int, end: int) -> bool {
    &&& pos <= end <= data.len()
    &&& end < data.len() ==> pos < end && data[end - 1] == 10
    &&& forall|j: int| pos <= j < end - 1 ==> data[j] != 10
}

pub open spec fn cut(data: Seq<u8>, n: int, i: int, end: int) -> bool {
    if i == 0 { end == 0 }
    else if i == n { end == data.len() }
    else { aligned(data, i * (data.len() as int / n), end) }
}

pub fn boundary(data: &[u8], n: usize, i: usize) -> (end: usize)
    requires n > 0, i <= n,
    ensures cut(data@, n as int, i as int, end as int), end <= data.len(),
{
    if i == 0 { return 0; }
    if i == n { return data.len(); }
    let width = data.len() / n;
    proof {
        vstd::arithmetic::div_mod::lemma_fundamental_div_mod(data.len() as int, n as int);
        vstd::arithmetic::div_mod::lemma_mod_bound(data.len() as int, n as int);
        vstd::arithmetic::mul::lemma_mul_inequality(i as int, n as int, width as int);
    }
    let start = i * width;
    let mut pos = start;
    while pos < data.len() && data[pos] != 10
        invariant
            start <= pos <= data.len(),
            forall|j: int| start <= j < pos ==> data@[j] != 10,
        decreases data.len() - pos,
    {
        pos += 1;
    }
    if pos < data.len() { pos + 1 } else { pos }
}

// Includes i == j, so two workers computing a shared boundary must agree.
pub proof fn ordered(data: Seq<u8>, n: int, i: int, j: int, a: int, b: int)
    requires n > 0, 0 <= i <= j <= n, cut(data, n, i, a), cut(data, n, j, b),
    ensures 0 <= a <= b <= data.len(),
{
    if 0 < i && j < n {
        let width = data.len() as int / n;
        vstd::arithmetic::mul::lemma_mul_inequality(i, j, width);
        if b < a {
            assert(data[b - 1] != 10);
        }
    } else {
        if 0 < i < n {
            vstd::arithmetic::mul::lemma_mul_inequality(0, i, data.len() as int / n);
        }
        if 0 < j < n {
            vstd::arithmetic::mul::lemma_mul_inequality(0, j, data.len() as int / n);
        }
    }
}

pub fn chunk_bounds(data: &[u8], n: usize, i: usize) -> (bounds: (usize, usize))
    requires 0 < n, i < n,
    ensures
        bounds.0 <= bounds.1 <= data.len(),
        cut(data@, n as int, i as int, bounds.0 as int),
        cut(data@, n as int, i + 1, bounds.1 as int),
{
    let a = boundary(data, n, i);
    let b = boundary(data, n, i + 1);
    proof { ordered(data@, n as int, i as int, i + 1, a as int, b as int); }
    (a, b)
}

spec fn owns(cuts: Seq<int>, i: int, byte: int) -> bool {
    0 <= i < cuts.len() - 1 && cuts[i] <= byte < cuts[i + 1]
}

// Find the first chunk whose right endpoint passes this byte.
proof fn covered(cuts: Seq<int>, i: int, byte: int)
    requires 0 <= i < cuts.len() - 1, cuts[i] <= byte < cuts.last(),
    ensures exists|k: int| owns(cuts, k, byte),
    decreases cuts.len() - i,
{
    if byte < cuts[i + 1] {
        assert(owns(cuts, i, byte));
    } else {
        covered(cuts, i + 1, byte);
    }
}

proof fn exactly_once(data: Seq<u8>, cuts: Seq<int>, n: int, byte: int)
    requires
        n > 0, cuts.len() == n + 1, 0 <= byte < data.len(),
        forall|i: int| 0 <= i <= n ==> cut(data, n, i, #[trigger] cuts[i]),
    ensures
        exists|k: int| owns(cuts, k, byte),
        forall|i: int, j: int| owns(cuts, i, byte) && owns(cuts, j, byte) ==> i == j,
{
    assert(cuts[0] == 0);
    assert(cuts[n] == data.len());
    covered(cuts, 0, byte);
    assert forall|i: int, j: int| owns(cuts, i, byte) && owns(cuts, j, byte) implies i == j by {
        if i < j { ordered(data, n, i + 1, j, cuts[i + 1], cuts[j]); }
        if j < i { ordered(data, n, j + 1, i, cuts[j + 1], cuts[i]); }
    }
}

}
