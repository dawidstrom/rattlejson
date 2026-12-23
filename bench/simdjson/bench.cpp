// Measures simdjson on the same documents and messages as ../src/main.rs, in the same ways where
// it has them. The generators must stay in step: both programs print a checksum of their input.

#include "simdjson.h"

#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

#if !SIMDJSON_IMPLEMENTATION_HASWELL || !SIMDJSON_CAN_ALWAYS_RUN_HASWELL
#error "Compile for the machine's own instruction set, or simdjson On-Demand can't use AVX2"
#endif

using namespace simdjson;

constexpr size_t TARGET = 16 * 1024 * 1024;
constexpr size_t CHUNK = 1460;
constexpr int ROUNDS = 9;

struct Input {
  // Followed by the padding that simdjson needs, so it never has to copy.
  std::string bytes;
  size_t length = 0;
  std::vector<size_t> ends;

  void finish() {
    length = bytes.size();
    bytes.append(SIMDJSON_PADDING, ' ');
  }
};

template <typename T> void keep(const T &value) { asm volatile("" : : "r,m"(value) : "memory"); }

// ---- The generators of main.rs ----

struct Random {
  uint64_t state;
  uint64_t below(uint64_t limit) {
    state ^= state << 13;
    state ^= state >> 7;
    state ^= state << 17;
    return state % limit;
  }
};

using ull = unsigned long long;

// Braces fix the order in which the arguments are drawn.
struct Draw {
  ull v[8];
};

template <typename... Args> void put(std::string &out, const char *format, Args... args) {
  char text[512];
  out.append(text, size_t(snprintf(text, sizeof text, format, args...)));
}

const char *yes(ull v) { return v == 0 ? "true" : "false"; }

Input records(Random &r) {
  Input in;
  std::string &out = in.bytes;
  out = "[";
  for (ull id = 0; out.size() < TARGET; id++) {
    if (id > 0) out += ',';
    Draw d{{r.below(100000), r.below(100000), r.below(2), r.below(1000), r.below(100), r.below(10), r.below(10)}};
    put(out,
        "{\"id\":%llu,\"name\":\"user %llu\",\"email\":\"user%llu@example.com\",\"active\":%s,\"score\":%llu.%llu,"
        "\"tags\":[\"a%llu\",\"b%llu\"],\"parent\":null}",
        id, d.v[0], d.v[1], yes(d.v[2]), d.v[3], d.v[4], d.v[5], d.v[6]);
  }
  out += ']';
  in.finish();
  return in;
}

Input numbers(Random &r) {
  Input in;
  std::string &out = in.bytes;
  out = "[";
  while (out.size() < TARGET) {
    if (out.size() > 1) out += ',';
    Draw d{{r.below(180), r.below(1000000000), r.below(90), r.below(1000000000)}};
    put(out, "[-%llu.%09llu,%llu.%09llu]", d.v[0], d.v[1], d.v[2], d.v[3]);
  }
  out += ']';
  in.finish();
  return in;
}

Input strings(Random &r) {
  const char *words[] = {"lorem", "ipsum", "dolor", "sit", "amet", "consectetur", "sm\xc3\xb6rg\xc3\xa5s", "\\n", "\\\"quoted\\\""};
  Input in;
  std::string &out = in.bytes;
  out = "[";
  while (out.size() < TARGET) {
    if (out.size() > 1) out += ',';
    out += '"';
    for (int i = 0; i < 40; i++) {
      size_t pick;
      if (r.below(12) == 0) pick = 6 + r.below(3);
      else pick = r.below(6);
      out += words[pick];
      out += ' ';
    }
    out += '"';
  }
  out += ']';
  in.finish();
  return in;
}

Input nested() {
  std::string tower = std::string(64, '[') + std::string(64, ']');
  Input in;
  std::string &out = in.bytes;
  out = "[";
  while (out.size() < TARGET) {
    if (out.size() > 1) out += ',';
    out += tower;
  }
  out += ']';
  in.finish();
  return in;
}

Input messages(Random &r) {
  Input in;
  std::string &out = in.bytes;
  while (out.size() < TARGET) {
    Draw d{{r.below(100000), r.below(1000), r.below(100), r.below(50), r.below(2), r.below(100000000)}};
    put(out,
        "{\"id\":%llu,\"method\":\"orders.update\",\"params\":{\"user\":\"user%llu\",\"price\":%llu.%02llu,"
        "\"count\":%llu,\"open\":%s,\"note\":null},\"time\":17979%08llu}\n",
        ull(in.ends.size()), d.v[0], d.v[1], d.v[2], d.v[3], yes(d.v[4]), d.v[5]);
    in.ends.push_back(out.size());
  }
  in.finish();
  return in;
}

// ---- Ways to read ----

struct Totals {
  size_t events = 0;
  size_t length = 0;
  double sum = 0;
};

