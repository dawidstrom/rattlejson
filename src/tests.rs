use std::io::{self, Read};

use crate::{Error, ErrorKind, Event, Parser, StreamError, StreamParser, Writer};

/// Gives at most `step` bytes per read, and is interrupted before each one.
struct Trickle<'a> {
    left: &'a [u8],
    step: usize,
    interrupted: bool,
}

impl<'a> Read for Trickle<'a> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.interrupted = !self.interrupted;
        if self.interrupted {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "again"));
        }
        let count = self.step.min(self.left.len()).min(out.len());
        out[..count].copy_from_slice(&self.left[..count]);
        self.left = &self.left[count..];
        Ok(count)
    }
}

fn show(event: &Event<'_>, out: &mut String) {
    match event {
        Event::BeginObject => out.push('{'),
        Event::EndObject => out.push('}'),
        Event::BeginArray => out.push('['),
        Event::EndArray => out.push(']'),
        Event::Key(text) => out.push_str(&format!("k<{}>", text.decode())),
        Event::String(text) => out.push_str(&format!("s<{}>", text.decode())),
        Event::Number(number) => out.push_str(&format!("n<{}>", number.as_str())),
        Event::Bool(value) => out.push_str(if *value { "T" } else { "F" }),
        Event::Null => out.push('0'),
    }
}

fn walk(input: &[u8]) -> (String, Option<Error>) {
    let mut out = String::new();
    let mut parser = Parser::new(input);
    loop {
        match parser.next_event() {
            Ok(Some(event)) => show(&event, &mut out),
            Ok(None) => return (out, None),
            Err(error) => return (out, Some(error)),
        }
    }
}

fn walk_stream(input: &[u8], step: usize, capacity: usize) -> (String, Option<Error>) {
    let mut out = String::new();
    let reader = Trickle { left: input, step, interrupted: false };
    let mut parser = StreamParser::with_capacity(capacity, reader);
    loop {
        match parser.next_event() {
            Ok(Some(event)) => show(&event, &mut out),
            Ok(None) => return (out, None),
            Err(StreamError::Syntax(error)) => return (out, Some(error)),
            Err(StreamError::Io(error)) => panic!("read failed: {}", error),
        }
    }
}

/// Every way of cutting up the input has to give the same events and the same error.
fn check(input: &[u8]) -> (String, Option<Error>) {
    let whole = walk(input);
    for step in 1..18 {
        assert_eq!(walk_stream(input, step, 1), whole);
        assert_eq!(walk_stream(input, step, 16), whole);
    }
    assert_eq!(walk_stream(input, usize::MAX, 65536), whole);
    whole
}

fn accepts(input: &str, events: &str) {
    let (seen, error) = check(input.as_bytes());
    assert_eq!(error, None);
    assert_eq!(seen, events);
}

fn refuses(input: &[u8], kind: ErrorKind, offset: usize) {
    let (_, error) = check(input);
    assert_eq!(error, Some(Error { kind, offset }));
}

#[test]
fn accepts_each_kind_of_value() {
    accepts("null", "0");
    accepts(" true ", "T");
    accepts("false\n", "F");
    accepts("\"\"", "s<>");
    accepts("[]", "[]");
    accepts("{}", "{}");
    accepts("[ ]", "[]");
    accepts("{ }", "{}");
    accepts("[1,[2,{}],{\"a\":[]}]", "[n<1>[n<2>{}]{k<a>[]}]");
    accepts(
        "{\"a\" : 1 , \"b\" : [ true , null ] , \"c\" : \"x\"}",
        "{k<a>n<1>k<b>[T0]k<c>s<x>}",
    );
}

#[test]
fn accepts_numbers() {
    for number in ["0", "-0", "10", "-12.5", "1e5", "1E+5", "0.5e-10", "123456789012345678901234567890"] {
        accepts(number, &format!("n<{}>", number));
    }
}

