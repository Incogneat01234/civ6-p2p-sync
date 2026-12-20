import os
import re
import struct

EXE = r"C:\Program Files (x86)\Steam\steamapps\common\Sid Meier's Civilization VI\Base\Binaries\Win64Steam\CivilizationVI.exe"

with open(EXE, "rb") as f:
    data = f.read()

e_lfanew = struct.unpack_from("<I", data, 0x3C)[0]
coff = e_lfanew + 4
num_sections = struct.unpack_from("<H", data, coff + 2)[0]
opt_size = struct.unpack_from("<H", data, coff + 16)[0]
sec_off = coff + 20 + opt_size
sections = []
for i in range(num_sections):
    s = sec_off + i * 40
    name = data[s:s+8].rstrip(b"\x00").decode("ascii", "ignore")
    vsize, va, rsize, rptr = struct.unpack_from("<IIII", data, s + 8)
    sections.append((name, va, max(vsize, rsize), rptr, rsize))

text_sec = [s for s in sections if s[0] == ".text"][0]
text_va, text_rptr, text_rsize = text_sec[1], text_sec[3], text_sec[4]
text_bytes = data[text_rptr:text_rptr + text_rsize]

pdata = [s for s in sections if s[0] == ".pdata"][0]
funcs = []
for off in range(pdata[3], pdata[3] + pdata[4], 12):
    b, e, _ = struct.unpack_from("<III", data, off)
    if 0x7f0000 <= b <= 0x800000:
        funcs.append((b, e))

def enclosing_func(rva):
    for b, e in funcs:
        if b <= rva < e:
            return (b, e)
    return None

targets = {
    "AutoArchive ID Collision": 0x103f6f0,
    "not in m_syncArchives": 0x103f830,
    "data hash mismatch": 0x1040130,
    "StartGameSyncCheck": 0x103f8f0,
    "Handling NetGameSyncSnapshot": 0x103f9a0,
    "SentGameSyncCheck": 0x1040020,
}

# Scan RIP-relative LEA in 0x7f0000..0x800000
sub_start = 0x7f0000 - text_va
sub_end = 0x800000 - text_va
sub = text_bytes[sub_start:sub_end]

for name, target_rva in targets.items():
    hits = []
    for m in re.finditer(b"[\x48\x4c]\x8d[\x05\x0d\x15\x1d\x25\x2d\x35\x3d]", sub):
        i = m.start()
        instr_rva = 0x7f0000 + i
        disp = struct.unpack_from("<i", sub, i + 3)[0]
        if (instr_rva + 7) + disp == target_rva:
            fn = enclosing_func(instr_rva)
            hits.append((hex(instr_rva), (hex(fn[0]), hex(fn[1])) if fn else None))
    print(f"{name:30s} ({hex(target_rva)}): {hits}")
