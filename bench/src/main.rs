//! Measures rattlejson on generated documents, so that every run sees the same bytes.
//!
//! Each figure is the best of several rounds, in MiB of JSON per second.

use std::hint::black_box;
use std::io::{self, Read};
use std::time::Instant;

use rattlejson::{Event, Parser, PushParser, StreamParser, Writer};

const TARGET: usize = 16 * 1024 * 1024;
/// What one TCP segment usually carries.
const CHUNK: usize = 1460;
const ROUNDS: usize = 9;

/// A small fixed generator (xorshift64).
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, limit: u64) -> u64 {
        self.next() % limit
    }
}

/// An array of small objects, like an API's response.
fn records(random: &mut Random) -> String {
    let mut out = String::from("[");
    let mut id = 0;
    while out.len() < TARGET {
        if id > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"id\":{},\"name\":\"user {}\",\"email\":\"user{}@example.com\",\"active\":{},\"score\":{}.{},\"tags\":[\"a{}\",\"b{}\"],\"parent\":null}}",
            id,
            random.below(100000),
            random.below(100000),
            random.below(2) == 0,
            random.below(1000),
            random.below(100),
            random.below(10),
            random.below(10),
        ));
        id += 1;
    }
    out.push(']');
    out
}

/// Pairs of coordinates, like GeoJSON.
fn numbers(random: &mut Random) -> String {
    let mut out = String::from("[");
    while out.len() < TARGET {
        if out.len() > 1 {
            out.push(',');
        }
        out.push_str(&format!(
            "[-{}.{:09},{}.{:09}]",
            random.below(180),
            random.below(1000000000),
            random.below(90),
            random.below(1000000000),
        ));
    }
    out.push(']');
    out
}

/// Paragraphs, with some escapes and some text that isn't ASCII.
fn strings(random: &mut Random) -> String {
    let words = ["lorem", "ipsum", "dolor", "sit", "amet", "consectetur", "sm\u{f6}rg\u{e5}s", "\\n", "\\\"quoted\\\""];
    let mut out = String::from("[");
    while out.len() < TARGET {
        if out.len() > 1 {
            out.push(',');
        }
        out.push('"');
        for _ in 0..40 {
            // The last three words are rarer.
            let pick = if random.below(12) == 0 { 6 + random.below(3) } else { random.below(6) };
            out.push_str(words[pick as usize]);
            out.push(' ');
        }
        out.push('"');
    }
    out.push(']');
    out
}

/// Many short, deep towers of arrays.
fn nested() -> String {
    let tower = "[".repeat(64) + &"]".repeat(64);
    let mut out = String::from("[");
    while out.len() < TARGET {
        if out.len() > 1 {
            out.push(',');
        }
        out.push_str(&tower);
    }
    out.push(']');
    out
}

/// Small messages, one per line, like calls to a service. Gives the text and each one's end.
fn messages(random: &mut Random) -> (String, Vec<usize>) {
    let mut out = String::new();
    let mut ends = Vec::new();
    while out.len() < TARGET {
        out.push_str(&format!(
            "{{\"id\":{},\"method\":\"orders.update\",\"params\":{{\"user\":\"user{}\",\"price\":{}.{:02},\"count\":{},\"open\":{},\"note\":null}},\"time\":17979{:08}}}\n",
            ends.len(),
            random.below(100000),
            random.below(1000),
            random.below(100),
            random.below(50),
            random.below(2) == 0,
            random.below(100000000),
        ));
        ends.push(out.len());
    }
    (out, ends)
}

/// Gives one segment at a time.
struct Segments<'a>(&'a [u8]);

impl<'a> Read for Segments<'a> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let count = CHUNK.min(self.0.len()).min(out.len());
        out[..count].copy_from_slice(&self.0[..count]);
        self.0 = &self.0[count..];
        Ok(count)
    }
}

/// A new parser for each message, as when each one comes in a frame of its own.
fn framed(input: &[u8], ends: &[usize]) -> usize {
    let mut count = 0;
    let mut start = 0;
    for &end in ends {
        count += events(&input[start..end]);
        start = end;
    }
    count
}

/// The same, and decodes every string and converts every number.
fn framed_decoded(input: &[u8], ends: &[usize]) -> usize {
    let mut text = String::new();
    let mut length = 0;
    let mut start = 0;
    for &end in ends {
        length += decode_with(&input[start..end], &mut text);
        start = end;
    }
    length
}

/// One parser that reads a whole connection.
fn connection(input: &[u8], _ends: &[usize]) -> usize {
    let mut parser = StreamParser::new(Segments(input)).with_many_documents();
    let mut count = 0;
    loop {
        match parser.next_event() {
            Ok(Some(_)) => count += 1,
            Ok(None) => return count,
            Err(_) => panic!("the benchmark's input is malformed"),
        }
    }
}

/// One parser that is handed each segment.
fn pushed(input: &[u8], _ends: &[usize]) -> usize {
    let mut parser = PushParser::new().with_many_documents();
    let mut count = 0;
    for segment in input.chunks(CHUNK) {
        parser.push(segment);
        loop {
            match parser.next_event() {
                Ok(Some(_)) => count += 1,
                Ok(None) => break,
                Err(_) => panic!("the benchmark's input is malformed"),
            }
        }
    }
    count
}

/// Writes messages of the same shape from plain values, and flushes after each.
fn written(_input: &[u8], ends: &[usize]) -> usize {
    let mut writer = Writer::new(Vec::new()).with_many_documents();
    let mut length = 0;
    for id in 0..ends.len() as u64 {
        if message(&mut writer, id).is_err() {
            panic!("the writer refused a message");
        }
        length += black_box(writer.get_ref()).len();
        writer.get_mut().clear();
    }
    length
}

