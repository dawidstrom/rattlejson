# Working on rattlejson

A JSON parser and writer in [Rattle](https://github.com/anthropics/rattle), a Rust-like language with proofs. **The goal is speed on network traffic:** small messages, many on one connection, arriving in pieces, from peers that may be hostile.

`README.md` describes the API and how to use it. This page is for changing the code.

## Layout

| Path | Contents |
|---|---|
| `src/machine.rs` | The state machine that all parsers share. It sees one buffer, and says `NeedMore` when a token is cut off. |
| `src/parser.rs`, `stream.rs`, `push.rs` | Its front ends: a slice, a `Read`, and bytes that the caller hands over |
| `src/event.rs` | Events, and decoding of text and numbers on request |
| `src/writer.rs`, `output.rs` | The writer: the rules for what may come next, and the buffer with its fast stores |
| `src/stack.rs` | The open containers, one bit each |
| `src/tests.rs` | All unit tests |
| `bench/`, `fuzz/` | The benchmark, and the comparison with Python's `json` |
| `proofs/Lib.antt` | The default proof tactic. There are no handwritten proofs yet. |

## Setup

Rattle runs only on x86-64 Linux (WSL2 works) and has no binaries. Clone it to `../rattle` and run its `bootstrap.sh`, which takes hours. **Check for an existing `../rattle/rattle/build/rattle` first.** Under WSL, build from a copy on the Linux file system, not from `/mnt/c`.

## Checks

Run all of these before you call a change done:

```sh
bazel build //:rattlejson        # compiles, and proves that there is no undefined behavior
bazel test //:rattlejson_test    # the unit tests, which are proved too
bazel build //fuzz && python3 fuzz/compare.py bazel-bin/fuzz/fuzz 1    # try other seeds as well
```

After a change that may affect speed, also run `bazel run //bench` before and after, on an idle machine.

For quick feedback without Rattle, which doesn't replace the above:

```sh
mkdir -p build && rustc --edition 2021 --test src/lib.rs -o build/tests && build/tests
```

## Rules

- **No `unsafe`,** and no dependencies beyond Rattle's `std`.
- **Never weaken a proof to make it pass.** Don't add `proved = False`, `unproved` or `axioms` to the library or its tests. If a goal can't be proved, say which and why. Only `bench` and `fuzz` skip proofs.
- **Keep the sources valid Rust.** They are `.rs` files, so that rustc can check them too. A contract needs a `.rt` file, which gives that up, so discuss it first.
- **Nothing recurses over the input,** and no input may cause a panic. A panic aborts the whole process.
- **All parsers give the same events and errors,** however the input is cut up. `check` in `tests.rs` tests this, so send new syntax tests through it.
- **Published figures are measured.** If you change the README's numbers, give the machine, the date and the versions, and don't mix runs of different code.
- Write short comments that say why. Files use LF line endings.

## What makes Rattle's code fast

Measured on this code, and often different from rustc:

- **An enum holds its variants side by side,** so an `Event` is about ten words, and each move copies them. Don't pass events through layers of inlined code. This is why `Writer::event` is `#[inline(never)]`, which doubled its speed.
- **Inlining can hurt.** More code in `Machine::step` slows down its main loop, so opening and closing brackets are calls. Keep rare paths `#[cold]`.
- **Appending a few bytes to a `Vec` is slow.** `Output` reserves room once for each value and then stores into it.
- **`u64::from_le_bytes` on eight indexed bytes becomes a single load,** with one bounds check.
- **Guesses are often wrong.** Change one thing, measure it, and drop it if the gain is within the noise of about 3%. `perf record -e cpu-clock` and `perf annotate` work under WSL2.
