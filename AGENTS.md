# Working on rattlejson

A JSON parser and writer in [Rattle](https://github.com/anthropics/rattle), a Rust-like language with proofs. **The goal is speed on network traffic:** small messages, many on one connection, arriving in pieces, from peers that may be hostile.

`README.md` describes the API and how to use it. This page is for changing the code.

## Layout

| Path | Contents |
|---|---|
| `src/machine.rs` | The state machine that all parsers share. It sees one buffer, and says `NeedMore` when a token is cut off. `batch` is a faster way through it for `StreamParser`. |
| `src/parser.rs`, `stream.rs`, `push.rs` | Its front ends: a slice, a `Read`, and bytes that the caller hands over |
| `src/event.rs` | Events, and decoding of text and numbers on request |
| `src/writer.rs`, `output.rs` | The writer: the rules for what may come next, and the buffer with its fast stores |
| `src/vector.rs` | All SIMD code: scanning and copying long text, and finding digits |
| `src/stack.rs` | The open containers, one bit each |
| `src/tests.rs` | All unit tests |
| `bench/`, `fuzz/` | The benchmark, and the comparison with Python's `json` |
| `bench/simdjson/` | The same benchmark for simdjson, in C++. Change its generators and `bench/src/main.rs` together: both print a checksum. |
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
mkdir -p build && rustc +nightly --edition 2021 -Zcrate-attr='feature(portable_simd)' --test src/lib.rs -o build/tests && build/tests
```

## Rules

- **No `unsafe`,** and no dependencies beyond Rattle's `std`.
- **Never weaken a proof to make it pass.** Don't add `proved = False`, `unproved` or `axioms` to the library or its tests. If a goal can't be proved, say which and why. Only `bench` and `fuzz` skip proofs.
- **Keep the sources valid Rust.** They are `.rs` files, so that a nightly rustc can check them too. `std::simd` needs the nightly, and Rattle refuses `#![feature(..)]`, so the flag goes on the command line. A contract needs a `.rt` file, which gives that up, so discuss it first.
- **Nothing recurses over the input,** and no input may cause a panic. A panic aborts the whole process.
- **All parsers give the same events and errors,** however the input is cut up. `check` in `tests.rs` tests this, so send new syntax tests through it.
- **Published figures are measured.** If you change the README's numbers, give the machine, the date and the versions, and don't mix runs of different code.
- Write short comments that say why. Files use LF line endings.

## What makes Rattle's code fast

Measured on this code, and often different from rustc:

- **An enum holds its variants side by side,** so an `Event` is about ten words, and each move copies them. Don't pass events through layers of inlined code. This is why `Writer::event` is `#[inline(never)]`, which doubled its speed.
- **Inlining can hurt.** More code in `Machine::step` slows down its main loop, so opening and closing brackets are calls. Keep rare paths `#[cold]`.
- **Keep vector loops in functions of their own,** called only for long text. Inlined, their constants are loaded whenever the caller runs, with a larger stack frame and `vzeroupper`, which costs more than a short string does. Vectors of 16 bytes are cheap enough to inline.
- **A field that is stored and then read again makes each store wait for the last.** So `Writer` passes the place to write at along as a value, and stores it once at the end.
- **Give the common case a short path, and move everything else out of line.** `Machine::step` finds the end of a short string with one 16-byte look, and calls `long_string`, `long_number` and `skip_space` for the rest. This took messages from 285 to 205 ns. With the fallbacks inline, `numbers` was 10 to 20% slower. Moving out the loop over whitespace won back the last 5%.
- **The benchmark has no indented JSON,** no strings of 16 to 60 bytes and little text that isn't ASCII. Measure those too when you change how strings or whitespace are read. Vectors in `skip_space` read indented JSON 30% faster than words do, but made messages 7% slower.
- **`StreamParser` finds up to 64 tokens at a time.** `Machine::batch` keeps its place in registers, and `next_event` only takes the next token from an array. This took a connection from about 225 to 190 ns per message, and indented JSON is 14% faster to stream, but text of 24 or more bytes is 5 to 8% slower. It leaves everything unusual to `step`: sending brackets and words there too made it slower than having no batches. Reading a key and its value with one 32-byte look made it 13% slower, and batches of 16 to 128 tokens did equally well.
- **`batch` skips input shorter than `MARGIN`,** and the end of any buffer. So **a short test never reaches it.** `check` therefore runs each input again with more after it. An endless loop on a control character passed all the tests before that.
- **Checking room once is worth a second path.** Each short value in `Writer` takes a 64-byte window of the buffer, stores into that, and leaves anything unusual to a `slow_` function. This took messages from 235 to 180 ns, and inlining `key`, so that literal keys become constants, to 158. The first value of a document always takes the slow path, so **test the writer with more than one value.**
- **Calls are expensive.** Moving `as_f64` or `Machine::step` out of line didn't help. Moving out a rare path, such as decoding escapes, did.
- **Classifying 64 bytes ahead, like simdjson, didn't pay off.** It was tried in two ways. Masks that only find the ends of strings and numbers made messages 15 to 20% slower. Marks at every token, as a fast path in `Machine`, took a bare prototype from 274 to 205 ns per message. In the real parsers, the best variant gave `StreamParser` and `PushParser` 13 to 15% on messages, but made `Parser` 22% slower, `numbers` 15% and `strings` 33% slower to stream, and it varied as much with what was inlined.
- **Appending a few bytes to a `Vec` is slow.** `Output` reserves room once for each value and then stores into it.
- **`u64::from_le_bytes` on eight indexed bytes becomes a single load,** with one bounds check.
- **The program around the parser matters.** Adding one function to the benchmark slowed `numbers` by 20%, with the same library. Compare library changes with an unchanged benchmark, and don't trust a gain that shows up in one figure only.
- **Guesses are often wrong.** Change one thing, measure it, and drop it if the gain is within the noise of about 3%. `perf record -e cpu-clock` and `perf annotate` work under WSL2.
