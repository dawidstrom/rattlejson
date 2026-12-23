use std::io::{self, Read};

use crate::{Error, ErrorKind, Event, Parser, PushParser, StreamError, StreamParser, Writer};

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

fn walk_push(input: &[u8], step: usize) -> (String, Option<Error>) {
    let mut out = String::new();
    let mut parser = PushParser::new();
    let mut at = 0;
    loop {
        if at < input.len() {
            let next = at.saturating_add(step).min(input.len());
            parser.push(&input[at..next]);
            at = next;
        } else {
            parser.end();
        }
        loop {
            match parser.next_event() {
                Ok(Some(event)) => show(&event, &mut out),
                Ok(None) => break,
                Err(error) => return (out, Some(error)),
            }
        }
        if parser.is_ended() {
            return (out, None);
        }
    }
}

/// Every way of cutting up the input has to give the same events and the same error.
fn check(input: &[u8]) -> (String, Option<Error>) {
    let whole = walk(input);
    for step in 1..18 {
        assert_eq!(walk_stream(input, step, 1), whole);
        assert_eq!(walk_stream(input, step, 16), whole);
        assert_eq!(walk_push(input, step), whole);
    }
    assert_eq!(walk_stream(input, usize::MAX, 65536), whole);
    assert_eq!(walk_push(input, usize::MAX), whole);

    // `StreamParser` reads short input and the end of any a token at a time, so also put more after it.
    let mut longer = input.to_vec();
    longer.extend_from_slice(&[b' '; 50]);
    let whole_longer = walk(&longer);
    assert_eq!(walk_stream(&longer, usize::MAX, 65536), whole_longer);
    assert_eq!(walk_stream(&longer, 40, 64), whole_longer);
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

#[test]
fn tracks_mixed_nesting() {
    // Crosses the 64 and 128 levels at which the stack of containers moves to another word.
    let mut input = String::new();
    let mut close = String::new();
    for level in 0..200 {
        if level % 3 == 0 {
            input.push_str("{\"k\":");
            close.insert(0, '}');
        } else {
            input.push('[');
            close.insert(0, ']');
        }
    }
    input.push('1');
    input.push_str(&close);
    assert_eq!(check(input.as_bytes()).1, None);
    let mut writer = Writer::new(Vec::new());
    for event in Parser::from_text(&input) {
        writer.event(&event.unwrap()).unwrap();
    }
    assert_eq!(writer.finish().unwrap(), input.as_bytes());

    for level in [1, 63, 64, 65, 128, 129, 200] {
        let at = input.len() - level;
        let mut wrong = input.clone().into_bytes();
        wrong[at] = if wrong[at] == b'}' { b']' } else { b'}' };
        refuses(&wrong, ErrorKind::UnexpectedByte, at);
    }
}

#[test]
fn converts_floats_like_std() {
    let texts = [
        "0", "-0", "-0.0", "0e5", "1", "0.1", "-179.123456789", "9007199254740992", "9007199254740993",
        "9007199254740993.0", "1e22", "1e23", "1e-22", "1e-23", "123456789e22", "1.5E+3", "2.5e-3", "1e400",
        "1e-400", "1e0000000001", "1e99999999999", "0.0000000000000001", "999999999999999999", "9999999999999999999",
        "0.30000000000000004", "1.7976931348623157e308", "4.9e-324",
    ];
    for text in texts {
        match Parser::from_text(text).next() {
            Some(Ok(Event::Number(number))) => {
                assert_eq!(number.as_f64().to_bits(), text.parse::<f64>().unwrap().to_bits());
            }
            _ => panic!("{} should be a number", text),
        }
    }
}

#[test]
fn converts_integers_at_their_limits() {
    let texts = [
        "0", "-0", "-1", "999999999999999999", "-99999999999999999", "9223372036854775807", "9223372036854775808",
        "-9223372036854775808", "-9223372036854775809", "9999999999999999999", "18446744073709551615",
        "18446744073709551616",
    ];
    for text in texts {
        match Parser::from_text(text).next() {
            Some(Ok(Event::Number(number))) => {
                assert_eq!(number.as_i64(), text.parse::<i64>().ok());
                assert_eq!(number.as_u64(), text.parse::<u64>().ok());
            }
            _ => panic!("{} should be a number", text),
        }
    }
}

#[test]
fn walks_many_documents() {
    for input in ["{\"a\":1}\n[2]\n\n3 \"x\"\n", "{\"a\":1}[2]3\"x\""] {
        for step in 1..10 {
            let reader = Trickle { left: input.as_bytes(), step, interrupted: false };
            let mut parser = StreamParser::with_capacity(1, reader).with_many_documents();
            let mut out = String::new();
            while let Some(event) = parser.next_event().unwrap() {
                show(&event, &mut out);
                if parser.depth() == 0 {
                    out.push(';');
                }
            }
            assert_eq!(out, "{k<a>n<1>};[n<2>];n<3>;s<x>;");
        }
        assert_eq!(Parser::from_text(input).with_many_documents().filter(|event| event.is_ok()).count(), 9);
    }
    for input in ["", " \n"] {
        assert!(Parser::from_text(input).with_many_documents().next().is_none());
    }
    let error = Parser::from_text("1\n[2").with_many_documents().last();
    assert!(matches!(error, Some(Err(Error { kind: ErrorKind::UnexpectedEnd, offset: 4 }))));
    let error = Parser::from_text("1,2").with_many_documents().last();
    assert!(matches!(error, Some(Err(Error { kind: ErrorKind::UnexpectedByte, offset: 1 }))));
}

/// Gives one document, and then fails the test if it is read again.
struct Live<'a>(&'a [u8]);

