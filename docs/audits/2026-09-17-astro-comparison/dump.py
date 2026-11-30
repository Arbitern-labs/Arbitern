"""Print functions, bytecode and object boilerplates from an Astro .jsc file.

The companion ``load.cjs`` stays beside this script. Set ``ASTRO_NODE`` to the
Node executable used for the offline V8 inspection, for example:

    ASTRO_NODE=/path/to/node python3 dump.py /path/to/module.jsc
"""

import os
import pathlib
import re
import subprocess
import sys


base = pathlib.Path(__file__).resolve().parent
node = os.environ.get("ASTRO_NODE")
if not node:
    raise SystemExit("ASTRO_NODE must point to the Node executable used for inspection")

p = subprocess.Popen(
    [node, "--allow-natives-syntax", str(base / "load.cjs"), sys.argv[1]],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.STDOUT,
    text=True,
    errors="replace",
)


def read():
    lines = []
    for line in p.stdout:
        if line.strip() == "READY":
            break
        if "source code:" not in line:
            lines.append(line)
    return "".join(lines)


s = read()
print(s)
addr = re.search(r"bytecode: (0x[\da-f]+)", s).group(1)
p.stdin.write(addr + "\n")
p.stdin.flush()
s = read()
print(s)

queue = re.findall(r"(0x[\da-f]+) <SharedFunctionInfo([^>]*)>", s)
seen = set()
objects = set()


def expand_objects(code):
    """Include module literals as well as literals nested inside functions."""
    object_pattern = r"(0x[\da-f]+) <(?:ObjectBoilerplateDescription|ArrayBoilerplateDescription|FixedArray)"
    # Brief V8 output can truncate long strings and corrupt two-byte strings.
    string_pattern = r"(0x[\da-f]+) <String\[\d+\]: (?:u#[^\n]*|[^\n]*<truncated>)"
    pending_objects = re.findall(object_pattern, code)
    pending_objects.extend(re.findall(string_pattern, code))
    while pending_objects:
        obj = pending_objects.pop(0)
        if obj in objects:
            continue
        objects.add(obj)
        p.stdin.write(obj + "\n")
        p.stdin.flush()
        print("BOILERPLATE", obj)
        description = read()
        print(description)
        pending_objects.extend(re.findall(object_pattern, description))
        pending_objects.extend(re.findall(string_pattern, description))
        queue.extend(re.findall(r"(0x[\da-f]+) <SharedFunctionInfo([^>]*)>", description))


expand_objects(s)
while queue:
    addr, name = queue.pop(0)
    if addr in seen:
        continue
    seen.add(addr)
    print("\n=== FUNCTION", name, "===")
    p.stdin.write(addr + "\n")
    p.stdin.flush()
    info = read()
    print(info)
    for ptr in re.findall(r"(0x[\da-f]+) <BytecodeArray", info):
        p.stdin.write(ptr + "\n")
        p.stdin.flush()
        code = read()
        print(code)
        expand_objects(code)
        queue.extend(re.findall(r"(0x[\da-f]+) <SharedFunctionInfo([^>]*)>", code))

p.stdin.write("quit\n")
p.stdin.flush()
p.wait()
