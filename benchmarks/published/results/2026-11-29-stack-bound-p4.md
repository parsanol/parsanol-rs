# The engine stack-bound regression RESOLVED (2026-11-29, plan program 4)

The hazard (found finishing ts#95): depth 400 of a right-recursive
grammar fit the shipped wasm at 1.5.16 and overflowed it at 1.5.20 —
the per-level frames of the named-dispatch recursion grew (the LR
lane, the string-shape path, the tag cache all add per-frame cost),
and the web tier additionally left the artifact's ownership guard
stuck after a stack-exhausted call (parsing still worked; `free()`
threw).

## The resolution, piece by piece

1. **The per-call depth budget API** (ts#95, shipped): the default
   API keeps its 1024-call WASM guard; `parseShapeWithCallDepth`
   accepts an explicit finite budget (1..=8192), local to one call
   (`parsanol/src/ffi/wasm/mod.rs`, `parse_shape_with_call_depth`).
2. **The wasm stack**: the candidate recipe (parsanol-ts
   `scripts/build-wasm-candidate.py`) builds BOTH tiers from one
   binary with `-C link-arg=-zstack-size=8388608` (8 MiB) under
   rustc 1.94.0 / wasm-bindgen 0.2.130. The 8 MiB stack holds
   depth-400 (and far deeper) named-recursion frames.
3. **The trap-recovery contract** (parsanol-ts
   `src/runtime-core.ts`): a host `RangeError` or wasm `RuntimeError`
   inside a native call unwinds WITHOUT running the wasm epilogues,
   so the instance's stack pointer and allocator state are unrecoverable —
   the runtime classifies the trap, drops the trapped engine, and
   rebuilds the artifact handle on a fresh instance for the next call.
4. **The stranded ownership guard**: the plan's "release the borrow
   guard on unwind" obligation is unsatisfiable at the wasm layer —
   a stack-exhausted trap never runs Rust drops, and the instance is
   dead by definition. The durable contract moved to the runtime
   tier: `dispose()` tolerates the stranded wasm-bindgen borrow flag
   (the generated `free()` throws; the wasm object goes to host GC)
   and is safe to call twice. Parsing-after-trap is guaranteed by
   piece 3, not by the dead instance.

## The acceptance, both tiers (the shipped 1.5.33 wasm, CI 46216959860 green)

- Node tier (`test/call-depth.test.ts`):
  `parseShapeWithCallDepth(nested(400), 'strict', 'default', 8192).ok === true`;
  the default 1024 guard still refuses it; budget 1 still refuses
  depth 2; disposal after a host-stack-exhausted nested(600) call is
  clean and repeatable (`dispose()` twice).
- Browser tier: the packed-artifact Chrome run pins the same
  acceptance inside the page script (`test-browser.py`, the P4 line
  before the excessive-depth loop) plus typed
  `CallDepthLimitExceeded` with reuse after every trap; the binary is
  byte-identical across tiers.
- The trap classification holds 30 near-limit rounds: after every
  RangeError/RuntimeError the runtime keeps parsing (`test/engine-trap.test.ts`).

## What was NOT built, on purpose

The engine frame diet on the named recursion: with the recipe
pinning the 8 MiB stack, the depth-400 acceptance passes with margin,
and a frame diet would shave per-level cost that the per-call budget
API already bounds explicitly. If a future budget demand exceeds the
8 MiB stack's headroom, the frame diet is the named lever — not
before.

## The conditions line

Acceptance pins ran in GitHub CI (ubuntu runners; the browser job in
headless Chrome) on the 1.5.33 train (engine 4cd05c8). The
near-limit trap test is platform-dependent by design (it classifies
whichever bound fires first); the durable assertions are the
acceptance at 8192, the typed guards, and the recovery after traps.
