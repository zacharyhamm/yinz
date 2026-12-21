#!/usr/bin/env python3
"""Far end of the link measurements, on UDP and TCP port 2225.

Run in the `remote` container while a test measures. It prints `ready` once both
sockets are bound and exits when its stdin closes.

UDP requests are single datagrams. The caller repeats one until it is answered:

  E <token> <seq> ...               sent back unchanged
  D <token> <seq> ...               counted under the token
  L <token> <seq> ...               counted under the token and sent back unchanged
  Q <token> <low> <high>            answered `A <token> <count> <bytes> <ns>` for
                                    the distinct sequences in [low, high): wire
                                    bytes and the usual time for half of them to
                                    arrive (see `half_time`)
  S <token> <count> <size> <us> <n> sends D datagrams of <size> payload bytes: <n>
                                    at once, then one every <us>; a repeated token
                                    is ignored
  X <token>                         ends that stream

Runs are told apart by token, never by source address: the relay in front of
this port may change the address when a client has been idle.

TCP connections start with one line:

  echo                              everything after it is sent back
  sink <n>                          answers `go`, reads n bytes, then answers the
                                    nanoseconds since just before `go`
  source <n>                        sends n bytes
"""

import os
import socket
import statistics
import sys
import threading
import time

PORT = 2225
# Ethernet, IPv4 and UDP headers, which the shaper's rate includes.
UDP_OVERHEAD = 14 + 20 + 8

arrivals = {}
streams = {}


def bind(kind):
    sock = socket.socket(socket.AF_INET, kind)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    # The previous test's probe may still be exiting.
    deadline = time.monotonic() + 5
    while True:
        try:
            sock.bind(("0.0.0.0", PORT))
            return sock
        except OSError:
            if time.monotonic() >= deadline:
                raise
            time.sleep(0.05)


def stream(sock, address, token, count, size, interval, burst, stopped):
    start = time.monotonic()
    for seq in range(count):
        wait = start + max(0, seq - burst) * interval - time.monotonic()
        if stopped.wait(wait) if wait > 0 else stopped.is_set():
            return
        try:
            sock.sendto(f"D {token} {seq} ".encode().ljust(size, b"x"), address)
        except OSError:
            pass  # A refused or unreachable datagram is a lost one.


def half_time(times):
    """The median time from an arrival to the one half the run later.

    A stalled process on the way holds datagrams back and then passes them on
    together. That distorts the first-to-last time, but not this median unless
    the stall covers about a quarter of the run.
    """
    times = sorted(times)
    half = len(times) // 2
    return int(statistics.median(b - a for a, b in zip(times, times[half:]))) if half else 0


def answer(token, low, high):
    seen = [v for seq, v in arrivals.get(token, {}).items() if low <= seq < high]
    size = sum(length for _, length in seen)
    return f"A {token} {len(seen)} {size} {half_time(at for at, _ in seen)}".encode()


def serve_udp(sock):
    while True:
        try:
            data, address = sock.recvfrom(65536)
        except OSError:
            continue
        now = time.monotonic_ns()
        fields = data.split()
        try:
            verb, token = fields[0], fields[1].decode()
            if verb == b"E":
                sock.sendto(data, address)
            elif verb in (b"D", b"L"):
                run = arrivals.setdefault(token, {})
                run.setdefault(int(fields[2]), (now, len(data) + UDP_OVERHEAD))
                if verb == b"L":
                    sock.sendto(data, address)
            elif verb == b"Q":
                sock.sendto(answer(token, int(fields[2]), int(fields[3])), address)
            elif verb == b"S" and token not in streams:
                count, size, interval, burst = (int(field) for field in fields[2:6])
                streams[token] = stopped = threading.Event()
                threading.Thread(
                    target=stream,
                    args=(sock, address, token, count, size, interval / 1e6, burst, stopped),
                    daemon=True,
                ).start()
            elif verb == b"X" and token in streams:
                streams[token].set()
        except (IndexError, ValueError, OSError) as error:
            print(f"link-probe: {data[:80]!r}: {error}", file=sys.stderr, flush=True)


def serve_connection(connection):
    try:
        with connection, connection.makefile("rb") as reader:
            connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            request = reader.readline().split()
            if request == [b"echo"]:
                while data := reader.read1(65536):
                    connection.sendall(data)
            elif request[:1] == [b"sink"]:
                left = int(request[1])
                # Before `go`: a stall after it must not shorten the measured time.
                start = time.monotonic_ns()
                connection.sendall(b"go\n")
                while left > 0 and (data := reader.read1(min(left, 65536))):
                    left -= len(data)
                if left == 0:
                    connection.sendall(b"%d\n" % (time.monotonic_ns() - start))
            elif request[:1] == [b"source"]:
                connection.sendall(b"x" * int(request[1]))
    except OSError:
        pass  # The caller went away, or a cut outlived the connection.


def serve_tcp(sock):
    while True:
        connection, _ = sock.accept()
        threading.Thread(target=serve_connection, args=(connection,), daemon=True).start()


def main():
    udp = bind(socket.SOCK_DGRAM)
    tcp = bind(socket.SOCK_STREAM)
    tcp.listen()
    threading.Thread(target=serve_udp, args=(udp,), daemon=True).start()
    threading.Thread(target=serve_tcp, args=(tcp,), daemon=True).start()
    print("ready", flush=True)
    while sys.stdin.buffer.read(4096):
        pass
    os._exit(0)


main()
