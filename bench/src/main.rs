//! Measures rattlejson on generated documents, so that every run sees the same bytes.
//!
//! Each figure is the best of several rounds, in MiB of JSON per second.

use std::hint::black_box;
use std::time::Instant;

use rattlejson::{Event, Parser, StreamParser, Writer};

const TARGET: usize = 16 * 1024 * 1024;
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
    let mut text = String::new();
    let mut sum = 0.0;
    let mut length = 0;
    for event in Parser::new(input) {
        match event {
            Ok(Event::Key(value)) | Ok(Event::String(value)) => {
                text.clear();
                value.decode_into(&mut text);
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
}
