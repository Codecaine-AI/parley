# Mac cleanup verification

The accidental Core ML backend and duplicated worker memory are fixed. One worker
owns one full-precision CPU session. The five-minute 100 ms p95 target remains unmet.

Mac: Apple M2 Max, arm64, macOS 26.5.2. Previous head:
`a61349b6984a98f56a70e30b06500f96d4cc2617`. Frozen personal-asr reference:
`43f3e7455721bb4175859c2664043a6c1fa60012`.
No vendor, paid, audio, or live delivery calls were made. Private fixtures and all
model variants remain outside Git. Root Cargo files and the frozen model digest
are unchanged.

## Root cause and controls

`ort` 2.0.0-rc.15 defaults `SessionBuilder` to `MaxEfficiency`. Its macOS behavior
registers Core ML automatically, even without an explicit Core ML provider in the
scorer. The prior worker therefore was not the one-thread CPU experiment it claimed
to be. An ONNX operator profile of the original three-word warm request showed
54 Core ML partitions mixed with 160 CPU operators. It took 38.6 ms. Explicit CPU
selection produced 316 CPU operators, no Core ML partitions, and 3.2 ms for that
same warm request. Both the scorer and runtime were release builds.

Independent controls used the same first 160 test windows. They are diagnosis
runs, not the final timing table. Values below are round-trip p50 / p95 in ms.
Only the named setting changes within each comparison.

| Control | p50 / p95 | Observation |
| --- | ---: | --- |
| Original installed worker, one process | 32.0 / 54.5 | 830 MiB RSS. Slow without contention. |
| Same worker under utility task policy | 31.5 / 65.6 | Utility inheritance does not explain the median. |
| Original worker, eight concurrent processes | 33.5 / 67.4 | 6,031 MiB RSS. Duplication does not accelerate one window. |
| Instrumented original backend | 28.1 / 43.7 | Token preparation p50 0.194 ms. Inference p50 27.7 ms. |
| User-interactive QoS on original backend | 32.0 / 51.4 | No consistent recovery. Core placement was not directly observed. |
| Disable arena on original backend | 28.4 / 44.1 | 826 MiB. Does not fix Core ML allocations. |
| Disable memory patterns on original backend | 31.7 / 49.6 | 826 MiB. Does not fix partition overhead. |
| Original backend, graph levels disabled / basic / extended | 28.1 / 31.2 / 29.7 p50 | Graph level is not the primary defect. |
| Original backend, 2 / 4 / 8 inference threads | 21.3 / 16.7 / 15.7 p50 | Still executes fragmented Core ML work. |
| Explicit CPU, one inference thread | 18.0 / 31.1 | 280 MiB. Removes Core ML allocations. |
| Explicit CPU, four inference threads | 5.3 / 8.6 | Meets the segment median target. |
| Explicit CPU, eight inference threads | 4.5 / 10.4 | Extra threads do not reliably improve the tail. |
| CPU, one thread, user-initiated QoS | 16.3 / 30.0 | Smaller effect than backend selection and thread count. |
| CPU, four threads, prepacking disabled | 6.0 / 9.4 | No memory improvement. Not selected. |

The old segment clock started after dequeueing, so its 35.7 ms median did not
include time waiting for a pool lane. Preparation and pipe work were small beside
inference. The final segment clock includes a complete independent pipe request,
thread dispatch, tokenization, inference, and reply validation.

A full-precision dynamic batch export was made from the frozen PyTorch weights,
using personal-asr's `Rolling` reference. Its 300 test deletion-threshold decisions
matched, with the existing development threshold crossing still present. Batch 8
measured five-minute p50 / p95 / max 216.6 / 273.3 / 328.2 ms and 317 MiB RSS.
Batch sizes 1 and 4 and transformer graph fusion were also tried. They did not
establish a better latency/memory result. Those exports are not installed or
committed. Int8 was not selected or benchmarked.

## Final design

The parent sends one bounded take request over a private pipe. Four request lanes
share one CPU session and its four inference threads. Each ONNX Run has separate
input/output tensors. The concurrent C API path is CPU-only, with automatic device
selection disabled and no shared I/O bindings or mutable Rust Session aliases.
It uses the original unpadded windows and unchanged full-precision model.

Streaming the digest and loading the model from its file avoids the extra resident
model buffer. Dynamic memory patterns and the CPU arena are disabled. The worker
releases allocator caches before replying. It does not retain previous take data.
The parent verifies protocol version, CPU backend, take ID, model digest, number
of windows, number of scores, and finite probability bounds before using anything.

Warm-up runs on the manager thread with a one-second readiness limit. It never
runs in the microphone or delivery task. Finish retains the 240 ms cutoff.
A failed or expired take drops the worker and returns complete original text.
The worker has no audio input, no credentials in its environment, denied network
access, disabled core dumps, generic diagnostics, and a parent-death watchdog.
The delivery caller remains the sole inserter.

