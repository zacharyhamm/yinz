"""A v1 plugin that draws numbered rows as wide as its size, and remembers what it drew last."""
import json
import struct
import sys

FILL = "abcdefghij"


def send(message):
    data = json.dumps(message, separators=(",", ":")).encode()
    sys.stdout.buffer.write(struct.pack(">I", len(data)) + data)
    sys.stdout.buffer.flush()


def read():
    header = sys.stdin.buffer.read(4)
    if len(header) < 4:
        sys.exit(0)
    return json.loads(sys.stdin.buffer.read(*struct.unpack(">I", header)))


def finish(exchange, value="Unit", redraw=False, loaded=True):
    send({"Finished": dict(exchange_id=exchange, value={"Ok": value}, output="", diagnostics="",
                           render_requested=redraw, loaded=loaded)})


read()
send({"Ready": dict(exchange_id=1, version=1, runner=dict(name="sizes", version="1"),
                    capabilities=["render"])})
read()
finish(2, loaded=False)
hit = "none"
region = (0, 0)
while True:
    call = read()["Call"]
    exchange = call["exchange_id"]
    operation = call["operation"]
    kind = operation if isinstance(operation, str) else next(iter(operation))
    if kind == "Describe":
        finish(exchange, {"Pane": True}, loaded=False)
    elif kind == "DescribeNames":
        finish(exchange, {"Names": []}, loaded=False)
    elif kind == "Load":
        # Tab updates come with every client that attaches, whose first frame they ask for.
        send({"HostCall": dict(exchange_id=exchange, permission_id=None,
                               command={"Subscribe": ["Mouse", "TabUpdate"]})})
        finish(read()["HostReply"]["next_id"])
    elif kind == "Render":
        rows, columns = operation["Render"]["rows"], operation["Render"]["columns"]
        region = (rows, columns)
        lines = []
        for row in range(rows):
            text = f"{row:02} {columns}x{rows} client {call['actor']['id']} hit {hit} "
            lines.append((text + FILL * columns)[:columns])
        finish(exchange, {"Frame": "\n".join(lines)})
    elif kind == "Update":
        event = operation["Update"]["event"]
        if "LeftClick" in event.get("Mouse", {}):
            row, column = event["Mouse"]["LeftClick"]
            # The rows drawn last are the only ones a click can hit.
            hit = f"{column},{row}" if row < region[0] and column < region[1] else "nothing"
        finish(exchange, redraw="Mouse" not in event or "LeftClick" in event["Mouse"])
    elif kind == "UnloadStatus":
        finish(exchange, {"Status": {"finished": True}})
    else:
        finish(exchange)
