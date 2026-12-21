#!/usr/bin/env python3
"""Far end of the link measurements, on UDP and TCP port 2225.

Run in the `remote` container while a test measures. It prints `ready` once both
sockets are bound and exits when its stdin closes.

UDP requests are single datagrams. The caller repeats one until it is answered:

  E <token> <seq> ...               sent back unchanged
  D <token> <seq> ...               counted under the token
  Q <token> <low> <high>            answered `A <token> <count> <bytes> <ns>` for
                                    the distinct sequences in [low, high): wire
                                    bytes and the time from first to last arrival
  S <token> <count> <size> <us>     sends D datagrams of <size> payload bytes,
                                    one every <us>; a repeated token is ignored
  X <token>                         ends that stream

Runs are told apart by token, never by source address: the relay in front of
this port may change the address when a client has been idle.

TCP connections start with one line:

  echo                              everything after it is sent back
  sink <n>                          answers `go`, reads n bytes, then answers the
                                    nanoseconds since `go`
  source <n>                        sends n bytes
"""

import os
import socket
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


def stream(sock, address, token, count, size, interval, stopped):
    start = time.monotonic()
    for seq in range(count):
        wait = start + seq * interval - time.monotonic()
        if stopped.wait(wait) if wait > 0 else stopped.is_set():
            return
        try:
            sock.sendto(f"D {token} {seq} ".encode().ljust(size, b"x"), address)
        except OSError:
            pass  # A refused or unreachable datagram is a lost one.


def answer(token, low, high):
    seen = [v for seq, v in arrivals.get(token, {}).items() if low <= seq < high]
    size = sum(length for _, length in seen)
    times = [at for at, _ in seen]
    elapsed = max(times) - min(times) if times else 0
    return f"A {token} {len(seen)} {size} {elapsed}".encode()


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
            elif verb == b"D":
                run = arrivals.setdefault(token, {})
                run.setdefault(int(fields[2]), (now, len(data) + UDP_OVERHEAD))
            elif verb == b"Q":
                sock.sendto(answer(token, int(fields[2]), int(fields[3])), address)
            elif verb == b"S" and token not in streams:
                count, size, interval = (int(field) for field in fields[2:5])
                streams[token] = threading.Event()
                threading.Thread(
                    target=stream,
                    args=(sock, address, token, count, size, interval / 1e6, streams[token]),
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
                connection.sendall(b"go\n")
                start = time.monotonic_ns()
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
