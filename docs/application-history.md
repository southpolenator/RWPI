# Application history during a build

This is a measurement of candidate implementations for issue #7. Current chart
behavior is described in [PROJECT.md](../PROJECT.md#process-and-application-history).
The experiment runs separately from the UI and does not change service settings.

## What survives after a build?

The test process stands in for an editor. A launcher waits for assignment to
a fresh Windows job, then runs an offline Cargo build of `rwpi-data` including
its dependencies in an empty target directory. Windows counts the launcher's
whole job independently of RWPI, including processes that exit between
readings. The observer is outside the job. It uses the regular process map
with a distinct top-level image for the editor. We exclude the editor's own
work so the comparison covers only the build. This exercises a real compiler
tree, without the rest of an interactive Zed session.

In a 59 s run, the job counted 81 processes, 101.313 CPU seconds, 233.6 MiB
read, 1000.0 MiB written and 3035.9 MiB peak job memory. CPU seconds add
across cores. File I/O includes cached transfers and pipes. These are totals
over the build, except for memory.

| Attribution after the build | CPU seconds | Read MiB | Written MiB | Highest sampled private MiB |
| --- | ---: | ---: | ---: | ---: |
| Current IDs queried after all workers exited | 0 | 0 | 0 | 0 |
| Membership at each 1 s sample | 86.016 | 90.3 | 548.5 | 2899.8 |
| Plus final counters from handles | 96.859 | 100.8 | 970.7 | 2899.8 |
| Plus service CPU estimates for 41 other exits | 101.388 | 100.8 | 970.7 | 2899.8 |
| Membership at each 5 s sample | 63.594 | 55.1 | 308.8 | 2268.0 |
| Plus final counters from handles | 79.813 | 55.2 | 869.0 | 2268.0 |
| Plus service CPU estimates for 69 other exits | 101.281 | 55.2 | 869.0 | 2268.0 |

The first row follows from filtering by surviving IDs. It describes opening
the panel after the build. An already open panel keeps its earlier samples.
The sampled alternatives discover members on every poll and count a new
worker from zero. RWPI opened 40 build processes at 1 s and 12 at 5 s.
The others required start/stop events. Even polling at 200 ms and reading
final counters yielded only 171.8 MiB of reads. The observations share a
workload, so handles opened by one observer may extend the time in which
another can read a process.

### What the raw exit events add

On this Windows installation version 0 of the kernel process stop event lacks
transfer data. Versions 1 and 2 expose `ReadTransferKiloBytes` and
`WriteTransferKiloBytes` as unsigned 32-bit integers. The RWPI decoder used
in the experiment read operation counts and cycles and omitted these two
fields. Protocol 19 now carries both. A separate elevated test reader
decoded the fields with TDH,
retained them in memory and selected the launcher's descendants by creation
time and parent lifetime. The build itself ran as the interactive user.

| Independent check on a second build | Processes | Read MiB | Written MiB |
| --- | ---: | ---: | ---: |
| Windows job | 81 | 243.4 | 999.9 |
| ETW stop events, transfer fields multiplied by 1024 | 81 | 243.4 | 999.9 |

The totals agree to 0.1 MiB. This does not establish byte precision, handling
of overflow, or coverage if Windows drops events. The separate reader was
itself a child of the observer. The first version of the observer counted
two extra instances in this run, so only the independently filtered raw
events and job counters are compared here. The harness now starts the
reader before the baseline and separates pre-existing children.

The largest individual `CommitPeak` was 2,658,373,632 bytes, exactly the
job's peak **single-process** figure. The job's simultaneous peak was
3041.8 MiB. Different workers peak at different times. Adding their maxima
would invent memory usage. A 5 s poll saw 2849.6 MiB in this build and
2268.0 MiB in the first. Even a 200 ms poll missed part of both peaks.
The job counter and sampled private commit also have different scopes.

### Slower sampling on a third build

A separate 53.4 s build used the installed service without the raw reader.
At 15 s, polling found just four of 81 processes and recorded 32.734 CPU
seconds. Final counters raised that to 65.953 seconds. Estimates for the
other 77 brought it to 99.936 seconds against the job's 100.266 (0.33% low).
At 1 s, 34 live workers and 47 estimated exits yielded 100.378 seconds
(0.11% high). At 15 s, even with handles the protocol 17 decoder accounted for
only 52.4 of 288.5 MiB read and 815.6 of 999.9 MiB written. Sampled private
memory peaked at 2215.6 MiB against the job's 3015.5 MiB.

### Accounting rules worth preserving

- Store membership with the sample. A later query over current IDs loses all
  finished helpers. When a worker changes groups, assign each interval once.
- Key process identity by PID and creation time. Keep a distinct application
  lifetime for restarts and preserve links through exited intermediate parents.
  The cost prototype interns application keys for the run. A long-running
  implementation would also expire unused keys and distinguish app runs.
- Prefer final handle counters. Fall back to exit-event KiB only when available.
  Subtract transfers already charged while the worker was live. Round-off,
  missing fields and lost events must stay distinguishable from measured zero.
  The prototype checks whole-life fallback only for workers never seen live.
- Charge late events to the interval containing the exit using their timestamp.
  An event can arrive a poll late. These cumulative checks do not prove the
  position of every spike. Cycle conversion is an estimate even when the total
  happens to agree with the job.
- Retain private bytes as point-in-time gauges. Exits can supplement CPU
  and I/O between samples. They cannot restore historical simultaneous memory.

## Cost of keeping historical membership

On Windows x64 with 20 logical processors the release test started with
346 processes in 200 groups. It repeatedly collected live data without
sleeping. The first retained workload had 342 processes in 198 groups.
The following checkpoints represent an hour at different polling intervals.
Private growth is the change in the test process's PrivateUsage from a warm
baseline, including allocator overhead. CPU is kernel plus user time from
`GetProcessTimes`. Machine CPU projects that cost over the indicated interval.

| Interval | Samples | Per steady process | All rows | Private growth | CPU per poll | Machine CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 15 s | 240 | 11.25 KiB | 3.76 MiB | 4.33 MiB | 4.95 ms | 0.00165% |
| 5 s | 720 | 33.75 KiB | 11.25 MiB | 12.75 MiB | 4.86 ms | 0.00486% |
| 1 s | 3600 | 168.75 KiB | 56.21 MiB | 61.68 MiB | 4.91 ms | 0.0246% |

One experimental row packs creation time, PID, a 32-bit application index,
CPU and transfer deltas, and private bytes into 48 bytes. The index fits
into the space used for alignment in the existing 48-byte counter layout.
At 1 s, five minutes takes 14.06 KiB per steady process and fifteen takes
42.19 KiB. Allow separately for frames, the application dictionary, exits
between polls, quality flags and any additional lifetime metadata. The
prototype keeps 200 distinct keys and does not exercise long-term churn.

The timed loop includes enumeration, identification, grouping, local exit
tracking, calculating deltas, sorting and storing the rows. Separate warm
measurements took 3.20 ms to enumerate, 0.66 ms to identify and 0.66 ms to
update the process map. The local tracker added 194 handles and took
0.019 ms per stable poll without ETW. These component timings overlap the
loop above. The test excludes drawing, IPC and privileged event processing.

### Computing totals when a panel opens

The two strategies returned identical series for the largest group (43
members initially). A separate test covers a worker exiting and its PID being
reused in another group. CPU times below include producing the entire series.

| Samples | Scan stored membership | Look up precomputed totals |
| ---: | ---: | ---: |
| 240 | 0.042 ms | 0.003 ms |
| 720 | 0.188 ms | 0.009 ms |
| 3600 | 2.656 ms | 0.078 ms |

Precomputing sorted totals took 0.0057 ms per frame and 40 bytes per group
per sample. Keeping both series added 27.19 MiB of payload and 28.31 MiB of
private memory at 3600 samples. For a single panel, scanning once on open
and appending new points avoids that allocation. Both approaches need the
same exit accounting to capture workers that lived between polls.

### What changes in the service

On the initial desktop snapshot, clearing all visible-window flags changed
zero of 346 assignments. Keeping only name, PID, parent PID and creation time
changed 266 and produced just 21 groups. The first comparison approximates
one difference between the desktop and Session 0. Neither comparison proves
that a service and the interactive UI resolve identical application keys.
The service needs the identity metadata used by the application's grouping
rules. A real multi-session test is still needed before relying on parity.

Separately, PDH measured the installed service with a connected client in
four 25 s blocks. With exit tracking off, on, on and off, CPU was 1.874,
1.874, 1.250 and 1.874 ms per second respectively. The active client updated
once per second. There was no clear incremental CPU signal at roughly
0.625 ms/s resolution on this quiet workload. Background work contributes
to these readings and client-side sampling is excluded. These readings
cannot predict event cost under a burst of process starts.

Service handles went from 313 to 661 and private memory grew by 68 KiB.
After stopping the event stream, 652 handles remained while the client
was connected. Stopping events leaves the tracker’s final-counter handles
open. Disabling a future recorder should also release its tracking state.

## Check against the implemented recorder

The build experiment also queries the actual recorder after the build
and subtracts the editor process's own usage from the application at each
interval. The recorder runs with the test driver's privileges. In an
unelevated run with no service connection, Windows counted 81 processes,
102.828 CPU seconds, 264.5 MiB read and 1018.5 MiB written. The one-second
history using the original file counters retained 99.313 CPU seconds,
123.4 MiB read and 994.7 MiB written.
This agreed with the independent one-second handle observer to the displayed
precision. Sampled private memory peaked at 2838.0 MiB against 3051.0 MiB
peak job memory. The raw-event measurements above were separate experiments.
The current build test checks retained CPU and private memory. Job transfer
totals include cached I/O, so the disk chart needs a separate check.

## Physical disk history

The release comparison used the same one-second history collector with
physical disk sampling off and on. The existing Summary client kept the
service's disk trace running. Eight blocks of 300 back-to-back samples
alternated the order within pairs, with ten warm-up samples per block.
The collector checked trace availability on every measured pass.

| Per sample | Disk off | Disk on |
| --- | ---: | ---: |
| Client CPU | 4.740 ms | 4.661 ms |
| Service CPU | 0.026 ms | 0.117 ms |
| Combined CPU | 4.766 ms | 4.778 ms |
| Wall time | 5.198 ms | 5.255 ms |

Service CPU includes other work during the test. The combined difference
was smaller than the variation between blocks. Both modes retained
5,081,520 bytes for 310 frames. Physical bytes reuse the two transfer
fields in each 48-byte row. The extra elapsed time is stored once per frame.

A separate elevated helper opened its own trace. Starting it added
140 KiB of private memory, excluding kernel buffers. A second subscriber
added no measurable private memory at subscription. Reading a batch took
about 0.052 ms wall time on average across 80 one-second polls at roughly
2.5 MB/s. Six 20-second blocks gave noisy CPU readings (0–313 ms per
block), so this run could not isolate standalone CPU cost. The earlier
[disk load experiment](../PROJECT.md#disk-data-sources) measured 4.6 ms
of CPU per second at 17,000 random 4 KB operations per second.

An unbuffered 4 MiB write and read returned 4,194,304 bytes read and
4,276,224 bytes written for the test process. The test checks both the
process and application series, allowing additional I/O by the test.
The live tests used the installed version 19 service's disk counters
before the history query changed to protocol 20.

To repeat the shared tests, use a compatible service with Summary open.
The last command runs a separate trace in an elevated terminal.

```powershell
cargo test --release -p rwpi-data --lib shared_disk -- --ignored --nocapture --test-threads=1
cargo test --release -p rwpi-data --lib history_cost::disk_history_cost -- --ignored --nocapture
```

## Reproducing the measurements

The ignored release tests live in
[`collectors/history_cost.rs`](../crates/rwpi-data/src/collectors/history_cost.rs)
and [`etw/imp/history.rs`](../crates/rwpi-data/src/collectors/etw/imp/history.rs).
Use a non-elevated terminal in the repository root. Each build experiment
creates a fresh `target/history-build-*` directory and uses offline, locked
dependencies. The test driver is optimized. Its child runs the ordinary
development build as the workload. No service is required for the first two.

```powershell
cargo test --release -p rwpi-data --lib history_cost::application_history_cost -- --ignored --nocapture
cargo test --release -p rwpi-data --lib history_cost::build_history -- --ignored --nocapture
```

With a compatible running service, the following commands use two client
connections for the 1 s and 5 s observers. Set `RWPI_HISTORY_LOW=1` to
replace 5 s with 15 s. The optional `RWPI_HISTORY_RAW` switch asks for UAC
to run a separate, read-only event reader for the duration of the build.
The normal build and the observer run without elevation. The raw reader
uses an in-memory trace and returns build counters through the output pipe.
Neither experiment installs or reconfigures a service.

```powershell
cargo test --release -p rwpi-data --lib history_cost::history_trace_cost -- --ignored --nocapture
$oldService = $env:RWPI_TEST_THROUGH_SERVICE
$oldRaw = $env:RWPI_HISTORY_RAW
$env:RWPI_TEST_THROUGH_SERVICE = '1'
$env:RWPI_HISTORY_RAW = '1'
try {
    cargo test --release -p rwpi-data --lib history_cost::build_history -- --ignored --nocapture
} finally {
    $env:RWPI_TEST_THROUGH_SERVICE = $oldService
    $env:RWPI_HISTORY_RAW = $oldRaw
}
```

Here the installed service spoke protocol 17. The service tests used a
separate local export of commit `13162b4` with only the benchmark modules,
their test declarations and the dev-only Windows job object feature added.
The cost prototype used protocol 18. File history used protocol 19.
All tests used the normal protocol handshake.
