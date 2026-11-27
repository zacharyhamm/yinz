"""Loopback stand-in for `ssh -T -L LOCAL:REMOTE HOST 'exec cat'`.

Binds LOCAL and relays each accepted connection to the Unix socket REMOTE until killed, as the
OpenSSH forward does. The specification is escaped as Yinz escapes it for OpenSSH: a backslash
escapes the next character and `%%` is a literal percent sign.
"""
import socket
import sys
import threading


def split(spec):
    local, current, escaped, i = None, [], False, 0
    while i < len(spec):
        c = spec[i]
        if escaped:
            current.append(c)
            escaped = False
        elif c == "\\":
            escaped = True
        elif c == "%" and spec[i + 1 : i + 2] == "%":
            current.append("%")
            i += 1
        elif c == ":" and local is None:
            local, current = "".join(current), []
        else:
            current.append(c)
        i += 1
    return local, "".join(current)


def pump(source, sink):
    try:
        while True:
            data = source.recv(65536)
            if not data:
                break
            sink.sendall(data)
    except OSError:
        pass
    for end, how in ((sink, socket.SHUT_WR), (source, socket.SHUT_RD)):
        try:
            end.shutdown(how)
        except OSError:
            pass


def relay(client, remote_path):
    remote = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        remote.connect(remote_path)
    except OSError:
        client.close()
        return
    threading.Thread(target=pump, args=(client, remote), daemon=True).start()
    threading.Thread(target=pump, args=(remote, client), daemon=True).start()


def main():
    local, remote = split(sys.argv[1])
    listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    listener.bind(local)
    listener.listen(16)
    while True:
        client, _ = listener.accept()
        relay(client, remote)


if __name__ == "__main__":
    main()