## Parity

Injected reference scores match kept indices and rendered text for 150/150 dev
and 300/300 test takes. Actual CPU scores match 149/150 dev and 300/300 test takes,
with no fallback. This is the same kept-word/rendered-text behavior as the previous
build. The sole reference discrepancy remains dev take 38, word 4: the reference
is exactly at the deletion threshold and the CPU result is 0.00000011920928955078125
below it. Both Mac builds keep that word. No threshold was changed to hide it.
The private tokenizer/tensor comparison also passes for both fixture splits.

## Installed artifact timing

Final unprofiled replay against the signed installed scorer and runtime. The
verifier uses the production pipe module and cleanup core. Completed work is timed
without a cleanup deadline, so raw fallback cannot make results look faster.
Whole-take time includes request construction, IPC, scoring, guards, and rendering.
It excludes speech, focused-field insertion, and app eligibility/vocabulary
projection. Synthetic joins preserve complete fixture takes and use 0.6 s seams.
They are timing workloads, not 1-to-5-minute recorded user takes.

| Work | Samples | Before p50 / p95 / max ms | After p50 / p95 / max ms |
| --- | ---: | ---: | ---: |
| Fresh scorer session and warm inference | 1 | 2709.7 / — / — | 341.8 / — / — |
| Independent segment round trip | 1332 | 35.7 / 63.7 / 135.4 | 5.75 / 10.01 / 27.07 |
| Whole test take | 300 | 31.6 / 99.9 / 243.7 | 8.78 / 45.78 / 129.64 |
| Synthetic two-minute take | 30 | 136.1 / 173.9 / 187.8 | 79.92 / 105.43 / 119.60 |
| Synthetic five-minute take | 30 | 280.6 / 373.5 / 464.2 | 174.54 / 221.34 / 228.77 |

Artifact hashing took 86.1 ms separately. Five additional fresh worker starts took
338.5–352.6 ms. The first newly signed staged launch took 1,276 ms, before those
repeats. Thus cold launch is not universally below one second. Production abandons
such a warm-up at one second and keeps delivery available with original text.

A second installed run gave five-minute p95 220.74 ms and max 226.69 ms. The staged
run gave p95 226.69 ms and max 238.33 ms. All 90 measured five-minute joins completed
inside 240 ms. This is observed coverage, not a guarantee about future scheduling.
The 100 ms p95 goal is not met: these takes still require 44–63 unchanged overlapping
full-precision encoder windows. The CPU operator profile is dominated by matrix
multiplication. Batching did not remove that work. Reaching 100 ms needs further
compute reduction or a separately validated backend. The full-precision model
remains the default.

## Memory and lifecycle

Memory is sampled while the verifier holds the worker idle at each phase boundary.
The baseline is approximately 5.7 GiB RSS across eight warm workers.

| Final state | Cleanup processes | RSS, decimal MB | Physical footprint, decimal MB |
| --- | ---: | ---: | ---: |
| Ready | 1 | 200.8 | 170.0 |
| After 150 dev takes | 1 | 213.9 | 183.1 |
| After 300 test takes and 1332 segment probes | 1 | 226.8 | 191.7 |
| After two-minute takes | 1 | 226.8 | 191.8 |
| After five-minute takes | 1 | 179.9 | 144.7 |

Peak sampled RSS is 226.8 MB. Peak physical footprint is 192.1 MB. At initial
inspection, the old Parley Dev was idle with no worker children and 91 MiB app RSS.
There was no idle 5.7 GiB pool to stop. The final Dev app is also idle without
cleanup workers. Verification workers exit at completion.

## Checks and state

- Full offline Rust suite: 815 passed, 9 ignored, 0 failed. Feature map: 2 passed.
- Focused cleanup checks: 8 passed. Standalone scorer checks: 3 passed, including
  private tensors and whole-word chunk packing.
- Local-pipe delivery cases pass for missing model, bad digest, worker death,
  delay, malformed/stale/invalid scores, missing/extra windows, wrong backend,
  legacy reply version, and healthy cleanup. Each delivers exactly once.
- Original expiry, stale generation, ineligible input, and later-window failure
  remain covered. No real editor insertion or microphone/speech call was run.
- Installed through `scripts/install-dev-app.sh` after the memory gate passed.
  Signing checks pass for app, helper, worker, and runtime. One Dev app is running.
- The live app kept PID 6610. Its binary and Info.plist hashes and mtimes match
  the initial snapshot. No live app, main checkout, Cargo files, or model was changed.
- The Dictate Docs System page and file map were updated through the docs tools.
  Its final check passes. No PR or merge was made.

Re-run with `python3 tools/cleanup-replay/measure.py PRIVATE_FIXTURE_DIR APP_CONTENTS`.
It prints only counts, indices, timing, and memory. Keep private fixtures outside Git.
