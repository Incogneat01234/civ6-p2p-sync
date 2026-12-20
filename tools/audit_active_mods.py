import os
import re
import sqlite3

db = os.path.expandvars(r"%LOCALAPPDATA%\Firaxis Games\Sid Meier's Civilization VI\Mods.sqlite")
con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
cur = con.cursor()
rows = cur.execute("""
    SELECT m.ModId, COALESCE(mp.Value, m.ModId), sf.Path
    FROM Mods m
    JOIN ScannedFiles sf ON sf.ScannedFileRowId = m.ScannedFileRowId
    LEFT JOIN ModProperties mp ON mp.ModRowId = m.ModRowId AND mp.Name = 'Name'
    LEFT JOIN ModGroups mg ON mg.Selected = 1
    LEFT JOIN ModGroupItems mgi ON mgi.ModGroupRowId = mg.ModGroupRowId AND mgi.ModRowId = m.ModRowId
    WHERE sf.Path NOT LIKE '%/DLC/%' AND sf.Path NOT LIKE '%\\DLC\\%'
      AND sf.Path NOT LIKE '%/Base/%' AND sf.Path NOT LIKE '%\\Base\\%'
      AND COALESCE(mgi.Disabled, 0) = 0
    ORDER BY m.ModId
""").fetchall()
con.close()

PATTERNS = [
    ("HIGH: LocalPlayer SetProperty", re.compile(r"GetLocalPlayer\s*\(\s*\).{0,60}:SetProperty\s*\(")),
    ("HIGH: math.random()", re.compile(r"\bmath\.random\s*\(")),
    ("MED: SetProperty()", re.compile(r":SetProperty\s*\(")),
    ("MED: ExposedMembers.LuaEvents", re.compile(r"ExposedMembers\.LuaEvents")),
    ("MED: table.sort()", re.compile(r"\btable\.sort\s*\(")),
]

findings = []
seen_ids = set()
for mod_id, mod_name, modinfo_path in rows:
    if mod_id in seen_ids:
        continue
    seen_ids.add(mod_id)
    mod_dir = os.path.dirname(modinfo_path)
    if not os.path.isdir(mod_dir):
        continue
    mod_hits = {}
    for root, _, files in os.walk(mod_dir):
        for fn in files:
            if not fn.lower().endswith(".lua"):
                continue
            full = os.path.join(root, fn)
            rel = os.path.relpath(full, mod_dir)
            try:
                with open(full, "r", encoding="utf-8", errors="replace") as f:
                    for lineno, line in enumerate(f, 1):
                        stripped = line.strip()
                        if stripped.startswith("--"):
                            continue
                        for label, rx in PATTERNS:
                            if rx.search(stripped):
                                mod_hits.setdefault(label, []).append(f"{rel}:{lineno}")
            except OSError:
                pass
    if mod_hits:
        findings.append((mod_name, mod_id, mod_hits))

print(f"Scanned {len(seen_ids)} active mods. Mods with desync-risk patterns: {len(findings)}\n")
for mod_name, mod_id, hits in findings:
    # Print HIGH first, then MED
    high = {k: v for k, v in hits.items() if k.startswith("HIGH:")}
    med = {k: v for k, v in hits.items() if k.startswith("MED:")}
    if high or len(med) > 0:
        tag = "HIGH RISK" if high else "REVIEW"
        print(f"[{tag}] {mod_name} ({mod_id})")
        for k, locs in sorted(hits.items()):
            sample = ", ".join(locs[:4])
            extra = f" (+{len(locs)-4} more)" if len(locs) > 4 else ""
            print(f"    {k}: {len(locs)}x -> {sample}{extra}")
