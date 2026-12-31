# The constrained-decoding multi-session concurrency receipt (rs#1230, SOTA-2028/6-4) — 2026-12-31

Status: **measurement + engine audit; no engine change required** (the
step path holds no shared lock; the parity pin is in
`parsanol/src/constrain.rs`). Host: a shared macOS arm64 build host
under heavy cross-agent load — the host state is part of the result and
is recorded per leg below.

The 2026 research record says no constrained-decoding engine scales
across cores (GrammarLab), llguidance shows single-mask-lock /
per-grammar-cache contention, and xgrammar batches its mask walk but
its compile path serialises. This round measured the batch-serving
axis for parsanol — N concurrent `SessionOracle` sessions stepped on a
worker pool — plus xgrammar 0.2.9 and llguidance 1.11.0 under the same
protocol.

## Host and versions (this session)

| field | value |
|---|---|
| date | 2026-12-31, 22:45–23:50 local (HKT); rebased-tree re-run 2027-01-01 00:04–00:07 |
| host | shared macOS 14.1.1 (23.1.0), Apple M1 Max, 10 logical cores, 64 GB |
| host load (1-min, recorded per leg) | **205–650** for the whole session (`uptime` peaks 650; other agents' rustc/torch/probe jobs; total process CPU% ~820% of 1000%) |
| CPU actually delivered to the legs | **0.01–0.34 cores** (median effective parallelism `par` per W below; the 1/2/4/8-thread grid never approached one core) |
| Python | CPython 3.11.15 (Homebrew, GIL enabled), fresh venv `/Users/mulgogi/src/parsanol/scratch/venv-six4-311` |
| parsanol | **1.8.41.1** published wheel (cp39-abi3; built from parsanol-python `5d37a62`, engine pin `7b451c8` = release v1.8.41) |
| xgrammar | 0.2.9 (torch 2.16.0, transformers 5.27.1, numpy 2.4.6) |
| llguidance | **1.11.0** (PyPI requires Python ≥ 3.11 — the 3.10 venvs can only resolve 1.9.1, hence the 3.11 venv) |
| engine build (probe) | branch `perf/rs-6-4-concurrency`; the table below was built at base `780ae98` (18m47s build), then the branch was rebased onto `origin/main` `e8abb4a` (release v1.8.42; the intervening commits do not touch `parsanol/src/constrain.rs`), rebuilt (16m29s) and the probe matrix re-run — see "Rebased-tree re-run" below; rustc 1.98.0 (Homebrew); `CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16` |
| artifact | `benchmarks/published/json-artifact.json`, sha256 `0e2de279ef9fea178a99636255313bb864ebd81280a1e6d10641d9621c5bff66` |

## Protocol

Harness: `benchmarks/published/mask_concurrency_bench.py` (published wheel,
xgrammar, llguidance) and `benchmarks/published/mask_engine_concurrency.py`
(the in-crate probes). All engines drive the **same 28-step JSON
trajectory** (`{"key": 1, "value": [10, 20, 30], "alpha": ...` bytes,
token id = byte value) over the official benchmark vocabulary (256
one-byte tokens + `zzNNNNNN` fillers to 32,768 / 131,072).

- A leg = engine × vocabulary × N concurrent sessions (N = 32) × W
  workers, run for a **fixed wall duration** (2 s) so every worker
  count is measured over the same time-averaged host load; throughput =
  mask calls / wall seconds. **W = 1, 2, 4, 8 workers**; 3 rounds per
  grid, every leg of a round back-to-back (interleaved), medians
  reported with the min–max across rounds.
- One pass over a session = a rewind to the root (`mask_step("")` /
  `matcher.reset()` + root mask) then one advance per trajectory token
  (consume the token + mask at the extended prefix): `mask_advance`
  (parsanol), `accept_token` + `fill_next_token_bitmask` (xgrammar),
  `consume_token` + `compute_bitmask` (llguidance). Per-token latency
  is the advance-call wall time; throughput counts rewinds + advances.
- Positive content assertions (outside the timed sample): for the
  standard token-semantics engines the root mask allows the first
  trajectory token and the extended-prefix mask allows the next one;
  for parsanol (the conservative token-boundary mask oracle, where a
  single-character content token mid-string is not masked valid by
  design — pinned by the differential tests) every step's mask allows
  at least one token (the official bench's non-empty-mask assertion).
- Each leg records the host load before/after and the process CPU time
  (`getrusage`): `effective parallelism par = CPU seconds / wall
  seconds`, and `cpu_us_per_mask = CPU / calls`.
- `--mode open`: W workers open-and-close sessions until the deadline;
  opens/s and per-worker per-open wall time (parsanol `mask_open`;
  xgrammar grammar compile; llguidance matcher grammar compile).
- The in-crate probe (Rust threads over `SessionOracle`, no Python):
  `perf_mask_concurrency` (N = 16 sessions, 200 passes each, wall from
  the earliest post-barrier worker timestamp to the latest finish) and
  `perf_mask_open_concurrency` (`binding`: `open_with_vocab` from the
  artifact JSON text; `shared`: `SessionOracle::new` from one decoded
  `PargArtifact`).

## The engine audit — no shared lock on the step path

`SessionOracle` (`parsanol/src/constrain.rs`) owns everything a step
mutates: the persistent `PortableParser`, its arena (through
`ArenaOwner`), the quotient trie, the root index, the frontier state,
the mask scratch buffers and the wire-tracker fields. Every stepping
method (`mask_for_wire_into`, `mask_advance_into`, `mask_for_wire`,
`mask_for_wire_update`, `mask_advance_wire_update`) takes `&mut self`,
the struct asserts `Send + Sync + UnwindSafe + RefUnwindSafe`
(`session_oracle_keeps_its_auto_traits`), and `constrain.rs` +
`mask_frontier.rs` contain no `Mutex`/`RwLock`/`RefCell`/`Cell`/static
mutable state. The shared pieces are immutable after open: the decoded
`Arc<DecodedEntry>` (grammar + `ParserAnalysis`), the per-atom `Arc`
tables, the precomputed string-shape and `Re`-class tables. The only
process-wide locks in the crate are the artifact's `grammar_cache`
`Mutex` (open path only: `decoded_entry` locks for the map get/insert,
not during decode), the VM front door (a parse path whose eligibility
gate the mask step never satisfies: the session installs a probe state /
value-free parser), and `char_class` `OnceLock` initialisation. The
regex/scan caches are `thread_local`. The C ABI's
`ParsanolMask { oracle: Mutex<SessionOracle> }` and the compiled
binding's `MaskSession { inner: Mutex<MaskInner> }` are **per-handle**
locks; separate sessions share nothing.

The Rust-level parity pin `concurrent_sessions_match_the_serial_wire`
(eight threads: four open from a shared artifact clone, four from the
artifact JSON text through `open_with_vocab`; all step the same 16-token
trajectory) passes: every step's wire is byte-identical to the serial
reference. The mask wire is unchanged.

**What blocks scaling is therefore not the engine.** It is:

1. **This host's load.** The measurements below show throughput is
   fully accounted for by `(delivered CPU share × 1 / cpu_us_per_mask)`:
   with a flat per-mask CPU cost, wall throughput tracks the CPU share
   the OS granted the process (`par`), which varied 0.01–0.34 cores for
   the 1–8-thread grid — the measured scaling ratio is the host's
   share-grant ratio, not an engine parallelism certificate.
2. **The compiled binding's GIL, on GIL builds.** `mask_step` /
   `mask_advance` execute the engine step under the GIL
   (`MaskSession::step_with_hint` in `parsanol-python`'s PyO3 binding
   holds the interpreter; only the contended per-session lock
   detaches). On a GIL interpreter the ceiling is one core (the py#183
   receipt measured 1.01× on GIL 3.14 vs 3.68× on free-threaded 3.14t
   at 4 threads on a quiet host). On this host the ceiling was never
   reached because `par` stayed below 0.35. The ctypes fallback path
   (`_ffi._mask_step_python` → `parsanol_mask_advance_into` under
   `ctypes.CDLL`) releases the GIL around each engine call (and pays
   ~1.3–1.9 µs more per call for the Python glue — see the ctypes row).
3. **`mask_open`'s vocabulary wire on the published 1.8.41.1 wheel.**
   That wheel predates parsanol-python#197 (rs#1206, merged after the
   wheel was cut): `_ffi.mask_open` builds the JSON vocabulary wire in
   Python (`_vocab_wire_text` — GIL-held, ~19 ms at 32k / ~78 ms at
   128k on a quiet host) before the compiled or C-ABI open runs. The
   concurrent open rate is therefore GIL-serialized in the published
   wheel (below); the direct-list open, which reads the `(id, text)`
   list in the extension and skips the wire (6.7 ms / 24.9 ms quiet in
   the mask-open receipt), removes that serialisation.

## Results — published wheel 1.8.41.1 (Python 3.11, GIL), N = 32 sessions

`masks/s` = rewinds + advances per wall second, median of 3 rounds
(min–max); `scale` = throughput ratio to W = 1; `adv med` / `p99` =
per-token latency (µs) of the advance call; `cpu/mask` = process CPU
per mask call; `par` = effective parallelism (CPU s / wall s).

### parsanol, compiled binding (`mask_advance`), 32k (load 214–225)

| W | masks/s | range | scale | adv med µs | p99 µs | cpu/mask µs | par | load |
|---:|---:|---|---:|---:|---:|---:|---:|---|
| 1 | 27,136 | 11,193–52,287 | 1.00× | 0.79 | 4.7 | 1.27 | 0.03 | 224–225 |
| 2 | 35,729 | 22,045–106,044 | 1.32× | 0.79 | 4.7 | 1.25 | 0.04 | 223–225 |
| 4 | 92,032 | 61,933–225,025 | 3.39× | 0.75 | 3.8 | 1.13 | 0.11 | 214–224 |
| 8 | 101,814 | 94,822–302,014 | 3.75× | 0.75 | 3.8 | 1.13 | 0.12 | 214–224 |

(The same block measured at load 611–635 read 8,997 / 19,853 / 40,878
/ 54,551 masks/s at W = 1/2/4/8 with `par` 0.01/0.02/0.04/0.07 — the
same curves, the same flat 0.75–0.79 µs advance and 1.08–1.17 µs CPU
per mask: the per-step cost is load-invariant, the throughput is not.)

### parsanol, compiled binding, 128k (load 240–279)

| W | masks/s | range | scale | adv med µs | p99 µs | cpu/mask µs | par | load |
|---:|---:|---|---:|---:|---:|---:|---:|---|
| 1 | 15,043 | 5,377–40,824 | 1.00× | 0.96 | 5.6 | 1.39 | 0.02 | 252–279 |
| 2 | 28,582 | 19,445–99,069 | 1.90× | 0.96 | 5.0 | 1.41 | 0.04 | 252–274 |
| 4 | 48,941 | 39,741–93,225 | 3.25× | 0.96 | 5.4 | 1.45 | 0.08 | 240–274 |
| 8 | 183,608 | 178,013–421,721 | 12.21× | 0.92 | 4.3 | 1.31 | 0.24 | 240–267 |

### parsanol, ctypes C-ABI path (`NativeContext` on the wheel's `lib/libparsanol.dylib`)

| vocab | W | masks/s | range | scale | adv med µs | p99 µs | cpu/mask µs | par | load |
|---:|---:|---:|---|---:|---:|---:|---:|---:|---|
| 32k | 1 | 9,039 | 7,890–9,083 | 1.00× | 2.12 | 14.5 | 3.13 | 0.03 | 213–252 |
| 32k | 2 | 15,026 | 14,471–16,735 | 1.66× | 2.08 | 18.8 | 2.95 | 0.05 | 213–252 |
| 32k | 4 | 25,611 | 20,434–33,115 | 2.83× | 2.12 | 95.6 | 3.62 | 0.09 | 213–254 |
| 32k | 8 | 32,019 | 26,500–38,508 | 3.54× | 2.21 | 254.6 | 4.24 | 0.14 | 213–254 |
| 128k | 1 | 6,399 | 4,689–7,618 | 1.00× | 2.50 | 14.4 | 3.63 | 0.02 | 218–268 |
| 128k | 2 | 14,015 | 12,528–19,535 | 2.19× | 2.54 | 45.1 | 4.09 | 0.06 | 226–272 |
| 128k | 4 | 21,754 | 16,057–25,001 | 3.40× | 2.46 | 77.2 | 3.82 | 0.09 | 226–272 |
| 128k | 8 | 26,061 | 22,104–28,488 | 4.07× | 2.71 | 501.3 | 5.64 | 0.15 | 229–278 |

The C-ABI call costs ~2.1–2.7 µs median (the ctypes wrapper, UTF-8
encode, buffer copy) against 0.75–0.96 µs for the compiled binding.

### Oversubscription diagnostic (N = 128 sessions, 32k, 1 round, load ~400)

| engine | W=8 | W=32 | W=64 | W=128 | par at W=128 | cpu/mask µs (W=8→W=128) |
|---|---:|---:|---:|---:|---:|---|
| parsanol compiled binding | 67,473 | 110,545 | 187,328 | 208,105 | 0.27 | 1.16 → 1.30 |
| parsanol ctypes C ABI | 14,170 | 34,065 | 40,584 | 48,368 | 0.53 | 7.00 → 10.90 |

More workers than sessions (W > N) buys nothing the host does not
grant: the binding's step cost stays 0.75 µs and the throughput again
tracks `par`; the ctypes path's CPU per mask grows with the thread
count (7.0 → 10.9 µs) as the GIL hand-offs queue.

## Results — xgrammar 0.2.9 and llguidance 1.11.0 (same protocol)

### xgrammar 0.2.9 (`accept_token` + `fill_next_token_bitmask`)

| vocab | W | masks/s | range | scale | adv med µs | p99 µs | cpu/mask µs | par | load |
|---:|---:|---:|---|---:|---:|---:|---:|---:|---|
| 32k | 1 | 12,722 | 10,545–14,141 | 1.00× | 1.25 | 10.2 | 1.87 | 0.02 | 216–227 |
| 32k | 2 | 20,355 | 19,543–26,491 | 1.60× | 1.25 | 11.2 | 1.93 | 0.04 | 216–230 |
| 32k | 4 | 29,817 | 18,801–44,979 | 2.34× | 1.25 | 78.5 | 2.36 | 0.07 | 216–230 |
| 32k | 8 | 40,792 | 27,260–41,592 | 3.21× | 1.29 | 336.4 | 3.52 | 0.14 | 216–230 |
| 128k | 1 | 9,839 | 9,175–13,383 | 1.00× | 1.58 | 17.5 | 2.49 | 0.02 | 220–231 |
| 128k | 2 | 21,999 | 13,920–32,131 | 2.24× | 1.58 | 35.5 | 2.59 | 0.05 | 220–231 |
| 128k | 4 | 34,020 | 30,720–45,646 | 3.46× | 1.58 | 94.2 | 2.81 | 0.11 | 220–228 |
| 128k | 8 | 52,007 | 37,308–63,787 | 5.29× | 1.62 | 390.7 | 3.78 | 0.21 | 221–228 |

### llguidance 1.11.0 (`consume_token` + `compute_bitmask`)

| vocab | W | masks/s | range | scale | adv med µs | p99 µs | cpu/mask µs | par | load |
|---:|---:|---:|---|---:|---:|---:|---:|---:|---|
| 32k | 1 | 2,591 | 2,038–10,160 | 1.00× | 7.67 | 168.5 | 9.60 | 0.02 | 267–307 |
| 32k | 2 | 4,479 | 3,845–7,686 | 1.73× | 7.58 | 150.3 | 9.39 | 0.04 | 268–307 |
| 32k | 4 | 12,335 | 6,894–13,952 | 4.76× | 7.71 | 336.5 | 9.77 | 0.12 | 268–303 |
| 32k | 8 | 15,476 | 15,462–17,052 | 5.97× | 8.08 | 1,000.7 | 11.18 | 0.17 | 264–303 |
| 128k | 1 | 776 | 747–1,328 | 1.00× | 20.67 | 4,463.8 | 22.95 | 0.02 | 255–300 |
| 128k | 2 | 2,503 | 1,763–2,713 | 3.23× | 21.54 | 1,318.7 | 27.12 | 0.06 | 249–297 |
| 128k | 4 | 4,597 | 2,179–5,383 | 5.92× | 21.21 | 3,749.5 | 25.41 | 0.12 | 249–297 |
| 128k | 8 | 6,791 | 4,006–15,996 | 8.75× | 25.38 | 2,922.8 | 29.87 | 0.19 | 246–297 |

The per-step medians sit next to the official-cell receipts: llguidance
7.67 / 20.67 µs against the same-host 7.50 / 21.54 µs (there on 1.9.1;
1.11.0 here); xgrammar 1.25 / 1.58 µs against the same-host 1.12 /
2.69 µs (its 128k legs read 3.92 and 1.46 there); parsanol's compiled
binding 0.75–0.79 / 0.92–0.96 µs against the 1.8.41 engine core 0.583 /
0.708 µs — the difference is the binding call. (The same-host table's
official-cell parsanol rows read 2.00 / 2.46 µs at load 164–218.)

## Results — concurrent session-open rate (opens/s, median of 3 rounds)

| engine | vocab | W=1 | W=2 | W=4 | W=8 | scale W=8 | per-open ms (W=1) | par(W=8) | load |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---|
| parsanol compiled binding | 32k | 0.7 | 0.9 | 1.4 | 2.2 | 3.14× | 1,406 | 0.10 | 252–323 |
| parsanol compiled binding | 128k | 0.2 | 0.3 | 0.4 | 0.6 | 3.46× | 5,737 | 0.12 | 253–320 |
| parsanol ctypes C ABI | 32k | 0.7 | 1.5 | 1.9 | 1.7 | 2.37× | 1,391 | 0.07 | 214–265 |
| parsanol ctypes C ABI | 128k | 0.2 | 0.3 | 0.4 | 0.5 | 2.13× | 4,409 | 0.09 | 214–279 |
| xgrammar 0.2.9 compile | 32k | 38.4 | 104.9 | 150.4 | 234.8 | 6.11× | 26.0 | 0.59 | 219–231 |
| xgrammar 0.2.9 compile | 128k | 37.2 | 50.3 | 82.3 | 135.1 | 3.63× | 26.9 | 0.89 | 216–228 |
| llguidance 1.11.0 compile | 32k | 22.0 | 37.7 | 75.2 | 195.1 | 8.87× | 45.5 | 0.20 | 255–303 |
| llguidance 1.11.0 compile | 128k | 18.0 | 68.8 | 106.7 | 325.7 | 18.06× | 55.4 | 0.34 | 242–298 |

The published wheel's `mask_open` is 1–2 s at 32k and 4–19 s at 128k
per open on this host (the quiet-host cost is 55 / 212 ms: the
`_vocab_wire_text` Python wire build is GIL-held and serialised across
the workers — see "what blocks" #3). xgrammar's compile and
llguidance's matcher compile detached or used several threads where the
host granted them: xgrammar's W = 8 128k rounds read `par` 0.83, 0.89
and 1.37 — one round above one core. The C-ABI `parsanol-ctypes` open
never exceeded `par` 0.12 at 128k (the Python wire build dominates its
open on the published wheel too).

## Results — in-crate engine probe (Rust threads over `SessionOracle`)

`perf_mask_concurrency` / `perf_mask_open_concurrency` driven by
`benchmarks/published/mask_engine_concurrency.py` (one process per leg,
N = 16 sessions, 200 passes = 92,800 mask calls per step leg, 3 rounds,
load 234–240, rustc 1.98.0 release test build with
`CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16`).
The legs are short (0.06–1.7 s wall), so the host's share swings leg to
leg; `useful par` = (calls × the leg's median call latency) / wall — a
lower bound on the effective parallelism the engine actually ran at
(the probe also runs the per-step content assertion and loop outside
the timed call).

Step (`perf_mask_concurrency`, 16 sessions):

| vocab | W | masks/s (median; min–max) | scale | adv med µs | useful par (min–max) | wall ms |
|---:|---:|---|---:|---:|---|---|
| 32k | 1 | 87,971 (82,828–102,325) | 1.00× | 0.625 | 0.05–0.06 | 907–1,120 |
| 32k | 2 | 180,468 (178,126–212,479) | 2.05× | 0.625 | 0.11–0.13 | 437–521 |
| 32k | 4 | 310,793 (290,694–459,197) | 3.53× | 0.625 | 0.18–0.29 | 202–319 |
| 32k | 8 | 864,925 (673,044–1,467,591) | 9.83× | 0.667 | 0.47–0.85 | 63–138 |
| 128k | 1 | 65,448 (54,585–85,955) | 1.00× | 0.750 | 0.04–0.06 | 1,080–1,700 |
| 128k | 2 | 189,574 (150,498–313,157) | 2.90× | 0.750 | 0.11–0.24 | 296–617 |
| 128k | 4 | 266,439 (213,059–298,219) | 4.07× | 0.750 | 0.16–0.24 | 311–436 |
| 128k | 8 | 770,704 (258,612–998,869) | 11.78× | 0.750 | 0.20–0.75 | 93–359 |

Open (`perf_mask_open_concurrency`; `binding` = `open_with_vocab` from
the artifact JSON text on every open, the compiled binding's
`mask_open` path; `shared` = `SessionOracle::new` from one pre-decoded
`PargArtifact`; 4 opens per thread; opens/s medians of 3 rounds;
`per-open ms` at W = 1):

| mode | vocab | W=1 | W=2 | W=4 | W=8 | per-open ms (W=1) |
|---|---:|---:|---:|---:|---:|---:|
| binding | 32k | 238.7 | 459.8 | 640.2 | 1,192.7 | 4.2 |
| binding | 128k | 8.3 | 18.0 | 47.5 | 63.1 | 121 |
| shared | 32k | 442.1 | 687.8 | 685.6 | 573.3 | 2.3 |
| shared | 128k | 9.9 | 28.7 | 39.2 | 58.9 | 101 |

The in-crate engine steps at the quiet-host floor — advance median
0.625 µs at 32k / 0.750 µs at 128k, against the engine-core receipt's
0.583 / 0.708 µs (the difference is the probe's per-call timer) — with
no Python call and no GIL: all W threads are runnable, and the 8-thread
legs reached 9.8× / 11.8× the single-thread throughput at 0.47–0.85
useful cores. `shared` reuses the decoded grammar (`SessionOracle::new`:
the per-session trie build only) and `binding` re-parses the artifact
JSON on every open (`open_with_vocab`, the compiled binding's path); on
these short legs the host share ranged down to ~0.1 core, so the
per-open wall times are not quiet-host numbers.

**Rebased-tree re-run** (base `e8abb4a`, release v1.8.42, 2027-01-01
00:04–00:07, load 198–215; the rebuilt release test binary, the parity
pin `concurrent_sessions_match_the_serial_wire` passes). The host gave
this run a smaller share (useful par 0.02–0.03 at W = 1, 0.03–0.06 at
W = 2, 0.05–0.10 at W = 4, 0.09–0.44 at W = 8), so the absolute wall
rates are lower; the per-call cost is the same:

| vocab | W=1 | W=2 | W=4 | W=8 | scale at W = 8 | adv med µs |
|---:|---:|---:|---:|---:|---:|---:|
| 32k | 32,836 | 69,847 | 110,842 | 223,693 | 6.81× | 0.625–0.666 |
| 128k | 22,036 | 37,809 | 105,139 | 240,947 | 10.93× | 0.792 |

The rebased run's `mask_open` legs are share-noisy too (32k `binding`
W = 8 median 1,625 opens/s; 128k `binding` W = 8 19.8 opens/s at
per-open 405 ms); the step medians are the comparable quantity.

## Verdict: the scaling ratio, honestly

- **Per-step cost is flat and load-invariant.** The median advance
  latency and CPU per mask are the same from W = 1 to W = 8 at both
  vocabularies (parsanol 0.75–0.79 / 0.92–0.96 µs, CPU 1.08–1.45 µs;
  xgrammar 1.25–1.62 µs; llguidance 7.6–25.4 µs); no queueing, no
  spinning, no contention inflation.
- **Wall throughput scaled 3.2–12× at W = 8** for parsanol (median
  within each grid: 3.75× and 12.21×; 6.06× in the load-620 32k
  block), 3.5–4.1× ctypes, 3.2–5.3× xgrammar, 6.0–8.8× llguidance —
  **but the host delivered only 0.01–0.34 cores**, and the measured
  throughput is exactly `par / cpu_us_per_mask` in every leg. The
  measured ratio is the host's CPU-share-grant ratio (`par` grew with
  W, as the OS schedules runnable threads), not an engine-parallelism
  certificate: a GIL-bound pure-Python control on the same host shows
  the same share growth (8 threads: par 0.07–0.12; 0.45 s CPU in
  6 s wall), and the one-core GIL ceiling is never reached below
  `par = 1`.
- **What the data does certify:** the step path has no shared lock
  (audit + flat CPU/mask + flat latency + byte-identical wires from 8
  concurrent sessions); the in-crate Rust threads (no GIL — all W
  threads runnable) reached 9.8× / 11.8× at W = 8 while the host
  granted 0.47–0.85 useful cores (a 32k W = 8 leg ran its 92,800 calls
  in 63 ms at a 0.584 µs advance median), and xgrammar's W = 8 128k
  compile leg reached `par = 1.37`. The GIL-bound compiled binding's
  2 s legs got 0.12 core at the same W.
- **The profile of what blocks multi-core scaling in the Python
  runtime:** the compiled binding holds the GIL across
  `mask_step`/`mask_advance` on GIL interpreters (ceiling 1 core; the
  free-threaded 3.14t receipt measured 3.68× at 4 threads); the
  published 1.8.41.1 wheel's `mask_open` serialises on the Python
  vocabulary-wire build (removed by parsanol-python#197, rs#1206);
  the ctypes fallback path releases the GIL per call but pays ~2× the
  per-call cost; the engine itself is per-session state with no lock.

## Reproduce

```sh
# fresh Python 3.11 venv (llguidance 1.11.0 requires >= 3.11)
python3.11 -m venv venv && venv/bin/pip install parsanol==1.8.41.1 xgrammar==0.2.9 llguidance==1.11.0
P=venv/bin/python
for engine in parsanol parsanol-ctypes xgrammar llguidance; do
  $P benchmarks/published/mask_concurrency_bench.py --engine $engine \
      --vocab-size 32768,131072 --mode step,open --threads 1,2,4,8 \
      --sessions 32 --duration 2 --rounds 3 --json-out <scratch>/$engine.json
done

# in-crate engine probe (release test build, the #1091 profile)
CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
  cargo test -p parsanol --lib --release --no-run
python3 benchmarks/published/mask_engine_concurrency.py \
  --binary target/release/deps/parsanol-<hash> \
  --vocab-size 32768,131072 --threads 1,2,4,8 --sessions 16 --passes 200 \
  --opens 4 --rounds 3 --json-out <scratch>/engine.json
```

## Scope and limits

- The host was heavily loaded (load average 205–650 for the whole
  session; other campaigns' builds on a shared 10-core host). The
  single-thread per-step numbers are load-invariant and agree with the
  quiet-host receipts; the throughput and scaling numbers are
  host-share-limited and are reported with the per-leg `par` and load.
  A clean "linear to N cores" certificate needs a host that can grant
  the workers N cores.
- Session pools are opened once per vocabulary block and reused across
  rounds (each pass rewinds to the root); N = 32 for the Python harness,
  N = 16 for the in-crate probe.
- The published wheel 1.8.41.1 was built before parsanol-python#197
  (direct vocabulary-list open), so its `mask_open` is the older
  wire-building path; the mask step path is the same as the current
  binding's.
- xgrammar's `BatchGrammarMatcher` (its own multi-threaded mask walk)
  and the process-per-worker (multiprocess) variant are not measured
  here; the protocol is the Python-thread worker pool plus the in-crate
  engine threads.

Receipt path: `benchmarks/published/results/2026-12-31-mask-concurrency.md`.
