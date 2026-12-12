// Integers stand for station names, hashes and measurements in tenths.
type Row = (station: int, hash: int, value: int);
type Stats = (lo: int, hi: int, total: int, count: int);
type Table = map[int, Stats];
type Job = (owner: machine, id: int, rows: seq[Row], first: int, limit: int);
event ePartial: (id: int, table: Table);
event eBegin: (rows: int, workers: int);
event eVisit: int;
event eAccepted: int;
event eFinish;

fun singleton(v: int): Stats {
    return (lo = v, hi = v, total = v, count = 1);
}

fun combine(a: Stats, b: Stats): Stats {
    if (b.lo < a.lo) { a.lo = b.lo; }
    if (b.hi > a.hi) { a.hi = b.hi; }
    a.total = a.total + b.total;
    a.count = a.count + b.count;
    return a;
}

machine Worker {
    start state Run {
        entry (job: Job) {
            var i: int;
            var row: Row;
            var station: int;
            var names: map[int, int];
            var result: Table;
            i = job.first;
            while (i < job.limit) {
                announce eVisit, i;
                row = job.rows[i];
                // Like update(), retain the first name for each full hash.
                if (!(row.hash in names)) { names[row.hash] = row.station; }
                station = names[row.hash];
                if (station in result) {
                    result[station] = combine(result[station], singleton(row.value));
                } else {
                    result[station] = singleton(row.value);
                }
                i = i + 1;
            }
            send job.owner, ePartial, (id = job.id, table = result);
            raise halt;
        }
    }
}

enum Scenario { Ordinary, Together, Apart }

machine Coordinator {
    var workers: int;
    var pool: seq[Table];
    var expected: Table;

    // Independent sequential oracle, keyed by name alone.
    fun reference(rows: seq[Row]) {
        var r: Row;
        var s: Stats;
        foreach (r in rows) {
            if (r.station in expected) {
                s = expected[r.station];
                if (r.value < s.lo) { s.lo = r.value; }
                if (r.value > s.hi) { s.hi = r.value; }
                s.total = s.total + r.value;
                s.count = s.count + 1;
            } else {
                s = (lo = r.value, hi = r.value, total = r.value, count = 1);
            }
            expected[r.station] = s;
        }
    }

    fun take(): Table {
        var index: int;
        var t: Table;
        index = choose(sizeof(pool));
        t = pool[index];
        pool -= index;
        return t;
    }

    start state Dispatch {
        entry (scenario: Scenario) {
            var rows: seq[Row];
            var i: int;
            var first: int;
            var limit: int;
            rows += (0, (station = 0, hash = 42, value = 100));
            if (scenario != Ordinary) {
                rows += (1, (station = 1, hash = 42, value = 200));
                workers = 4;
            } else {
                rows += (1, (station = 1, hash = 43, value = 200));
                rows += (2, (station = 0, hash = 42, value = -999));
                rows += (3, (station = 2, hash = 44, value = 0));
                rows += (4, (station = 1, hash = 43, value = -500));
                rows += (5, (station = 0, hash = 42, value = 999));
                workers = 2 + choose(3);
            }
            reference(rows);
            announce eBegin, (rows = sizeof(rows), workers = workers);
            while (i < workers) {
                // Abstract aligned byte cuts as nondecreasing row offsets.
                // Keep the colliding pair together or separate it with a cut.
                limit = sizeof(rows);
                if (scenario == Apart && i == 0) { limit = 1; }
                if (scenario == Ordinary && i + 1 < workers) {
                    limit = first + choose(sizeof(rows) - first + 1);
                }
                new Worker((owner = this, id = i, rows = rows, first = first, limit = limit));
                first = limit;
                i = i + 1;
            }
            goto Reduce;
        }
    }

    state Reduce {
        on ePartial do (p: (id: int, table: Table)) {
            var left: Table;
            var right: Table;
            var name: int;
            announce eAccepted, p.id;
            pool += (0, p.table);
            if (sizeof(pool) == workers) {
                while (sizeof(pool) > 1) {
                    left = take();
                    right = take();
                    foreach (name in keys(right)) {
                        if (name in left) {
                            left[name] = combine(left[name], right[name]);
                        } else {
                            left[name] = right[name];
                        }
                    }
                    pool += (0, left);
                }
                assert pool[0] == expected, "station map differs from sequential reference";
                announce eFinish;
                raise halt;
            }
        }
    }
}

spec Accounting observes eBegin, eVisit, eAccepted, eFinish {
    var rows: int;
    var workers: int;
    var seen: set[int];
    var accepted: set[int];

    start state Idle {
        on eBegin goto Running with (p: (rows: int, workers: int)) {
            rows = p.rows;
            workers = p.workers;
        }
    }
    hot state Running {
        on eVisit do (i: int) {
            assert i >= 0 && i < rows && !(i in seen), "invalid or duplicate row";
            seen += (i);
        }
        on eAccepted do (id: int) {
            assert id >= 0 && id < workers && !(id in accepted), "invalid or duplicate result";
            accepted += (id);
        }
        on eFinish goto Done with {
            assert sizeof(seen) == rows && sizeof(accepted) == workers, "premature completion";
        }
    }
    cold state Done {}
}

machine Normal {
    start state Init { entry { new Coordinator(Ordinary); } }
}
machine Collision {
    start state Init { entry { new Coordinator(Together); } }
}
machine Split {
    start state Init { entry { new Coordinator(Apart); } }
}
test tcSplit [main=Split]: assert Accounting in { Split, Coordinator, Worker };
test tcNormal [main=Normal]: assert Accounting in { Normal, Coordinator, Worker };
test tcCollision [main=Collision]: assert Accounting in { Collision, Coordinator, Worker };