impl<'a> Read for Live<'a> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        assert!(!self.0.is_empty(), "read past the end of a whole document");
        let count = self.0.len().min(out.len());
        out[..count].copy_from_slice(&self.0[..count]);
        self.0 = &self.0[count..];
        Ok(count)
    }
}

#[test]
fn gives_a_document_without_waiting_for_the_next() {
    let mut parser = StreamParser::new(Live(b"{\"a\":[1]}")).with_many_documents();
    let mut count = 0;
    loop {
        assert!(parser.next_event().unwrap().is_some());
        count += 1;
        if parser.depth() == 0 {
            break;
        }
    }
    assert_eq!(count, 6);
}

#[test]
fn skips_values() {
    let input = "{\"a\":{\"x\":[1,{}]},\"b\":7,\"a\":[],\"b\":8,\"a\":\"s\"}";
    let mut slice = Parser::from_text(input);
    let mut stream = StreamParser::with_capacity(1, input.as_bytes());
    let mut seen = Vec::new();
    while let Some(event) = slice.next_event().unwrap() {
        match event {
            Event::Key(key) if key.equals("a") => slice.skip_value().unwrap(),
            Event::Number(number) => seen.push(number.as_i64()),
            _ => {}
        }
    }
    loop {
        let skip = match stream.next_event().unwrap() {
            Some(Event::Key(key)) => key.equals("a"),
            Some(Event::Number(number)) => {
                seen.push(number.as_i64());
                false
            }
            Some(_) => false,
            None => break,
        };
        if skip {
            stream.skip_value().unwrap();
        }
    }
    assert_eq!(seen, vec![Some(7), Some(8), Some(7), Some(8)]);
}

#[test]
fn writes_indented_documents() {
    let mut writer = Writer::new(Vec::new()).with_indent(2);
    for event in Parser::from_text("{\"a\":[1,{\"b\":null}],\"c\":[],\"d\":{}}") {
        writer.event(&event.unwrap()).unwrap();
    }
    let written = String::from_utf8(writer.finish().unwrap()).unwrap();
    let expected = "{\n  \"a\": [\n    1,\n    {\n      \"b\": null\n    }\n  ],\n  \"c\": [],\n  \"d\": {}\n}";
    assert_eq!(written, expected);
}

#[test]
fn writes_many_documents() {
    let mut writer = Writer::new(Vec::new()).with_many_documents();
    writer.i64(i64::MIN).unwrap();
    writer.begin_array().unwrap();
    writer.u64(u64::MAX).unwrap();
    writer.i64(0).unwrap();
    writer.end_array().unwrap();
    assert_eq!(writer.finish().unwrap(), b"-9223372036854775808\n[18446744073709551615,0]\n");

    assert_eq!(Writer::new(Vec::new()).with_many_documents().finish().unwrap(), b"");
    let mut writer = Writer::new(Vec::new()).with_many_documents();
    writer.begin_object().unwrap();
    writer.key("a").unwrap();
    assert!(writer.finish().is_err());
}