// On-Demand checks a value only when it is asked for, so every value is asked for here. With
// DECODE, strings are unescaped and numbers converted. Without it, both stay as they are in the
// input, and unlike rattlejson, simdjson then checks neither escapes nor numbers.
template <bool DECODE, typename Value> void walk(Value &&value, Totals &t);

template <bool DECODE> void walk_object(ondemand::object object, Totals &t) {
  t.events += 2;
  for (auto field : object) {
    t.events++;
    if constexpr (DECODE) t.length += std::string_view(field.unescaped_key()).size();
    else t.length += std::string_view(field.escaped_key()).size();
    walk<DECODE>(field.value(), t);
  }
}

template <bool DECODE> void walk_array(ondemand::array array, Totals &t) {
  t.events += 2;
  for (auto item : array) walk<DECODE>(item, t);
}

template <bool DECODE, typename Value> void walk(Value &&result, Totals &t) {
  ondemand::value value = result;
  switch (ondemand::json_type(value.type())) {
  case ondemand::json_type::object: walk_object<DECODE>(value.get_object(), t); return;
  case ondemand::json_type::array: walk_array<DECODE>(value.get_array(), t); return;
  case ondemand::json_type::string:
    if constexpr (DECODE) t.length += std::string_view(value.get_string()).size();
    else t.length += std::string_view(value.raw_json_token()).size();
    break;
  case ondemand::json_type::number:
    if constexpr (DECODE) t.sum += double(value.get_double());
    else t.length += std::string_view(value.raw_json_token()).size();
    break;
  case ondemand::json_type::boolean: keep(bool(value.get_bool())); break;
  case ondemand::json_type::null:
    if (!bool(value.is_null())) abort();
    break;
  default: abort();
  }
  t.events++;
}

template <bool DECODE, typename Document> void walk_document(Document &&document, Totals &t) {
  if (ondemand::json_type(document.type()) == ondemand::json_type::object) walk_object<DECODE>(document.get_object(), t);
  else walk_array<DECODE>(document.get_array(), t);
}

template <bool DECODE> Totals on_demand(const Input &in) {
  static ondemand::parser parser;
  Totals t;
  ondemand::document document = parser.iterate(padded_string_view(in.bytes.data(), in.length, in.bytes.size()));
  walk_document<DECODE>(document, t);
  if (!document.at_end()) abort();
  return t;
}

void walk_tree(dom::element element, Totals &t) {
  switch (element.type()) {
  case dom::element_type::OBJECT:
    t.events += 2;
    for (auto field : dom::object(element)) {
      t.events++;
      t.length += field.key.size();
      walk_tree(field.value, t);
    }
    return;
  case dom::element_type::ARRAY:
    t.events += 2;
    for (auto item : dom::array(element)) walk_tree(item, t);
    return;
  case dom::element_type::STRING: t.length += std::string_view(element).size(); break;
  case dom::element_type::INT64:
  case dom::element_type::UINT64:
  case dom::element_type::DOUBLE: t.sum += double(element); break;
  case dom::element_type::BOOL: keep(bool(element)); break;
  default: break;
  }
  t.events++;
}

// Checks the whole document and converts every value, but doesn't look at the result.
Totals tree(const Input &in) {
  static dom::parser parser;
  dom::element element = parser.parse(in.bytes.data(), in.length, false);
  keep(element);
  return {};
}

Totals tree_walked(const Input &in) {
  static dom::parser parser;
  Totals t;
  walk_tree(parser.parse(in.bytes.data(), in.length, false), t);
  return t;
}

Totals copy(const Input &in) {
  static dom::parser parser;
  std::string out = to_string(dom::element(parser.parse(in.bytes.data(), in.length, false)));
  keep(out.data());
  Totals t;
  t.length = out.size();
  return t;
}

// ---- Messages ----

template <bool DECODE> Totals framed(const Input &in) {
  static ondemand::parser parser;
  Totals t;
  size_t start = 0;
  for (size_t end : in.ends) {
    ondemand::document document =
        parser.iterate(padded_string_view(in.bytes.data() + start, end - start, in.bytes.size() - start));
    walk_document<DECODE>(document, t);
    start = end;
  }
  return t;
}

// The whole connection's bytes are already in memory. simdjson can't read from a socket.
Totals many(const Input &in) {
  static ondemand::parser parser;
  Totals t;
  ondemand::document_stream stream = parser.iterate_many(in.bytes.data(), in.length, dom::DEFAULT_BATCH_SIZE);
  for (auto document : stream) walk_document<false>(document, t);
  return t;
}

