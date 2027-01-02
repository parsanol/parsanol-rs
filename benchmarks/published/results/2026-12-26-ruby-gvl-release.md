# The GVL released around the native parse: Ruby Thread and Ractor scaling (ruby#773)

parsanol-ruby#773 measured the magnus extension serializing every worker:
the native parse held Ruby's GVL for its whole duration, so on Ruby 4.1.0
(10 cores) 2/4/8 Ractors read 0.99×/0.99×/0.77× against one. The fix is
the idiom Nokogiri and json use — `rb_thread_call_without_gvl` around the
pure-Rust derivation — split from the Ruby object build:

- `derive_tree` (the VM fast path, the packrat walker and the collapse)
  runs under `rb_thread_call_without_gvl`; it calls no Ruby API.
- `transform_ast` (Ruby object construction) and the exception build run
  on the GVL after.
- The input is copied into an owned buffer before the release (without
  the GVL another thread can move the borrowed RString — `GC.compact` —
  or mutate it); a grammar with Dynamic atoms keeps the GVL (its
  callbacks re-enter Ruby).
- A panic inside the derivation is caught at the C boundary
  (`catch_unwind`) and resumed on the GVL thread.

## Numbers (this host, arm64-darwin, Ruby 4.1.0 final, 2026-12-26)

Grammar `num = [0-9]{1,}`, input 8,000,000 digit bytes, 12 native
parses through one registered handle; the control is the published
parsanol 1.8.22.0 arm64-darwin gem (GVL held), the candidate the same
worktree's lib with the extension built from this branch.

| workers | control (1.8.22.0) | candidate (GVL released) |
|---|---|---|
| another Thread ran Ruby during one parse | **no** | **yes** |
| 4 Threads × 3 parses | 4424 ms — **0.60×** vs serial | 739 ms — **2.92×** vs serial |
| 2 Ractors × 6 parses | — | 261 ms — **2.57×** |
| 4 Ractors × 3 parses | — | 253 ms — **2.64×** |
| 8 Ractors × 1 parse | — | 110 ms — **6.07×** |

Serial baselines: 12 parses 2155 ms (candidate) / 2668 ms (control); one
parse 173 ms / 200 ms. Every worker returned the identical tree (8,000,000
bytes matched; Ractor results compared). The Ractor leg is the shape of the
issue's `asciichem-ruby` benchmark (`benchmarks/ractor_benchmark.rb`).

## Method

- Control: `gem install parsanol-1.8.22.0-arm64-darwin.gem` into a fresh
  `GEM_HOME`; the script run with that gem only.
- Candidate: the extension built from this branch
  (`cargo build --release -p parsanol_native` against the branch's
  `parsanol` via a path patch, Ruby 4.1.0 headers), copied to
  `lib/parsanol/4.1/parsanol_native.bundle`, `-Ilib`.
- Progress probe: a Thread that sleeps 20 ms then sets a flag; the flag is
  read the moment the 173–200 ms parse returns. Held GVL → false;
  released → true.
- Throughput: wall time of 12 parses serially vs split across workers
  (Threads: `Thread.new`; Ractors: `Ractor.new(handle, input, per)` and
  `.value`). `Process.clock_gettime(CLOCK_MONOTONIC)`.

## Gates

- `cargo check --no-default-features --features ruby` and the four clippy
  variants + `cargo doc --no-deps --all-features` clean (the pre-existing
  `type_complexity` at `load_grammar_and_rule_names` aside).
- `mask_ffi` 6/6; the `--features ruby` build links against the pinned
  rb-sys (the `ruby` feature now depends on `rb-sys` beside magnus).
- Not in this receipt: the per-call input copy (~1 memcpy per parse) —
  the derivation no longer borrows the RString zero-copy.
