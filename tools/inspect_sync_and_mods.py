import os
import sqlite3
import struct

BASE = r"C:\Program Files (x86)\Steam\steamapps\common\Sid Meier's Civilization VI"
EXE = os.path.join(BASE, r"Base\Binaries\Win64Steam\CivilizationVI.exe")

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

def rva_to_off(rva):
    for name, va, sz, rptr, rsize in sections:
        if va <= rva < va + sz:
            return rptr + (rva - va)
    return None

# 1. Dump printable strings in .rdata around FGameSyncManager (0x103f680 .. 0x1040300)
print("=== FGameSyncManager .rdata strings ===")
start_off = rva_to_off(0x103f680)
end_off = rva_to_off(0x1040300)
chunk = data[start_off:end_off]
i = 0
while i < len(chunk):
    if 32 <= chunk[i] < 127:
        j = i
        while j < len(chunk) and 32 <= chunk[j] < 127:
            j += 1
        if j - i >= 6:
            rva = 0x103f680 + i
            print(f"  {hex(rva)}: {chunk[i:j].decode('ascii')}")
        i = j + 1
    else:
        i += 1

# 2. List .pdata functions covering 0x7f1000 .. 0x7f9000
print("\n=== .pdata functions in 0x7f1000..0x7f9000 ===")
pdata = [s for s in sections if s[0] == ".pdata"][0]
p_off, p_size = pdata[3], pdata[4]
for off in range(p_off, p_off + p_size, 12):
    begin_rva, end_rva, unwind = struct.unpack_from("<III", data, off)
    if 0x7f1000 <= begin_rva <= 0x7f9000:
        print(f"  func {hex(begin_rva)} .. {hex(end_rva)} (size={end_rva - begin_rva})")

# 3. Inspect Mods.sqlite active mods vs DLCs
db = os.path.expandvars(r"%LOCALAPPDATA%\Firaxis Games\Sid Meier's Civilization VI\Mods.sqlite")
print(f"\n=== Mods.sqlite sample ({db}) ===")
con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
cur = con.cursor()
print("ScannedFiles cols:", [c[1] for c in cur.execute("PRAGMA table_info(ScannedFiles)").fetchall()])
print("ModGroups cols:", [c[1] for c in cur.execute("PRAGMA table_info(ModGroups)").fetchall()])
print("ModGroupItems cols:", [c[1] for c in cur.execute("PRAGMA table_info(ModGroupItems)").fetchall()])
print("ModGroups rows:", cur.execute("SELECT * FROM ModGroups").fetchall())
print("Sample non-DLC Mods:")
rows = cur.execute("""
    SELECT m.ModRowId, m.ModId, m.Version, sf.Path
    FROM Mods m
    JOIN ScannedFiles sf ON sf.ScannedFileRowId = m.ScannedFileRowId
    WHERE sf.Path NOT LIKE '%\\DLC\\%' AND sf.Path NOT LIKE '%\\Base\\%'
    LIMIT 15
""").fetchall()
for r in rows:
    print(" ", r)
con.close()
