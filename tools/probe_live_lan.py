import socket
import os

# 1. Probe live Civ 6 LAN discovery socket on 127.0.0.1:62900
sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
sock.settimeout(1.5)
sock.bind(("127.0.0.1", 0))

# Try common Civ 6 LAN discovery probe payloads (empty, JSON, Firaxis magic)
probes = [
    ("json_discover", b'{"type":"discover"}'),
    ("empty_1b", b"\x00"),
    ("firaxis_probe", b"\x01\x00\x00\x00"),
]
for label, payload in probes:
    sock.sendto(payload, ("127.0.0.1", 62900))
    try:
        data, addr = sock.recvfrom(65535)
        print(f"PROBE {label} -> REPLY from {addr} ({len(data)} bytes): {data[:300]!r}")
    except socket.timeout:
        print(f"PROBE {label} -> timeout (no reply)")
sock.close()

# 2. Check latest lines of net_connection_debug.log and net_message_debug.log
log_dir = os.path.expandvars(r"%LOCALAPPDATA%\Firaxis Games\Sid Meier's Civilization VI\Logs")
for name in ["net_connection_debug.log", "net_message_debug.log"]:
    p = os.path.join(log_dir, name)
    if os.path.exists(p):
        with open(p, "r", errors="replace") as f:
            lines = f.readlines()
        print(f"\n=== {name} (last 20 of {len(lines)} lines) ===")
        for l in lines[-20:]:
            print(" ", l.rstrip())
    else:
        print(f"\n=== {name}: not found ===")
