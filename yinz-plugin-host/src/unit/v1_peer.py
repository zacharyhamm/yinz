"""Stationary public protocol fixture for bridge delivery tests."""
import json
import struct
import sys
import time
from pathlib import Path


def send(message):
    data = json.dumps(message, separators=(",", ":")).encode()
    sys.stdout.buffer.write(struct.pack(">I", len(data)) + data)
    sys.stdout.buffer.flush()


def read():
    header = sys.stdin.buffer.read(4)
    if not header:
        sys.exit(0)
    size, = struct.unpack(">I", header)
    assert 0 < size <= 65536
    message = json.loads(sys.stdin.buffer.read(size))
    with Path(__file__).with_suffix(".log").open("a") as log:
        print(json.dumps(message), file=log)
    return message


# A sized peer draws each client's size once, and answers Unchanged until that size changes.
# At 77 columns it has nothing new either.
sized = "--sized" in sys.argv
runner = dict(name="strict", version="1")
for arg in sys.argv[1:]:
    if arg.startswith("--runner="):
        runner["name"], runner["version"] = arg[len("--runner="):].split("@")
caps = [arg for arg in sys.argv[1:] if not arg.startswith("--")]
closed = 0


def spin():
    """Never return, like a guest in an endless loop."""
    while True:
        time.sleep(0.01)


def obey(operation):
    """Run long, or save state, as the detach tests ask."""
    global closed
    event = operation.get("Update", {}).get("event") if isinstance(operation, dict) else None
    if event == {"CustomMessage": ["loop", ""]}:
        spin()
    if event == {"CustomMessage": ["hold", ""]}:
        while not Path(__file__).with_suffix(".release").exists():
            time.sleep(0.01)
    if isinstance(operation, dict) and "Load" in operation and "--loop-load" in sys.argv:
        spin()
    if event == "BeforeClose":
        closed += 1
        if "--loop-close" in sys.argv:
            spin()
    if operation == "Unload":
        with Path(__file__).with_suffix(".saved").open("a") as saved:
            print(generation, closed, file=saved)


drawn = {}
hello = read()["Hello"]
assert hello["versions"] == [1] and hello["exchange_id"] == 1
assert "extensions" not in hello["host"]
send({"Ready": dict(exchange_id=1, version=1, runner=runner, capabilities=caps)})
init = read()["Initialize"]
assert init["exchange_id"] == 2 and init["role"] == "parent"
generation = init["plugin"]["generation"]
send({"Finished": dict(exchange_id=2, value={"Ok": "Unit"}, output="", diagnostics="",
                       render_requested=False, loaded=False)})
frames = [{"Frame": "prior A"}, {"Frame": "prior B"}, "Unchanged",
          {"Frame": ""}, {"Frame": "settled\nA"}, "Unchanged"]
render = 0
polled = False
for grant in range(3, 80):
    call = read()["Call"]
    assert call["generation"] == generation and call["exchange_id"] == grant
    operation = call["operation"]
    kind = operation if isinstance(operation, str) else next(iter(operation))
    result = "Unit"
    redraw = False
    obey(operation)
    if kind == "Describe":
        result = {"Pane": "render" in caps}
    if kind == "DescribeNames":
        result = {"Names": []}
    if kind == "Render" and sized:
        size = operation["Render"]
        client = call["actor"]["id"]
        result = "Unchanged"
        if size["columns"] != 77 and drawn.get(client) != size:
            drawn[client] = size
            result = {"Frame": "size {rows}x{columns};".format(**size)}
    elif kind == "Render":
        assert operation["Render"] == {"rows": 5, "columns": 20}
        client = 1 + render % 2
        assert call["actor"] == {"id": client, "generation": ("0%d" % client * 4 + "-" +
            ("0%d" % client * 2 + "-") * 3 + "0%d" % client * 6)}
        result = frames[render]
        render += 1
    if kind == "Tick" and render == 4 and not polled:
        polled = redraw = True
    if kind == "UnloadStatus":
        result = {"Status": {"finished": True}}
    if kind in ("Pipe", "Palette", "Web"):
        assert kind.lower() in caps
    send({"Finished": dict(exchange_id=grant, value={"Ok": result}, output="", diagnostics="",
                           render_requested=redraw, loaded=kind not in ("Describe", "DescribeNames"))})
