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

def find_calls(start_rva, end_rva):
    s = start_rva - text_va
    e = end_rva - text_va
    calls = set()
    for i in range(s, e - 5):
        if text_bytes[i] == 0xE8:
            rel = struct.unpack_from("<i", text_bytes, i + 1)[0]
            target = (text_va + i + 5) + rel
            if text_va <= target < text_va + text_rsize:
                calls.add(target)
    return calls

c_reg = find_calls(0x7f65b0, 0x7f705e)
c_unreg = find_calls(0x7f8021, 0x7f8aab)
c_proc = find_calls(0x7f5646, 0x7f654e)
c_snap = find_calls(0x7f2585, 0x7f3a7a)

common_all = sorted(c_reg & c_unreg & c_proc & c_snap)
common_ru = sorted(c_reg & c_unreg)
print("Common to ALL 4 FGameSyncManager funcs:", [hex(x) for x in common_all])
print("Common to Register & Unregister:", [hex(x) for x in common_ru if 0x7e0000 <= x <= 0x820000])
print("Local calls in RegisterAutoArchive (0x7f0000..0x800000):", [hex(x) for x in sorted(c_reg) if 0x7f0000 <= x <= 0x800000])
print("Local calls in UnregisterAutoArchive (0x7f0000..0x800000):", [hex(x) for x in sorted(c_unreg) if 0x7f0000 <= x <= 0x800000])
