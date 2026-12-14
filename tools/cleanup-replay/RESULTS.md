# Mac verification

Mac: Apple M2 Max, arm64, macOS 26.5.2. Base: `811dd90f7b2bd0f20c5b83124e093ac05cd349e1`.
Reference: personal-asr `43f3e7455721bb4175859c2664043a6c1fa60012`.
No vendor/audio calls were made. Real fixtures and model weights remain outside Git.

## Parity

Injected reference scores: 150/150 development takes and 300/300 test takes.
Mac ONNX scores with the imported core: 149/150 development and 300/300 test takes.
The only difference is development take index 38, word index 4. Its reference score
is exactly the deletion threshold; the Mac score is 0.00000005960464477539063 below
it (one float32 step). This is the reference export's known equality difference.
The Mac keeps the word. No unexplained new cut was found. Thresholds were unchanged.

## Timing

Eight warm processes, one inference thread each. The table is an unprofiled run
against the installed, signed scorer and runtime. No cleanup deadline was applied
in this parity run, so it measures completed work rather than fast raw fallback.
Whole-take time includes request construction, scheduling, pipe round trips, guards
and rendering. It excludes speech, application focus/insertion, and the app's input
eligibility/vocabulary projection. The parent enforces a 240 ms cleanup cutoff,
reserving 10 ms of the requested 250 ms for delivery wake-up/bookkeeping.

| Work | Samples | p50 ms | p95 ms | Max ms |
|---|---:|---:|---:|---:|
| Cold scorer pool, including warm inference | 1 | 2709.7 | — | — |
| Segment round trip, test split | 1332 | 35.7 | 63.7 | 135.4 |
| Whole test take | 300 | 31.6 | 99.9 | 243.7 |
| Synthetic 2-minute take | 30 | 136.1 | 173.9 | 187.8 |
| Synthetic 5-minute take | 30 | 280.6 | 373.5 | 464.2 |

Artifact verification took 78.2 ms, before cold pool creation. Independent worker
counts 1/2/4/6/8 gave five-minute p95 times of 2235/1054/604/428/407 ms. Eight-worker
repeat runs gave whole-test p95 86–107 ms and five-minute p95 342–468 ms. Thus the
100 ms target is not robust, and is not met on long takes. Five-minute joins had
44–63 units. Eight workers occupied approximately 5.7 GiB RSS in the sampled run.
Further workers are costly. Meeting the target needs fewer pending windows (the
separate rolling stage), or a faster backend with parity verified again. No such
backend or rolling implementation is included.

In the installed unbounded run, 285/300 test takes and 2/30 two-minute joins finished
within 100 ms. Only 5/30 five-minute joins finished within 250 ms. These are coverage
counts, not observed delivery fallback counts. Production falls back at 240 ms.

## Failure and lifecycle checks

`cleanup_pipe_failures_deliver_complete_original_exactly_once` exercises real local
pipes and the production cleanup/delivery boundary with synthetic speech. Missing
model, bad model digest, worker killed mid-take, delayed reply, malformed reply,
stale take ID and invalid scores each produce exactly one original-text write.
Its healthy case produces one cleaned write. The core's later-window failure test
discards earlier edits. Unsupported language, Apple, untimed, invalid times and
joined-text mismatch are rejected before scoring. Original recovery expiry and
stale-generation rejection are covered without waiting for wall time.

The verifier's `--check-assets` also passed on the real staged artifacts and
rejected separate copies with a missing or corrupt model (exit codes 0/1/1).
Signing checks passed for app, helper, worker and runtime. The full Rust suite
passed: 815 passed, 9 ignored. `feature_map` passed separately. Root Cargo files
were unchanged. The live app retained PID 6610 and identical binary/plist hashes
and mtimes. A single Parley Dev process was confirmed after installation.

Native UI inspection failed twice with computer-use timeout -10005. Manual
TextEdit/T3 insertion, Settings choice interaction and menu recovery were not
verified. The existing delivery suite and local-pipe test provide automated proof.

## Design deviations and remaining work

- The user-authorized 250 ms maximum replaces the design's fixed 100 ms cutoff.
  The implementation waits at most 240 ms and leaves a 10 ms bookkeeping margin.
- Eight workers replace the design's initial one/two-worker suggestion. They
  improve longer takes, but do not meet the five-minute target.
- The equality discrepancy above remains. No score or threshold adjustment hides it.
- README and the feature map were updated. The Docs System corpus was not updated:
  no docs tools were available to this worker. Matching Dictate, transcription,
  Settings and helper pages still need that update through the docs tools.
- The scorer adds one warm inference before readiness and a parent-death watchdog.
  It retains the reference's scoring and protocol behavior. The core changes only
  segmentation visibility so parallel requests use the exact same boundaries.
