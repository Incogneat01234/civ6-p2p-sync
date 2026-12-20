import os
import re
import sqlite3
import struct

BASE = r"C:\Program Files (x86)\Steam\steamapps\common\Sid Meier's Civilization VI"
EXE = os.path.join(BASE, r"Base\Binaries\Win64Steam\CivilizationVI.exe")
EXE_DX12 = os.path.join(BASE, r"Base\Binaries\Win64Steam\CivilizationVI_DX12.exe")

WS2_ORDINALS = {
    1: "accept", 2: "bind", 3: "closesocket", 4: "connect", 5: "getpeername",
    6: "getsockname", 7: "getsockopt", 8: "htonl", 9: "htons", 10: "ioctlsocket",
    11: "inet_addr", 12: "inet_ntoa", 13: "listen", 14: "ntohl", 15: "ntohs",
    16: "recv", 17: "recvfrom", 18: "select", 19: "send", 20: "sendto",
    21: "setsockopt", 22: "shutdown", 23: "socket", 51: "gethostbyaddr",
    52: "gethostbyname", 57: "gethostname", 111: "WSAGetLastError",
    112: "WSASetLastError", 115: "WSAStartup", 116: "WSACleanup",
}

def analyze_exe(path):
    with open(path, "rb") as f:
        data = f.read()
    e_lfanew = struct.unpack_from("<I", data, 0x3C)[0]
    coff = e_lfanew + 4
    num_sections = struct.unpack_from("<H", data, coff + 2)[0]
    opt_size = struct.unpack_from("<H", data, coff + 16)[0]
    opt = coff + 20
    image_base = struct.unpack_from("<Q", data, opt + 24)[0]
    dd_off = opt + 112
    imp_rva, _ = struct.unpack_from("<II", data, dd_off + 8)
    sec_off = opt + opt_size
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

    def off_to_rva(off):
        for name, va, sz, rptr, rsize in sections:
            if rptr <= off < rptr + rsize:
                return va + (off - rptr)
        return None

    def read_cstr(off):
        end = data.index(b"\x00", off)
        return data[off:end].decode("ascii", "ignore")

    print(f"=== {os.path.basename(path)} (ImageBase={hex(image_base)}, Size={len(data)}) ===")
    for name, va, sz, rptr, rsize in sections:
        print(f"  SEC {name:8s} VA={hex(va)} VSize={hex(sz)} Raw={hex(rptr)} RSize={hex(rsize)}")

    # Parse WS2_32 imports
    off = rva_to_off(imp_rva)
    while off is not None:
        orig_thunk, _, _, name_rva, first_thunk = struct.unpack_from("<IIIII", data, off)
        if name_rva == 0:
            break
        dll = read_cstr(rva_to_off(name_rva))
        if dll.lower() == "ws2_32.dll":
            funcs = []
            thunk_rva = orig_thunk or first_thunk
            toff = rva_to_off(thunk_rva)
            while toff is not None:
                val = struct.unpack_from("<Q", data, toff)[0]
                if val == 0:
                    break
                if val & (1 << 63):
                    ord_num = val & 0xFFFF
                    funcs.append(f"{WS2_ORDINALS.get(ord_num, f'ORD#{ord_num}')}(#{ord_num})")
                else:
                    foff = rva_to_off(val & 0x7FFFFFFF)
                    if foff is not None:
                        funcs.append(read_cstr(foff + 2))
                toff += 8
            print(f"  WS2_32.dll ({len(funcs)}): {', '.join(sorted(funcs))}")
        off += 20

    # Find text section
    text_sec = [s for s in sections if s[0] == ".text"][0]
    text_va, text_rptr, text_rsize = text_sec[1], text_sec[3], text_sec[4]
    text_bytes = data[text_rptr:text_rptr + text_rsize]

    # Locate key strings and RIP-relative LEA xrefs in .text
    targets = [
        b"FGameSyncManager",
        b"AutoArchive out of sync",
        b"RegisterAutoArchive",
        b"SendGameSyncCheck",
        b"ProcessReceivedArchives",
        b"StartGameSyncCheck",
        b"HandleNetGameSyncSnapshot",
        b"NetGameSyncCheck",
        b"NetGameSyncSnapshot",
        b"FAutoArchive",
        b"AutoArchiveHash",
    ]
    print("  --- String RVAs & .text RIP-relative xrefs ---")
    for t in targets:
        pos = 0
        found = []
        while True:
            idx = data.find(t, pos)
            if idx == -1:
                break
            rva = off_to_rva(idx)
            if rva is not None:
                # Find LEA reg, [rip + disp32] (48 8D xx / 4C 8D xx) pointing to rva
                xrefs = []
                # Quick scan for 4-byte disp matching rva - (instr_rva + 7)
                # Check common LEA opcodes 8D 05, 8D 0D, 8D 15, 8D 1D, 8D 25, 8D 2D, 8D 35, 8D 3D
                for m in re.finditer(b"[\x48\x4c]\x8d[\x05\x0d\x15\x1d\x25\x2d\x35\x3d]", text_bytes):
                    i = m.start()
                    disp = struct.unpack_from("<i", text_bytes, i + 3)[0]
                    target_rva = (text_va + i + 7) + disp
                    if target_rva == rva:
                        xrefs.append(hex(text_va + i))
                found.append((hex(rva), xrefs[:5]))
            pos = idx + 1
            if len(found) >= 5:
                break
        if found:
            print(f"    {t.decode()}: {found}")

analyze_exe(EXE)

# Also inspect Mods.sqlite schema
for d in [
    os.path.expandvars(r"%LOCALAPPDATA%\Firaxis Games\Sid Meier's Civilization VI"),
    os.path.expandvars(r"%USERPROFILE%\Documents\My Games\Sid Meier's Civilization VI"),
]:
    db = os.path.join(d, "Mods.sqlite")
    if os.path.exists(db):
        print(f"\n=== Mods.sqlite: {db} ({os.path.getsize(db)} bytes) ===")
        con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
        cur = con.cursor()
        tables = [r[0] for r in cur.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()]
        print("  Tables:", tables)
        for tbl in ["Mods", "ModProperties", "ModSettings", "InstalledMods", "Files"]:
            if tbl in tables:
                cols = [c[1] for c in cur.execute(f"PRAGMA table_info({tbl})").fetchall()]
                cnt = cur.execute(f"SELECT COUNT(*) FROM {tbl}").fetchone()[0]
                print(f"  {tbl} ({cnt} rows): {cols}")
        con.close()
