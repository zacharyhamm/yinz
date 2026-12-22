"""Pane fixture for negotiated native RGBA delivery."""
import base64
import fcntl
import os
from pathlib import Path
import random
import struct
import sys
import termios
import time
import zlib

root = Path(__file__).parent
deadline = time.monotonic() + 120

def wait_for(predicate):
    while not predicate():
        if time.monotonic() >= deadline:
            raise TimeoutError("native image fixture gate")
        time.sleep(0.01)

def sized():
    rows, cols, width, height = struct.unpack(
        "HHHH", fcntl.ioctl(1, termios.TIOCGWINSZ, bytes(8)))
    return rows > 0 and cols > 0 and width == cols * 8 and height == rows * 16

def transmit(n, width, height, params="", action="T", rgba=None):
    rgba = rgba or bytes((n % 256, 72, 13, 255)) * (width * height)
    payload = base64.b64encode(zlib.compress(rgba, 1))
    for start in range(0, len(payload), 4096):
        more = int(start + 4096 < len(payload))
        head = f"a={action},f=32,s={width},v={height},{params}C=1,o=z," if start == 0 else ""
        sys.stdout.buffer.write(f"\033_G{head}q=2,m={more};".encode() + payload[start:start+4096] + b"\033\\")
    sys.stdout.buffer.flush()

if sys.argv[1] == "mouse":
    import tty
    tty.setraw(0)
    os.write(1, b"\033[?1000h\033[?1006hMOUSE-READY")
    presses = 0
    report = bytearray()
    while True:
        byte = os.read(0, 1)
        if not byte:
            sys.exit()
        report.extend(byte)
        if byte == b"M":
            presses += 1
            os.write(1, f"\r\nPRESS-{presses}:".encode() + report[3:])
        if byte in (b"M", b"m"):
            report.clear()

wait_for(sized)
print("PIXELS-READY", flush=True)
if sys.argv[1] == "replace":
    # Each replace-N retransmits image 1 as a new 16 MiB raster, shown through a small
    # source rectangle, then names the replacement in text for liveness waits.
    n = 0
    while True:
        n += 1
        wait_for(lambda: (root / f"replace-{n}").exists())
        os.write(1, b"\033[5;1H")
        transmit(n, 2048, 2048, "i=1,x=0,y=0,w=64,h=64,")
        print(f"\033[1;1HREPLACED-{n:03}", flush=True)
if sys.argv[1].startswith("pool:"):
    # "pool:COUNTxSIDE" first sends COUNT square rasters without showing them, image N in shade
    # N. Each show-N then lists the images to place side by side instead of the last ones, and
    # a marker follows. That is one short write, so a viewer gets it in one frame.
    count, side = map(int, sys.argv[1][5:].split("x"))
    for i in range(1, count + 1):
        transmit(i, side, side, f"i={i},", action="t")
    n = 0
    while True:
        n += 1
        gate = root / f"show-{n}"
        wait_for(gate.exists)
        update = "\033_Ga=d,d=a,q=2;\033\\" + "".join(
            f"\033[3;{3 * slot + 1}H\033_Ga=p,i={i},x=0,y=0,w=16,h=16,C=1,q=2;\033\\"
            for slot, i in enumerate(gate.read_text().split()))
        os.write(1, f"\033[?2026h{update}\033[1;1HSHOWN-{n:03}\033[?2026l".encode())
if sys.argv[1] == "ticks":
    # Each tick-N prints one short line, which makes a small frame.
    n = 0
    while True:
        n += 1
        wait_for(lambda: (root / f"tick-{n}").exists())
        print(f"\033[{3 + n % 30};1HTICK-{n:03}", end="", flush=True)
if sys.argv[1] == "noise":
    # A 2 MiB image of random pixels, which no compression makes smaller, shown through a small
    # source rectangle. noise.rgba holds the pixels. Then each tick-N prints one line.
    rgba = random.Random(1).randbytes(1024 * 512 * 4)
    (root / "noise.rgba").write_bytes(rgba)
    wait_for(lambda: (root / "image-1").exists())
    os.write(1, b"\033[5;1H")
    transmit(1, 1024, 512, "i=1,x=0,y=0,w=64,h=64,", rgba=rgba)
    n = 0
    while True:
        n += 1
        wait_for(lambda: (root / f"tick-{n}").exists())
        print(f"\033[1;1HTICK-{n:03}", end="", flush=True)
if sys.argv[1] == "scene":
    # A Kitty image with an explicit placement and a Sixel near the pane's top right, where
    # toasts slide in, then a marker. scene-2 retransmits the Kitty image with another shade.
    # The column comes from the pane's size when the gate opens, after every viewer that
    # sizes the session has attached.
    wait_for(lambda: (root / "scene-1").exists())
    rows, cols, _, _ = struct.unpack(
        "HHHH", fcntl.ioctl(1, termios.TIOCGWINSZ, bytes(8)))
    col = max(cols - 6, 1)
    os.write(1, f"\033[2;{col}H".encode())
    transmit(1, 32, 32, "i=1,")
    # 32x36 pixels on a transparent background (P2=1), 4 x 3 cells of 8x16.
    os.write(1, f"\033[5;{col}H".encode())
    os.write(1, b"\033P0;1q#1;2;100;0;0#1" + b"-".join([b"!32~"] * 6) + b"\033\\")
    print("\033[1;1HSCENE-SENT", flush=True)
    wait_for(lambda: (root / "scene-2").exists())
    os.write(1, f"\033[2;{col}H".encode())
    transmit(2, 32, 32, "i=1,")
    print("\033[1;1HSCENE-REPLACED", flush=True)
    wait_for(lambda: False)
if sys.argv[1] == "large":
    # One 5120x5120 RGBA image, exactly the 100 MiB decode limit, then a text marker
    # that must arrive in order with the chunked frames around it.
    wait_for(lambda: (root / "image-1").exists())
    os.write(1, b"\033[3;1H")
    transmit(1, 5120, 5120, "i=1,")
    print("\033[1;1HLARGE-SENT", flush=True)
    wait_for(lambda: False)
if sys.argv[1] == "ordered":
    # A threshold-sized image, then two 16 MiB images shown through small source
    # rectangles, which span frames and so wait for the chunk window. Each is followed
    # by a marker naming it.
    for n in range(1, 4):
        wait_for(lambda: (root / f"image-{n}").exists())
        os.write(1, f"\033[3;{8 * n}H".encode())
        if n == 1:
            transmit(n, 256, 256, f"i={n},")
        else:
            transmit(n, 2048, 2048, f"i={n},x=0,y=0,w=64,h=64,")
        print(f"\033[1;1HSENT-{n:03}", flush=True)
    wait_for(lambda: False)
for n in range(1, int(sys.argv[1]) + 1):
    wait_for(lambda: (root / f"image-{n}").exists())
    width, height = (256, 256) if n < 33 else (4096, 4097)
    rgba = bytes((n, 72, 13, 255)) * (width * height)
    payload = base64.b64encode(zlib.compress(rgba, 1))
    os.write(1, f"\033[3;{n}H".encode())
    for start in range(0, len(payload), 4096):
        more = int(start + 4096 < len(payload))
        params = f"a=T,f=32,s={width},v={height},i={n},C=1,o=z," if start == 0 else ""
        sys.stdout.buffer.write(f"\033_G{params}q=2,m={more};".encode() + payload[start:start+4096] + b"\033\\")
    sys.stdout.buffer.flush()
for gate in ("during", "after"):
    wait_for(lambda: (root / gate).exists())
    print("\033[1;1H" + gate.upper() + "-DRAIN", flush=True)
wait_for(lambda: False)