// simdjson has no parser that takes pieces. This is what a program has to do instead: gather
// segments, look for the end of a line, and parse each complete line.
Totals pushed(const Input &in) {
  static ondemand::parser parser;
  std::vector<char> buffer(64 * 1024 + SIMDJSON_PADDING);
  Totals t;
  size_t held = 0;
  for (size_t at = 0; at < in.length; at += CHUNK) {
    size_t count = std::min(CHUNK, in.length - at);
    if (held + count + SIMDJSON_PADDING > buffer.size()) buffer.resize(2 * buffer.size() + count);
    memcpy(buffer.data() + held, in.bytes.data() + at, count);
    size_t start = 0, look = held;
    held += count;
    while (auto *line = static_cast<char *>(memchr(buffer.data() + look, '\n', held - look))) {
      size_t end = size_t(line - buffer.data()) + 1;
      ondemand::document document =
          parser.iterate(padded_string_view(buffer.data() + start, end - start, buffer.size() - start));
      walk_document<false>(document, t);
      start = look = end;
    }
    memmove(buffer.data(), buffer.data() + start, held - start);
    held -= start;
  }
  return t;
}

// The keys are escaped by the compiler, which is simdjson's fastest way.
Totals written(const Input &in) {
  builder::string_builder out;
  Totals t;
  for (uint64_t id = 0; id < in.ends.size(); id++) {
    out.start_object();
    out.append_key_value<"id">(id);
    out.append_comma();
    out.append_key_value<"method">(std::string_view("orders.update"));
    out.append_comma();
    out.escape_and_append_with_quotes<"params">();
    out.append_colon();
    out.start_object();
    out.append_key_value<"user">(std::string_view("user12345"));
    out.append_comma();
    out.append_key_value<"price">(double(id % 100000) / 100.0);
    out.append_comma();
    out.append_key_value<"count">(id % 50);
    out.append_comma();
    out.append_key_value<"open">(id % 2 == 0);
    out.append_comma();
    out.append_key_value<"note">(nullptr);
    out.end_object();
    out.append_comma();
    out.append_key_value<"time">(uint64_t(1797900000000) + id);
    out.end_object();
    out.append('\n');
    std::string_view text = out.view();
    keep(text.data());
    t.length += text.size();
    out.clear();
  }
  return t;
}

// ---- Measuring ----

double best(const Input &in, Totals (*work)(const Input &)) {
  double best = 1e300;
  for (int i = 0; i < ROUNDS; i++) {
    auto start = std::chrono::steady_clock::now();
    Totals t = work(in);
    keep(t);
    std::chrono::duration<double> taken = std::chrono::steady_clock::now() - start;
    if (taken.count() < best) best = taken.count();
  }
  return best;
}

double rate(const Input &in, Totals (*work)(const Input &)) {
  return double(in.length) / (1024.0 * 1024.0) / best(in, work);
}

double per_message(const Input &in, Totals (*work)(const Input &)) {
  return best(in, work) * 1e9 / double(in.ends.size());
}

int main() {
  Random random{0x9E3779B97F4A7C15};
  std::vector<std::pair<const char *, Input>> documents;
  documents.emplace_back("records", records(random));
  documents.emplace_back("numbers", numbers(random));
  documents.emplace_back("strings", strings(random));
  documents.emplace_back("nested", nested());
  Input lines = messages(random);

  printf("simdjson %s (%s), MiB/s, best of %d\n\n", SIMDJSON_VERSION, builtin_implementation()->name().c_str(), ROUNDS);
  uint64_t hash = 0;
  Totals all;
  auto check = [&](const Input &in, Totals t) {
    for (size_t i = 0; i < in.length; i++) hash = (hash ^ uint8_t(in.bytes[i])) * 0x100000001B3;
    all.events += t.events;
    all.length += t.length;
  };
  for (auto &[name, in] : documents) {
    Totals t = on_demand<true>(in), w = tree_walked(in);
    if (t.events != w.events || t.length != w.length || t.sum != w.sum || on_demand<false>(in).events != t.events) abort();
    check(in, t);
  }
  Totals t = framed<true>(lines);
  if (framed<false>(lines).events != t.events || many(lines).events != t.events || pushed(lines).events != t.events) abort();
  check(lines, t);
  printf("Check: input %016llx, %zu events, %zu bytes of text\n\n", ull(hash), all.events, all.length);

  printf("| Document | Events | Decode | Tree | Tree, walked | Copy |\n|---|---:|---:|---:|---:|---:|\n");
  for (auto &[name, in] : documents) {
    double e = rate(in, on_demand<false>), d = rate(in, on_demand<true>), p = rate(in, tree), w = rate(in, tree_walked), c = rate(in, copy);
    printf("| %s | %.0f | %.0f | %.0f | %.0f | %.0f |\n", name, e, d, p, w, c);
  }

  printf("\nMessages of %zu bytes on average, ns per message\n\n", lines.length / lines.ends.size());
  double f = per_message(lines, framed<false>), d = per_message(lines, framed<true>), m = per_message(lines, many),
         p = per_message(lines, pushed), w = per_message(lines, written);
  printf("| Framed | Framed, decoded | Connection | Pushed | Written |\n|---:|---:|---:|---:|---:|\n");
  printf("| %.0f | %.0f | %.0f | %.0f | %.0f |\n", f, d, m, p, w);
}
