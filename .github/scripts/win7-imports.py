#!/usr/bin/env python3
"""Every function rdesk-host for Windows 7 imports must be one Windows 7 SP1 has.

A function the program imports by name that Windows lacks keeps the whole program from
starting ("entry point not found"), and a dependency update can bring one in unnoticed.
This reads the import table of the .exe (the delay-loaded DLLs too) and fails on any
import that is not in the list next to this script, which holds only functions checked
to exist on Windows 7 SP1. A new one: check that Windows 7 has it (Microsoft's page for
the function, "Minimum supported client"), then add it with --write.

The 64-bit and the 32-bit builds share the list: each is checked against it, and with
--write the list keeps what it had and gains what this .exe imports.

usage: win7-imports.py rdesk.exe win7-imports.txt [--write]
"""

import struct
import sys


def imports(path):
    d = open(path, "rb").read()
    pe = struct.unpack_from("<I", d, 0x3C)[0]
    assert d[pe : pe + 4] == b"PE\0\0", "not a PE file"
    nsec = struct.unpack_from("<H", d, pe + 6)[0]
    optsz = struct.unpack_from("<H", d, pe + 20)[0]
    opt = pe + 24
    magic = struct.unpack_from("<H", d, opt)[0]
    assert magic in (0x10B, 0x20B), "not a PE32 or PE32+ file"
    wide = magic == 0x20B  # 64 bits: 8-byte thunks, data directories further on
    dirs = opt + (112 if wide else 96)
    thunk, size, ordinal = ("<Q", 8, 1 << 63) if wide else ("<I", 4, 1 << 31)
    secs = []
    for i in range(nsec):
        vsize, va, rsize, raw = struct.unpack_from("<IIII", d, opt + optsz + i * 40 + 8)
        secs.append((va, max(vsize, rsize), raw))

    def off(rva):
        for va, size, raw in secs:
            if va <= rva < va + size:
                return rva - va + raw
        raise ValueError(hex(rva))

    def cstr(o):
        return d[o : d.index(b"\0", o)].decode()

    def names(rva):
        o, out = off(rva), []
        while True:
            t = struct.unpack_from(thunk, d, o)[0]
            o += size
            if not t:
                return out
            out.append("#%d" % (t & 0xFFFF) if t & ordinal else cstr(off(t & 0x7FFFFFFF) + 2))

    found = set()
    o = off(struct.unpack_from("<I", d, dirs + 8)[0])
    while True:
        oft, _, _, name, ft = struct.unpack_from("<5I", d, o)
        o += 20
        if not name:
            break
        dll = cstr(off(name)).lower()
        found.update(f"{dll}!{f}" for f in names(oft or ft))
    delay = struct.unpack_from("<I", d, dirs + 13 * 8)[0]
    if delay:
        o = off(delay)
        while True:
            f = struct.unpack_from("<8I", d, o)
            o += 32
            if not f[1]:
                break
            dll = cstr(off(f[1])).lower()
            found.update(f"delay:{dll}!{n}" for n in names(f[4]))
    return found


def main():
    exe, listed_path = sys.argv[1], sys.argv[2]
    found = imports(exe)
    listed = {l.strip() for l in open(listed_path) if l.strip() and not l.startswith("#")}
    if "--write" in sys.argv[3:]:
        with open(listed_path, "w", newline="\n") as f:
            f.write("# Functions rdesk-host for Windows 7 imports, each checked to exist on Windows 7 SP1.\n")
            f.write("# delay: a DLL loaded when first used (crates/rdesk/src/win7.rs). See win7-imports.py.\n")
            f.writelines(f"{i}\n" for i in sorted(found | listed))
        print(f"wrote {len(found | listed)} imports to {listed_path} ({len(found - listed)} new)")
        return
    new = sorted(found - listed)
    if new:
        for i in new:
            print(f"::error::rdesk-host for Windows 7 imports {i}, not checked to exist on Windows 7")
        sys.exit(1)
    print(f"all {len(found)} imports are in {listed_path}")


main()