/// Keeps what it was given, in a place that the test can see.
struct Shared<'a>(&'a std::cell::RefCell<Vec<u8>>);

impl<'a> io::Write for Shared<'a> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn flushes_on_request() {
    let seen = std::cell::RefCell::new(Vec::new());
    let mut writer = Writer::new(Shared(&seen));
    writer.begin_array().unwrap();
    writer.i64(1).unwrap();
    writer.flush().unwrap();
    assert_eq!(*seen.borrow(), b"[1");
    writer.end_array().unwrap();
    writer.finish().unwrap();
    assert_eq!(*seen.borrow(), b"[1]");
}

#[test]
fn writes_long_and_escaped_strings() {
    // Sizes around the writer's buffer, with an escape at the end of each.
    for length in [0, 1, 7, 8, 9, 16370, 16383, 16384, 16385, 50000] {
        let text = "y".repeat(length) + "\"\u{1f}\t" + &"z".repeat(length % 13);
        let mut writer = Writer::new(Vec::new());
        writer.begin_array().unwrap();
        writer.string(&text).unwrap();
        writer.string(&text).unwrap();
        writer.end_array().unwrap();
        let written = writer.finish().unwrap();
        let mut count = 0;
        for event in Parser::new(&written) {
            if let Event::String(read) = event.unwrap() {
                assert_eq!(read.decode(), text);
                count += 1;
            }
        }
        assert_eq!(count, 2);
    }
}

/// A socket that has nothing to read before every byte.
struct Sleepy<'a> {
    left: &'a [u8],
    ready: bool,
}

impl<'a> Read for Sleepy<'a> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.ready = !self.ready;
        if !self.ready {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "later"));
        }
        let count = 1.min(self.left.len());
        out[..count].copy_from_slice(&self.left[..count]);
        self.left = &self.left[count..];
        Ok(count)
    }
}