fn message(writer: &mut Writer<Vec<u8>>, id: u64) -> io::Result<()> {
    writer.begin_object()?;
    writer.key("id")?;
    writer.u64(id)?;
    writer.key("method")?;
    writer.string("orders.update")?;
    writer.key("params")?;
    writer.begin_object()?;
    writer.key("user")?;
    writer.string("user12345")?;
    writer.key("price")?;
    writer.f64((id % 100000) as f64 / 100.0)?;
    writer.key("count")?;
    writer.u64(id % 50)?;
    writer.key("open")?;
    writer.bool(id % 2 == 0)?;
    writer.key("note")?;
    writer.null()?;
    writer.end_object()?;
    writer.key("time")?;
    writer.u64(1797900000000 + id)?;
    writer.end_object()?;
    writer.flush()
}

fn events(input: &[u8]) -> usize {
    let mut count = 0;
    for event in Parser::new(input) {
        if event.is_err() {
            panic!("the benchmark's input is malformed");
        }
        count += 1;
    }
    count
}

fn stream(input: &[u8]) -> usize {
    let mut parser = StreamParser::new(input);
    let mut count = 0;
    loop {
        match parser.next_event() {
            Ok(Some(_)) => count += 1,
            Ok(None) => return count,
            Err(_) => panic!("the benchmark's input is malformed"),
        }
    }
}

/// Also decodes every string and converts every number.
fn decode(input: &[u8]) -> usize {
    decode_with(input, &mut String::new())
}

fn decode_with(input: &[u8], text: &mut String) -> usize {
    let mut sum = 0.0;
    let mut length = 0;
    for event in Parser::new(input) {
        match event {
            Ok(Event::Key(value)) | Ok(Event::String(value)) => {
                text.clear();
                value.decode_into(text);
                length += text.len();
            }
            Ok(Event::Number(value)) => sum += value.as_f64(),
            Ok(_) => {}
            Err(_) => panic!("the benchmark's input is malformed"),
        }
    }
    black_box(sum);
    length
}

/// Parses, and writes every event back out.
fn copy(input: &[u8]) -> usize {
    let mut writer = Writer::new(Vec::with_capacity(input.len()));
    for event in Parser::new(input) {
        match event {
            Ok(event) => {
                if writer.event(&event).is_err() {
                    panic!("the writer refused an event");
                }
            }
            Err(_) => panic!("the benchmark's input is malformed"),
        }
    }
    match writer.finish() {
        Ok(out) => out.len(),
        Err(_) => panic!("the document isn't complete"),
    }
}

/// Mixes a document into a checksum, which `simdjson/bench.cpp` prints too.
fn checksum(input: &[u8], mut hash: u64) -> u64 {
    for &byte in input {
        hash = (hash ^ byte as u64).wrapping_mul(0x100_0000_01B3);
    }
    hash
}

/// The best time for one message, in nanoseconds.
fn per_message(input: &[u8], ends: &[usize], work: fn(&[u8], &[usize]) -> usize) -> f64 {
    let mut best = f64::INFINITY;
    for _ in 0..ROUNDS {
        let start = Instant::now();
        black_box(work(black_box(input), black_box(ends)));
        let seconds = start.elapsed().as_secs_f64();
        if seconds < best {
            best = seconds;
        }
    }
    best * 1e9 / ends.len() as f64
}

fn measure(input: &[u8], work: fn(&[u8]) -> usize) -> f64 {
    let mut best = f64::INFINITY;
    for _ in 0..ROUNDS {
        let start = Instant::now();
        black_box(work(black_box(input)));
        let seconds = start.elapsed().as_secs_f64();
        if seconds < best {
            best = seconds;
        }
    }
    input.len() as f64 / (1024.0 * 1024.0) / best
}

fn main() {
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let documents = [
        ("records", records(&mut random)),
        ("numbers", numbers(&mut random)),
        ("strings", strings(&mut random)),
        ("nested", nested()),
    ];

    println!("rattlejson {}, MiB/s, best of {}", rattlejson::VERSION, ROUNDS);
    println!();
    let (text, ends) = messages(&mut random);
    let lines = text.as_bytes();
    let mut hash = 0;
    let mut count = 0;
    let mut length = 0;
    for (_, text) in documents.iter() {
        hash = checksum(text.as_bytes(), hash);
        count += events(text.as_bytes());
        length += decode(text.as_bytes());
    }
    hash = checksum(lines, hash);
    count += framed(lines, &ends);
    length += framed_decoded(lines, &ends);
    println!("Check: input {:016x}, {} events, {} bytes of text", hash, count, length);
    println!();

    println!("| Document | Events | Stream | Decode | Copy |");
    println!("|---|---:|---:|---:|---:|");
    for (name, text) in documents.iter() {
        let input = text.as_bytes();
        println!(
            "| {} | {:.0} | {:.0} | {:.0} | {:.0} |",
            name,
            measure(input, events),
            measure(input, stream),
            measure(input, decode),
            measure(input, copy),
        );
    }

    println!();
    println!("Messages of {} bytes on average, ns per message", lines.len() / ends.len());
    println!();
    println!("| Framed | Framed, decoded | Connection | Pushed | Written |");
    println!("|---:|---:|---:|---:|---:|");
    println!(
        "| {:.0} | {:.0} | {:.0} | {:.0} | {:.0} |",
        per_message(lines, &ends, framed),
        per_message(lines, &ends, framed_decoded),
        per_message(lines, &ends, connection),
        per_message(lines, &ends, pushed),
        per_message(lines, &ends, written),
    );
}
