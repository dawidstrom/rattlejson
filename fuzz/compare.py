"""Compares rattlejson with Python's json module on random documents, most of them damaged.

Usage: python3 fuzz/compare.py bazel-bin/fuzz/fuzz [SEED] [COUNT]
"""

import json
import random
import struct
import subprocess
import sys

program = sys.argv[1]
seed = int(sys.argv[2]) if len(sys.argv) > 2 else 1
count = int(sys.argv[3]) if len(sys.argv) > 3 else 50000
rng = random.Random(seed)

PIECES = ["a", "b", '"', "\\", "\n", "\x01", "é", "€", "😀", "/", "longer text "]


def value(depth=0):
    kind = rng.randrange(9 if depth < 4 else 6)
    if kind == 0:
        return rng.choice([None, True, False])
    if kind == 1:
        return rng.randrange(-(10 ** rng.randrange(1, 25)), 10**20)
    if kind == 2:
        return rng.uniform(-1, 1) * 10 ** rng.randrange(-300, 300)
    if kind < 6:
        # Some are long enough for the code that looks at blocks of bytes.
        return "".join(rng.choice(PIECES) for _ in range(rng.randrange(rng.choice([12, 12, 150]))))
    if kind == 6:
        return [value(depth + 1) for _ in range(rng.randrange(5))]
    return {str(value(9)): value(depth + 1) for _ in range(rng.randrange(5))}


def document(index):
    text = json.dumps(value(), ensure_ascii=rng.random() < 0.5, indent=rng.choice([None, None, 1]))
    data = bytearray(text.encode())
    if index % 4:
        for _ in range(rng.randrange(1, 3)):
            at = rng.randrange(len(data) + 1)
            byte = rng.choice(b'{}[]",:\\0123eE+-. \n\x00tfnu\xc3\xa9\xff')
            action = rng.randrange(3)
            if action == 0:
                data.insert(at, byte)
            elif at < len(data):
                if action == 1:
                    del data[at]
                else:
                    data[at] = byte
    return bytes(data)


def refuse(_):
    raise ValueError


def unpaired(item):
    """Python accepts half of a surrogate pair, and rattlejson doesn't."""
    if isinstance(item, str):
        return any(0xD800 <= ord(char) < 0xE000 for char in item)
    return isinstance(item, (list, tuple)) and any(map(unpaired, item))


def expected(text):
    # Objects become lists of pairs, so that order and duplicate keys count.
    result = json.loads(text, parse_constant=refuse, object_pairs_hook=lambda pairs: [("object",)] + pairs)
    if unpaired(result):
        raise ValueError
    return result


documents = [document(index) for index in range(count)]
framed = b"".join(struct.pack("<I", len(data)) + data for data in documents)
answers = subprocess.run([program], input=framed, stdout=subprocess.PIPE, check=True).stdout.decode().split("\n")
assert len(answers) == count + 1

valid = invalid = different = 0
for data, answer in zip(documents, answers):
    try:
        right = expected(data.decode())
        valid += 1
    except ValueError:
        right = "malformed"
        invalid += 1
    seen = "malformed" if answer == "!" else expected(answer)
    if right != seen or repr(right) != repr(seen):
        different += 1
        if different <= 5:
            print(data, answer)
print(f"seed {seed}: {valid} valid, {invalid} malformed, {different} different")
sys.exit(different > 0)
