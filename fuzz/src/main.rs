//! Reads documents, each after its length, and answers with one line for each: the document as
//! rattlejson understands it, or `!` if it is malformed. `compare.py` checks the answers.

use std::io::{stdin, stdout, Read, Write};
use rattlejson::*;

fn typed(out: &mut Writer<Vec<u8>>, event: &Event<'_>) {
    let done = match event {
        Event::Key(t) => out.key(&t.decode()),
        Event::String(t) => out.string(&t.decode()),
        Event::Number(x) => match (x.as_i64(), x.as_u64()) {
            (Some(v), _) if v != 0 => out.i64(v),
            (_, Some(v)) => out.u64(v),
            _ if !x.is_integer() && x.as_f64().is_finite() => out.f64(x.as_f64()),
            _ => out.event(event),
        },
        _ => out.event(event),
    };
    done.unwrap();
}

fn main() {
    let mut all = Vec::new();
    stdin().read_to_end(&mut all).unwrap();
    let mut p = 0;
    let mut o = Vec::new();
    let mut round = 0;
    while p < all.len() {
        let n = u32::from_le_bytes([all[p], all[p + 1], all[p + 2], all[p + 3]]) as usize;
        let d = &all[p + 4..p + 4 + n];
        p += 4 + n;
        round += 1;
        // Four ways to parse and copy have to agree.
        let mut a = Writer::new(Vec::new());
        let mut a_ok = true;
        let mut a_end = (0, None);
        for e in Parser::new(d) { match e { Ok(e) => { a.event(&e).unwrap(); a_end.0 += 1 } Err(e) => { a_ok = false; a_end.1 = Some(e) } } }
        let mut b = Writer::new(Vec::new());
        // With a small buffer it finds one token at a time, and with a large one many.
        let mut s = StreamParser::with_capacity(if round % 3 == 0 { 3 } else { 4096 }, d);
        let mut b_end = (0, None);
        let b_ok = loop { match s.next_event() {
            Ok(Some(e)) => { b.event(&e).unwrap(); b_end.0 += 1 }
            Ok(None) => break true,
            Err(StreamError::Syntax(e)) => { b_end.1 = Some(e); break false }
            Err(StreamError::Io(_)) => panic!("a slice can't fail"),
        } };
        assert!(a_end == b_end);
        let mut c = Writer::new(Vec::new());
        let mut u = PushParser::new();
        let mut c_ok = true;
        for piece in d.chunks(1 + round % 9) {
            u.push(piece);
            loop { match u.next_event() { Ok(Some(e)) => c.event(&e).unwrap(), Ok(None) => break, Err(_) => c_ok = false } }
        }
        u.end();
        loop { match u.next_event() { Ok(Some(e)) => c.event(&e).unwrap(), Ok(None) => break, Err(_) => c_ok = false } }
        assert!(a_ok == b_ok && b_ok == c_ok);
        if !a_ok { o.extend_from_slice(b"!\n"); continue; }
        let a = a.finish().unwrap();
        assert!(a == b.finish().unwrap() && a == c.finish().unwrap());
        // Then as two documents in one stream, and from plain values, compact or indented.
        let mut twice = d.to_vec();
        twice.push(b'\n');
        twice.extend_from_slice(d);
        let mut w = Writer::new(Vec::new()).with_many_documents();
        for e in Parser::new(&twice).with_many_documents() { w.event(&e.unwrap()).unwrap(); }
        let lines = w.finish().unwrap();
        let mut w = Writer::new(Vec::new()).with_many_documents();
        let mut s = StreamParser::new(&twice[..]).with_many_documents();
        while let Some(e) = s.next_event().unwrap() { w.event(&e).unwrap(); }
        assert!(lines == w.finish().unwrap());
        assert!(lines.len() == 2 * a.len() + 2 && lines[..a.len()] == a[..] && lines[a.len() + 1..lines.len() - 1] == a[..]);
        let mut w = Writer::new(Vec::new());
        if round % 4 > 1 { w = w.with_indent(round % 4 - 2); }
        for e in Parser::new(d) { typed(&mut w, &e.unwrap()); }
        let pretty = w.finish().unwrap();
        let mut w = Writer::new(Vec::new());
        for e in Parser::new(&pretty) { w.event(&e.unwrap()).unwrap(); }
        o.extend_from_slice(&w.finish().unwrap());
        o.push(b'\n');
    }
    stdout().write_all(&o).unwrap();
}
