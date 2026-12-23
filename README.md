# rattlejson

A fast, iterative JSON library for [Rattle](https://github.com/anthropics/rattle), tuned for network traffic: small messages, and JSON that arrives in pieces.

**Version 0.1.1.** Early work: the API may change. It compiles with Rattle, which proves it free of undefined behavior. See [Status](#status) for what that covers.

- **Iterative.** You pull one event at a time. Nothing recurses, so deep nesting can't overflow the stack.
- **Streaming.** `StreamParser` reads from any `Read`, and `PushParser` takes bytes as you receive them. Either holds one buffer, which grows only when a token doesn't fit.
- **Made for connections.** One parser or writer can handle many documents, as in JSON Lines. Input may be cut anywhere, sockets may be non-blocking, and memory use can be limited.
- **Lazy.** Strings and numbers are borrowed from the input, and decoded only when you ask.
- **Strict.** It follows RFC 8259, checks UTF-8, and refuses unpaired surrogates. Errors carry a byte offset.
- **No `unsafe`, and no dependencies** beyond Rattle's `std`.

There is no tree of values (DOM) and no mapping to structs.

## Usage

```rust
use rattlejson::{Event, Parser, StreamParser, Writer};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Walk JSON that is in memory.
    for event in Parser::from_text(r#"{"id": 7, "tags": ["a", "b"]}"#) {
        match event? {
            Event::Key(key) => println!("key {}", key.decode()),
            Event::Number(number) => println!("number {:?}", number.as_i64()),
            Event::String(text) => println!("string {}", text.decode()),
            _ => {}
        }
    }

    // Walk JSON as it arrives. Here a byte slice stands in for a file or a socket.
    let mut parser = StreamParser::new(&b"[1, 2, 3.5]"[..]);
    let mut sum = 0.0;
    while let Some(event) = parser.next_event()? {
        if let Event::Number(number) = event {
            sum += number.as_f64();
        }
    }
    println!("sum {}", sum);

    // Write JSON. The writer places commas, and refuses calls that would give a malformed document.
    let mut writer = Writer::new(Vec::new());
    writer.begin_object()?;
    writer.key("sum")?;
    writer.f64(sum)?;
    writer.end_object()?;
    println!("{}", String::from_utf8(writer.finish()?)?);
    Ok(())
}
```

### On a connection

```rust
use std::io::{Read, Write};
use rattlejson::{Event, StreamParser, Writer};

/// Answers each request, such as `{"id": 1, "method": "ping"}`, with `{"id":1,"ok":true}`.
fn serve(input: impl Read, output: impl Write) -> Result<(), Box<dyn std::error::Error>> {
    let mut parser = StreamParser::new(input)
        .with_many_documents()
        .with_max_depth(64)
        .with_max_buffer(1 << 20);
    let mut writer = Writer::new(output).with_many_documents();
    let mut id = None;
    let mut key_is_id = false;
    while let Some(event) = parser.next_event()? {
        match event {
            Event::Key(key) => {
                key_is_id = key.equals("id");
                // Only the message's own id counts, and not one further in.
                key_is_id &= parser.depth() == 1;
            }
            Event::Number(number) if key_is_id => {
                id = number.as_u64();
                key_is_id = false;
            }
            _ => key_is_id = false,
        }
        // Back at depth 0, a whole message has been read.
        if parser.depth() == 0 {
            writer.begin_object()?;
            writer.key("id")?;
            match id.take() {
                Some(id) => writer.u64(id)?,
                None => writer.null()?,
            }
            writer.key("ok")?;
            writer.bool(true)?;
            writer.end_object()?;
            writer.flush()?;
        }
    }
    Ok(())
}
```

- **Messages in frames,** as from a WebSocket: use a `Parser` for each. Creating one allocates nothing.
- **A blocking or non-blocking reader:** use one `StreamParser`. After a read error such as `WouldBlock`, you can ask again, and nothing is lost.
- **Async code or an event loop:** use one `PushParser`. Give it bytes with `push`, take events until `None`, and call `end` when the connection closes.
- **Peers that you don't trust:** set `with_max_depth` and `with_max_buffer`. Without the second, a string that never ends uses up the memory. Neither limits a whole message, which can hold any number of small tokens.

`Writer` gathers its output, so **call `flush` after each message, or `finish` at the end**.

| Also useful | |
|---|---|
| `skip_value()` | Skips the next value, whatever it is. Call it after a key that you don't need. |
| `skip_container()` | Skips the rest of the innermost open object or array |
| `Text::decode_into(&mut String)` | Reuses one buffer for many strings |
| `Text::as_str()` | Borrows a string that has no escapes |
| `Writer::event(&event)` | Copies an event, for filters that edit a document as it passes |
| `Writer::with_indent(n)` | Indents the output |
| `Writer::get_mut()` | Reaches the output, to empty a `Vec` between messages |

Events follow the input as it is read, so a syntax error can come after events that you have already handled. Duplicate keys are all reported.

## Performance

**simdjson is faster at almost everything.** [simdjson](https://github.com/simdjson/simdjson) is a C++ library that first classifies the whole input, 64 bytes at a time, with SIMD instructions. rattlejson uses SIMD for long strings and for numbers, but still finds one token after another, which limits it on small messages.

**Small messages,** like calls to a service, 139 bytes on average. Each figure is the nanoseconds for one message, so lower is better:

| | rattlejson | with rustc | simdjson |
|---|---:|---:|---:|
| Parse each message by itself | 295 | 395 | **169** |
| The same, and decode every string and number | 527 | 716 | **321** |
| Parse a whole connection: `StreamParser`, `iterate_many` | 320 | 468 | **129** |
| Parse segments of 1460 bytes as they come: `PushParser`, a buffer split at newlines | 313 | 347 | **198** |
| Write from plain values: `Writer`, `string_builder` | 155 | 121 | **73** |

**Large documents** of 16 MiB, in MiB of JSON per second, so higher is better:

| Document | | rattlejson | with rustc | simdjson On-Demand | simdjson DOM |
|---|---|---:|---:|---:|---:|
| `records`: small objects | Events | 532 | 329 | **931** | |
| | Decode | 285 | 187 | 473 | **608** |
| | Copy | 269 | 196 | | **342** |
| `numbers`: coordinate pairs | Events | 814 | 400 | **919** | |
| | Decode | 425 | 358 | 453 | **515** |
| | Copy | **428** | 299 | | 255 |
| `strings`: long text, some escapes | Events | 1707 | 1531 | **2512** | |
| | Decode | 719 | 662 | **1732** | 1573 |
| | Copy | **1304** | 1145 | | 749 |
| `nested`: towers of 64 arrays | Events | **148** | 91 | 96 | |
| | Decode | 114 | 88 | 88 | **146** |
| | Copy | 71 | 47 | | **116** |

`StreamParser` with a 64 KiB buffer reaches 462, 688, 1470 and 119 MiB/s on the four documents.

**Events** visits every value. **Decode** also decodes every string and converts every number to `f64`. **Copy** parses the document and writes it out again.

The two libraries don't do quite the same work:

- **Events checks more in rattlejson,** which validates every number and escape. On-Demand validates those only when it decodes them, so Decode is the fairer comparison.
- **Copy keeps numbers as they were in rattlejson.** simdjson builds a tree, and formats each number again.
- **`Writer` refuses calls that would give a malformed document,** and simdjson's `string_builder` doesn't.
- **simdjson can't pause inside a document.** It needs a whole one in memory, with 64 readable bytes after it. The benchmark gives it that for free, except in the segments row, where it copies them into a buffer. That row relies on one message per line.
- Every value is visited here. Neither library was measured at picking a few fields and skipping the rest, which On-Demand is designed for.

How it was measured:

- Median of three runs, each the best of 9 rounds, on one thread. AMD Ryzen 7 1800X, Ubuntu in WSL2 on Windows 10, December 23, 2026. Newer processors run AVX2 code at twice the width, which may favor simdjson more.
- rattlejson 0.1.1, Rattle at commit `3237c14`, with `o3` and without proofs. simdjson 5.5.0, with GCC 15.2, `-O3 -march=native`.
- **The rustc column isn't neutral.** The sources are in Rattle's Rust dialect, so rustc can compile them too, but they were tuned for Rattle's compiler. rustc is 1.99.0-nightly (2026-08-14) with link-time optimization and AVX2, as in [Checking without Rattle](#checking-without-rattle).
- **Rattle's figures depend on the program around the parser.** Adding a function to the benchmark once changed `numbers` by 20%, with the same library.
- The input is generated from a fixed seed, and comes from memory, so no figure includes a network. Both programs print a checksum of it, with the number of events and of decoded bytes, and these match.

Run it with:

```sh
bazel run //bench

# simdjson, cloned next to this folder
git clone --depth 1 --branch v5.5.0 https://github.com/simdjson/simdjson ../simdjson
mkdir -p build
g++ -std=c++20 -O3 -march=native -DNDEBUG -I ../simdjson/singleheader -o build/simdjson bench/simdjson/bench.cpp ../simdjson/singleheader/simdjson.cpp
build/simdjson
```

## Building

Rattle runs only on x86-64 Linux, and has to be [built from source](https://github.com/anthropics/rattle/blob/main/rattle/README.md#building-from-source), which took four and a half hours on 8 cores. On Windows, WSL2 works. Clone it next to this folder and build it, so that `../rattle/rattle/build/rattle` exists. Then:

```sh
bazel build //:rattlejson       # compile and prove, with Rattle's library the first time
bazel test //:rattlejson_test   # run the tests

# Compare with Python's json module on random and damaged documents.
bazel build //fuzz && python3 fuzz/compare.py bazel-bin/fuzz/fuzz
```

### Checking without Rattle

Any system with a nightly rustc can check the logic, though not that Rattle accepts the code. It has to be a nightly because `std::simd` is unstable in Rust. Rattle refuses the attribute that turns it on, so that is given here:

```sh
mkdir -p build
rustc +nightly --edition 2021 -Zcrate-attr='feature(portable_simd)' --test src/lib.rs -o build/tests && build/tests
```

The benchmark:

```sh
flags="--edition 2021 -C opt-level=3 -C codegen-units=1 -C panic=abort -C target-cpu=x86-64-v3"
rustc +nightly $flags -Zcrate-attr='feature(portable_simd)' --crate-type rlib --crate-name rattlejson --out-dir build src/lib.rs
rustc +nightly $flags -C lto=fat --extern rattlejson=build/librattlejson.rlib -o build/bench bench/src/main.rs
build/bench
```

## Status

| | 0.1.1 |
|---|---|
| Compiles with Rattle | Yes |
| Tests | Pass under Rattle and rustc, with the input cut up at many read and buffer sizes |
| Fuzzing | 300,000 documents, half of them damaged, gave the same results as Python's `json` |
| Safety proof | Passes: no undefined behavior, in the library or its tests |
| Correctness contracts | None. The crate is in the Rust dialect's `.rs` files, which can't state them. |

The proof doesn't say that the parser is correct, that it never panics or that it ends. Only the tests speak to that. It also trusts parts of Rattle, such as the translation of the Rust dialect, as [Rattle's threat model](https://github.com/anthropics/rattle/blob/main/rattle/docs/THREAT_MODEL.md) describes.

Rattle itself is an unmaintained research preview that isn't security audited, and its authors advise against production use. That applies here too.

## Contributing

[AGENTS.md](AGENTS.md) describes the layout, the checks and the rules, for people and coding agents alike.

## License

[MIT](LICENSE). Rattle is under the Apache License 2.0. This repository contains none of its code.