#[test]
fn resumes_after_a_read_error() {
    let input = b"{\"key\":[12.5,\"a\\u0041b\",true]} ";
    let mut parser = StreamParser::with_capacity(2, Sleepy { left: input, ready: true });
    let mut out = String::new();
    let mut waits = 0;
    loop {
        match parser.next_event() {
            Ok(Some(event)) => show(&event, &mut out),
            Ok(None) => break,
            Err(StreamError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => waits += 1,
            Err(error) => panic!("{}", error),
        }
    }
    assert_eq!(out, "{k<key>[n<12.5>s<aAb>T]}");
    assert_eq!(waits, input.len() + 1);
}

#[test]
fn limits_the_buffer() {
    let long = "[1,\"".to_string() + &"x".repeat(100) + "\"]";
    let too_long = Some(Error { kind: ErrorKind::TooLong, offset: 3 });
    for (limit, expected) in [(50, too_long), (102, None)] {
        let mut stream = StreamParser::with_capacity(4, long.as_bytes()).with_max_buffer(limit);
        let error = loop {
            match stream.next_event() {
                Ok(Some(_)) => {}
                Ok(None) => break None,
                Err(StreamError::Syntax(error)) => break Some(error),
                Err(error) => panic!("{}", error),
            }
        };
        assert_eq!(error, expected);

        let mut push = PushParser::new().with_max_buffer(limit);
        let mut error = None;
        for byte in long.as_bytes() {
            push.push(&[*byte]);
            loop {
                match push.next_event() {
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(found) => error = Some(found),
                }
            }
        }
        assert_eq!(error, expected);
    }
}

#[test]
fn reuses_a_writer_for_messages() {
    let mut writer = Writer::new(Vec::new()).with_many_documents();
    for id in 0..3 {
        writer.begin_array().unwrap();
        writer.u64(id).unwrap();
        writer.end_array().unwrap();
        writer.flush().unwrap();
        assert_eq!(*writer.get_ref(), format!("[{}]\n", id).into_bytes());
        writer.get_mut().clear();
    }
}

/// A small fixed generator (xorshift64).
fn random(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

#[test]
fn writes_numbers_like_std() {
    let mut state = 0x9E37_79B9_7F4A_7C15;
    let mut floats = vec![
        0.001, 0.0009999, 0.000001, 0.1, 0.3, 1.0, 1.5, 100.0, 123.456789, 0.1234567, 999999999.0, 999999999.999999,
        1000000000.0, 0.30000000000000004, 1e15, 1e16, 1e-5, 1e-7, 2.5, 4503599627.370497, 0.0, -0.0,
    ];
    for _ in 0..20000 {
        let size = random(&mut state) % 1_000_000_000_000_000;
        let places = [1e0, 1e1, 1e2, 1e3, 1e6, 1e7, 1e9][(random(&mut state) % 7) as usize];
        let near = size as f64 / places;
        floats.push(near);
        // The neighbours of a short decimal need more digits.
        floats.push(f64::from_bits(near.to_bits() + 1));
        floats.push((size % 100000) as f64 / 100.0);
        let any = f64::from_bits(random(&mut state));
        if any.is_finite() {
            floats.push(any);
        }
    }
    for value in floats {
        for value in [value, -value] {
            let mut writer = Writer::new(Vec::new());
            // The first value of a document takes another path than the rest.
            writer.begin_array().unwrap();
            writer.f64(value).unwrap();
            writer.f64(value).unwrap();
            writer.end_array().unwrap();
            assert_eq!(writer.finish().unwrap(), format!("[{:?},{:?}]", value, value).into_bytes());
            let mut alone = Writer::new(Vec::new());
            alone.f64(value).unwrap();
            assert_eq!(alone.finish().unwrap(), format!("{:?}", value).into_bytes());
        }
    }

    let mut power = 1u64;
    for _ in 0..20 {
        for value in [power - 1, power, power + 1, u64::MAX, random(&mut state)] {
            let mut writer = Writer::new(Vec::new());
            writer.u64(value).unwrap();
            assert_eq!(writer.finish().unwrap(), format!("{}", value).into_bytes());
            let mut writer = Writer::new(Vec::new());
            writer.i64(value as i64).unwrap();
            assert_eq!(writer.finish().unwrap(), format!("{}", value as i64).into_bytes());
        }
        power = power.wrapping_mul(10).max(1);
    }
}

#[test]
fn fills_its_room_exactly() {
    // Text that escapes to six times its size, at every length near the sizes that the writer treats
    // apart, compact and with deep indentation.
    let lengths = (0..40).chain(1016..1033).chain(16376..16393);
    for length in lengths {
        for text in ["\u{1}".repeat(length), "x".repeat(length)] {
            for spaces in [None, Some(0), Some(300)] {
                let mut writer = Writer::new(Vec::new());
                if let Some(spaces) = spaces {
                    writer = writer.with_indent(spaces);
                }
                writer.begin_array().unwrap();
                writer.begin_object().unwrap();
                writer.key(&text).unwrap();
                writer.string(&text).unwrap();
                writer.end_object().unwrap();
                writer.u64(u64::MAX).unwrap();
                writer.f64(-1.7976931348623157e308).unwrap();
                writer.end_array().unwrap();
                let written = writer.finish().unwrap();

                let mut again = Writer::new(Vec::new());
                if let Some(spaces) = spaces {
                    again = again.with_indent(spaces);
                }
                let mut same = 0;
                for event in Parser::new(&written) {
                    let event = event.unwrap();
                    if let Event::Key(read) | Event::String(read) = event {
                        same += read.equals(&text) as usize;
                    }
                    again.event(&event).unwrap();
                }
                assert_eq!(same, 2);
                assert!(again.finish().unwrap() == written);
            }
        }
    }
}

#[test]
fn reads_strings_around_the_block_sizes() {
    // One odd piece at every place in text of every length that the scanners treat apart.
    for length in (0..75).chain(126..131) {
        for at in 0..length + 1 {
            let (before, after) = ("x".repeat(at), "y".repeat(length - at));
            for (raw, decoded) in [("\u{e5}", "\u{e5}"), ("\\\"", "\""), ("\\\\", "\\"), ("\\u00e5", "\u{e5}")] {
                // What follows the string has bytes that must not count as part of it.
                let input = format!("[\"{}{}{}\",\"\u{e5}\\n\"]", before, raw, after);
                let text = format!("{}{}{}", before, decoded, after);
                for event in [Parser::new(input.as_bytes()).nth(1), Parser::from_text(&input).nth(1)] {
                    let Some(Ok(Event::String(read))) = event else { panic!("no string in {}", input) };
                    assert_eq!(read.decode(), text);
                    assert_eq!(read.as_str().is_none(), raw.starts_with('\\'));
                }

                let mut writer = Writer::new(Vec::new());
                writer.string(&text).unwrap();
                let written = writer.finish().unwrap();
                let short = if raw == "\\u00e5" { "\u{e5}" } else { raw };
                assert_eq!(written, format!("\"{}{}{}\"", before, short, after).into_bytes());
            }

            let mut input = format!("[\"{}?{}\"]", before, after).into_bytes();
            for (byte, kind) in [(0x1F, ErrorKind::ControlCharacter), (0xFF, ErrorKind::InvalidUtf8)] {
                input[2 + at] = byte;
                let Some(Err(error)) = Parser::new(&input).last() else { panic!("no error at {}", at) };
                assert_eq!(error, Error { kind, offset: 2 + at });
            }
        }
    }
}

#[test]
fn reads_numbers_around_the_block_size() {
    let digits = "12345678901234567890";
    for whole in 1..digits.len() + 1 {
        for fraction in 0..digits.len() + 1 {
            for sign in ["", "-"] {
                for exponent in ["", "e3", "E-12"] {
                    let point = if fraction > 0 { "." } else { "" };
                    let text = format!("{}{}{}{}{}", sign, &digits[..whole], point, &digits[..fraction], exponent);
                    for (input, place) in [(text.clone(), 0), (format!("[{},\"0000000000000000\"]", text), 1)] {
                        let Some(Ok(Event::Number(number))) = Parser::from_text(&input).nth(place) else {
                            panic!("no number in {}", input)
                        };
                        assert_eq!(number.as_str(), text);
                        assert_eq!(number.is_integer(), fraction == 0 && exponent.is_empty());
                        assert_eq!(number.as_f64(), text.parse::<f64>().unwrap());
                        assert_eq!(number.as_i64(), text.parse::<i64>().ok());
                        assert_eq!(number.as_u64(), text.parse::<u64>().ok());
                    }
                }
            }
        }
    }
    for (input, offset) in [("[01,111111111111111]", 2), ("[1.,111111111111111]", 3), ("[-,1111111111111111]", 2)] {
        refuses(input.as_bytes(), ErrorKind::InvalidNumber, offset);
    }
}

#[test]
fn writes_integers_of_every_length() {
    let mut power = 1u64;
    loop {
        for value in [power - 1, power, power + 1, power.wrapping_mul(9), power / 3 * 2] {
            let mut writer = Writer::new(Vec::new());
            writer.u64(value).unwrap();
            assert_eq!(writer.finish().unwrap(), format!("{}", value).into_bytes());
        }
        match power.checked_mul(10) {
            Some(next) => power = next,
            None => break,
        }
    }
}

#[test]
fn writes_short_text_of_every_length() {
    // With nothing to escape, and with each kind of escape at every place.
    let stops = [("", ""), ("\"", "\\\""), ("\\", "\\\\"), ("\n", "\\n"), ("\u{1f}", "\\u001f"), ("\u{e9}", "\u{e9}")];
    for length in 0..70 {
        for (stop, escaped) in stops {
            for place in 0..length + 1 {
                let start = "a!#[]~ ".repeat(10)[..place].to_string();
                let end = "z".repeat(length - place);
                let text = format!("{}{}{}", start, stop, end);
                let right = format!("{}{}{}", start, escaped, end);
                let mut writer = Writer::new(Vec::new());
                writer.begin_array().unwrap();
                writer.string(&text).unwrap();
                writer.string(&text).unwrap();
                writer.begin_object().unwrap();
                writer.key(&text).unwrap();
                writer.string(&text).unwrap();
                writer.key(&text).unwrap();
                writer.null().unwrap();
                writer.end_object().unwrap();
                writer.end_array().unwrap();
                let written = writer.finish().unwrap();
                let whole = format!("[\"{0}\",\"{0}\",{{\"{0}\":\"{0}\",\"{0}\":null}}]", right);
                assert_eq!(written, whole.into_bytes());

                let mut again = Writer::new(Vec::new());
                for event in Parser::new(&written) {
                    again.event(&event.unwrap()).unwrap();
                }
                assert_eq!(again.finish().unwrap(), written);
                if stop.is_empty() {
                    break;
                }
            }
        }
    }
}

/// Takes note of the largest piece that it is given.
struct Largest {
    all: Vec<u8>,
    piece: usize,
}

impl io::Write for Largest {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.piece = self.piece.max(bytes.len());
        self.all.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn passes_on_a_full_buffer() {
    // Each start moves the values by a byte, so that every kind of them meets the end of the buffer.
    for start in 0..40 {
        let mut writer = Writer::new(Largest { all: Vec::new(), piece: 0 });
        let mut right = String::from("[");
        writer.begin_array().unwrap();
        let first = "x".repeat(start);
        writer.string(&first).unwrap();
        right.push_str(&format!("\"{}\"", first));
        for i in 0..2000i64 {
            writer.begin_object().unwrap();
            writer.key("k").unwrap();
            writer.i64(-i).unwrap();
            writer.key("a longer key").unwrap();
            writer.f64(i as f64 + 0.5).unwrap();
            writer.end_object().unwrap();
            writer.begin_array().unwrap();
            writer.end_array().unwrap();
            writer.bool(i % 2 == 0).unwrap();
            writer.u64(u64::MAX).unwrap();
            right.push_str(&format!(
                ",{{\"k\":{},\"a longer key\":{}.5}},[],{},18446744073709551615",
                -i,
                i,
                i % 2 == 0,
            ));
        }
        writer.end_array().unwrap();
        right.push(']');
        let out = writer.finish().unwrap();
        assert!(out.all == right.into_bytes());
        assert!(out.piece < 17 * 1024);
    }
}

#[test]
fn refuses_misplaced_calls_after_the_first_value() {
    type Call = fn(&mut Writer<Vec<u8>>) -> io::Result<()>;
    let values: [Call; 8] = [
        |w| w.string("a"),
        |w| w.i64(-1),
        |w| w.u64(1),
        |w| w.f64(1.5),
        |w| w.bool(true),
        |w| w.null(),
        |w| w.begin_array(),
        |w| w.begin_object(),
    ];
    let mut writer = Writer::new(Vec::new());
    writer.begin_array().unwrap();
    writer.u64(1).unwrap();
    assert!(writer.key("a").is_err());
    assert!(writer.end_object().is_err());
    assert!(writer.f64(f64::NAN).is_err());
    assert!(writer.f64(f64::INFINITY).is_err());
    writer.begin_object().unwrap();
    for value in values {
        assert!(value(&mut writer).is_err());
    }
    writer.key("a").unwrap();
    assert!(writer.key("b").is_err());
    assert!(writer.end_object().is_err());
    writer.null().unwrap();
    for value in values {
        assert!(value(&mut writer).is_err());
    }
    writer.end_object().unwrap();
    writer.end_array().unwrap();
    for value in values {
        assert!(value(&mut writer).is_err());
    }
    assert_eq!(writer.finish().unwrap(), b"[1,{\"a\":null}]");
}

#[test]
fn reads_any_byte_in_a_short_string() {
    for size in [1, 7, 15, 16, 17, 31, 33] {
        for at in 0..size {
            for byte in 0..=255u8 {
                if byte == b'\\' && at == size - 1 {
                    // This escapes the closing quote.
                    continue;
                }
                let mut text = vec![b'x'; size];
                text[at] = byte;
                let mut input = b"[\"".to_vec();
                input.extend_from_slice(&text);
                input.extend_from_slice(b"\",1]");
                // Only one kind of byte may be here by itself, but a quote ends the string early.
                let good = byte >= 0x20 && byte < 0x80 && byte != b'"' && byte != b'\\';
                let mut parser = Parser::new(&input);
                parser.next_event().unwrap();
                match parser.next_event() {
                    Ok(Some(Event::String(read))) => {
                        assert_eq!(read.raw(), if good { &text[..] } else { &text[..at] });
                        assert!(good || byte == b'"');
                    }
                    Err(error) => {
                        assert!(!good && byte != b'"');
                        let kind = match byte {
                            b'\\' => ErrorKind::InvalidEscape,
                            0..=0x1F => ErrorKind::ControlCharacter,
                            _ => ErrorKind::InvalidUtf8,
                        };
                        assert_eq!((error.kind, error.offset), (kind, 2 + at));
                    }
                    _ => panic!("no string at {} of {}", at, size),
                }
            }
        }
    }
}

#[test]
fn skips_whitespace_of_every_length() {
    for length in 0..40 {
        for odd in ["", "\n", "\t", "\r", "\r\n\t"] {
            let space = " ".repeat(length / 2) + odd + &" ".repeat(length - length / 2);
            let input = format!("{0}[{0}1{0},{0}{{{0}\"k\"{0}:{0}null{0}}}{0}]{0}", space);
            let (events, error) = check(input.as_bytes());
            assert_eq!((events, error), check(b"[1,{\"k\":null}]"));
            // Other control characters aren't whitespace.
            let bad = format!("[{}\u{b}1]", space);
            refuses(bad.as_bytes(), ErrorKind::UnexpectedByte, 1 + space.len());
        }
    }
}

#[test]
fn keeps_its_place_among_tokens_found_ahead() {
    // More tokens than are found at once, of every kind, close together and far apart.
    let item = "{\"id\":17,\"a key that is longer than one look\":[-1.5e3,0.12345678901234567],\"b\" : \"x\",\n \"c\":[{},[]],\"d\":\"smörgås \\n and more of it\",\"e\":[true,false,null]}\n";
    let input = item.repeat(9);
    let input = input.as_bytes();
    for step in [1, 7, 30, 100, 1000, usize::MAX] {
        let reader = Trickle { left: input, step, interrupted: false };
        let mut stream = StreamParser::with_capacity(4096, reader).with_many_documents();
        let mut parser = Parser::new(input).with_many_documents();
        loop {
            let mut seen = String::new();
            let mut expected = String::new();
            match stream.next_event() {
                Ok(Some(event)) => show(&event, &mut seen),
                Ok(None) => {}
                Err(_) => panic!("refused"),
            }
            match parser.next_event() {
                Ok(Some(event)) => show(&event, &mut expected),
                Ok(None) => {}
                Err(_) => panic!("refused"),
            }
            assert_eq!(seen, expected);
            assert_eq!(stream.depth(), parser.depth());
            // One may be past a comma or colon, and the other still before it.
            let from = stream.offset().min(parser.offset());
            let to = stream.offset().max(parser.offset());
            assert!(to - from <= 1 || seen.is_empty());
            assert!(from == to || seen.is_empty() || input[from] == b',' || input[from] == b':');
            if seen.is_empty() {
                break;
            }
        }
    }
}

#[test]
fn gives_the_tokens_before_an_error() {
    for (bad, kind) in [
        ("\u{1}", ErrorKind::UnexpectedByte),
        ("]", ErrorKind::UnexpectedByte),
        ("}", ErrorKind::UnexpectedByte),
        (":", ErrorKind::UnexpectedByte),
        ("trux", ErrorKind::UnexpectedByte),
        ("01", ErrorKind::InvalidNumber),
        ("\"\u{1}\"", ErrorKind::ControlCharacter),
        ("\"a long string with a bad \\x\"", ErrorKind::InvalidEscape),
    ] {
        for before in ["", "[", "{", "[1", "[1,", "{\"a\"", "{\"a\":", "{\"a\":1", "{\"a\":1,", "[[]", "1"] {
            let input = format!("{}{} , 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15", before, bad);
            check(input.as_bytes());
        }
        let input = format!("[1,{},2,3,4,5,6,7,8,9,10,11,12,13,14,15,16]", bad);
        let (seen, error) = check(input.as_bytes());
        assert_eq!(seen.starts_with("[n<1>"), true);
        assert_eq!(error.map(|error| error.kind), Some(kind));
    }
}