#[test]
fn converts_numbers() {
    let mut seen = Vec::new();
    for event in Parser::from_text("[-7,18446744073709551615,1.5,1e2]") {
        if let Ok(Event::Number(number)) = event {
            seen.push((number.as_i64(), number.as_u64(), number.as_f64()));
        }
    }
    assert_eq!(
        seen,
        vec![
            (Some(-7), None, -7.0),
            (None, Some(u64::MAX), 18446744073709551615.0),
            (None, None, 1.5),
            (None, None, 100.0),
        ]
    );
}

#[test]
fn decodes_strings() {
    accepts(r#""a\"\\\/\b\f\n\r\tz""#, "s<a\"\\/\u{8}\u{c}\n\r\tz>");
    accepts(r#""\u0041\u00e9\u20AC\ud83d\ude00!""#, "s<A\u{e9}\u{20ac}\u{1f600}!>");
    accepts("\"h\u{e9}llo w\u{f6}rld, a longer \u{1f600} string\"", "s<h\u{e9}llo w\u{f6}rld, a longer \u{1f600} string>");
    accepts("{\"k\\u0065y\":1}", "{k<key>n<1>}");
}

#[test]
fn finds_a_quote_at_every_alignment() {
    for length in 0..40 {
        let text = "x".repeat(length);
        accepts(&format!("[\"{}\",\"{}\\n\"]", text, text), &format!("[s<{}>s<{}\n>]", text, text));
    }
}

#[test]
fn refuses_malformed_input() {
    refuses(b"", ErrorKind::UnexpectedEnd, 0);
    refuses(b"  ", ErrorKind::UnexpectedEnd, 2);
    refuses(b"[1", ErrorKind::UnexpectedEnd, 2);
    refuses(b"[1,]", ErrorKind::UnexpectedByte, 3);
    refuses(b"[,1]", ErrorKind::UnexpectedByte, 1);
    refuses(b"[1 2]", ErrorKind::UnexpectedByte, 3);
    refuses(b"[1}", ErrorKind::UnexpectedByte, 2);
    refuses(b"{\"a\"}", ErrorKind::UnexpectedByte, 4);
    refuses(b"{\"a\":1,}", ErrorKind::UnexpectedByte, 7);
    refuses(b"{1:2}", ErrorKind::UnexpectedByte, 1);
    refuses(b"]", ErrorKind::UnexpectedByte, 0);
    refuses(b"tru", ErrorKind::UnexpectedEnd, 3);
    refuses(b"trux", ErrorKind::UnexpectedByte, 3);
    refuses(b"1 2", ErrorKind::TrailingData, 2);
}

#[test]
fn refuses_malformed_numbers() {
    refuses(b"01", ErrorKind::InvalidNumber, 1);
    refuses(b"-", ErrorKind::UnexpectedEnd, 1);
    refuses(b"-a", ErrorKind::InvalidNumber, 1);
    refuses(b"1.", ErrorKind::UnexpectedEnd, 2);
    refuses(b"[1.]", ErrorKind::InvalidNumber, 3);
    refuses(b"[1e+]", ErrorKind::InvalidNumber, 4);
    refuses(b"+1", ErrorKind::UnexpectedByte, 0);
}

#[test]
fn refuses_malformed_strings() {
    refuses(b"\"abc", ErrorKind::UnexpectedEnd, 4);
    refuses(b"\"a\\", ErrorKind::UnexpectedEnd, 3);
    refuses(b"\"a\\x\"", ErrorKind::InvalidEscape, 2);
    refuses(b"\"\\u12g4\"", ErrorKind::InvalidEscape, 1);
    refuses(b"\"\\ud800\"", ErrorKind::InvalidEscape, 1);
    refuses(b"\"\\ud800\\u0041\"", ErrorKind::InvalidEscape, 1);
    refuses(b"\"\\udc00\"", ErrorKind::InvalidEscape, 1);
    refuses(b"\"a\nb\"", ErrorKind::ControlCharacter, 2);
    refuses(b"\"0123456789\x00\"", ErrorKind::ControlCharacter, 11);
    refuses(b"\"ab\xff\"", ErrorKind::InvalidUtf8, 3);
    refuses(b"\"0123456789\xc3\"", ErrorKind::InvalidUtf8, 11);
}

#[test]
fn survives_deep_nesting() {
    let depth = 200_000;
    let input = "[".repeat(depth) + &"]".repeat(depth);
    let mut count = 0;
    for event in Parser::from_text(&input) {
        assert!(event.is_ok());
        count += 1;
    }
    assert_eq!(count, 2 * depth);
}

#[test]
fn limits_depth() {
    let error = Parser::from_text("[[[]]]").with_max_depth(2).last();
    assert!(matches!(error, Some(Err(Error { kind: ErrorKind::TooDeep, offset: 2 }))));
    assert!(Parser::from_text("[[],[]]").with_max_depth(2).all(|event| event.is_ok()));
}

#[test]
fn stops_after_an_error() {
    let mut parser = Parser::from_text("[1,]");
    assert_eq!(parser.by_ref().count(), 3);
    assert!(matches!(parser.next_event(), Ok(None)));
}

#[test]
fn skips_containers() {
    let input = "{\"skip\":{\"a\":[1,{\"b\":2}]},\"keep\":3}";
    let mut parser = StreamParser::with_capacity(4, input.as_bytes());
    let mut found = None;
    while let Some(event) = parser.next_event().unwrap() {
        if let Event::BeginObject = event {
            if parser.depth() == 2 {
                parser.skip_container().unwrap();
            }
        } else if let Event::Number(number) = event {
            found = number.as_i64();
        }
    }
    assert_eq!(found, Some(3));
}

#[test]
fn writes_documents() {
    let mut writer = Writer::new(Vec::new());
    writer.begin_object().unwrap();
    writer.key("a\"b").unwrap();
    writer.begin_array().unwrap();
    writer.i64(-1).unwrap();
    writer.u64(2).unwrap();
    writer.f64(0.5).unwrap();
    writer.bool(true).unwrap();
    writer.null().unwrap();
    writer.string("\u{1}\n\\\u{e9}").unwrap();
    writer.end_array().unwrap();
    writer.key("c").unwrap();
    writer.begin_object().unwrap();
    writer.end_object().unwrap();
    writer.end_object().unwrap();
    let written = String::from_utf8(writer.finish().unwrap()).unwrap();
    assert_eq!(written, "{\"a\\\"b\":[-1,2,0.5,true,null,\"\\u0001\\n\\\\\u{e9}\"],\"c\":{}}");
}

#[test]
fn writes_floats() {
    let values = [0.0, -0.0, 2.0, 0.1, -1.5e300, 5e-324, 1.7976931348623157e308];
    let mut writer = Writer::new(Vec::new());
    writer.begin_array().unwrap();
    for value in values {
        writer.f64(value).unwrap();
    }
    writer.end_array().unwrap();
    let written = String::from_utf8(writer.finish().unwrap()).unwrap();
    assert!(written.starts_with("[0.0,-0.0,2.0,0.1,-1.5e300,"));

    let mut read = Vec::new();
    for event in Parser::from_text(&written) {
        if let Event::Number(number) = event.unwrap() {
            read.push(number.as_f64());
        }
    }
    assert_eq!(read, values.to_vec());
}

#[test]
fn refuses_to_write_malformed_documents() {
    let mut writer = Writer::new(Vec::new());
    assert!(writer.key("a").is_err());
    assert!(writer.f64(f64::NAN).is_err());
    writer.begin_object().unwrap();
    assert!(writer.null().is_err());
    assert!(writer.end_array().is_err());
    writer.key("a").unwrap();
    assert!(writer.end_object().is_err());
    writer.null().unwrap();
    assert!(writer.finish().is_err());
}

#[test]
fn copies_events() {
    let input = "{\"a\\n\":[1.50,\"\\u0041\",{}],\"b\":[[],null,true]}";
    let mut writer = Writer::new(Vec::new());
    for event in Parser::from_text(input) {
        writer.event(&event.unwrap()).unwrap();
    }
    assert_eq!(writer.finish().unwrap(), input.as_bytes());
}
