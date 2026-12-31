"""A JSON v1 plugin that registers an agent provider and logs the lists it receives.

Arguments: the log, the provider definition, then the capabilities to announce.
"""
import json
import struct
import sys

log_path, provider, *capabilities = sys.argv[1:]


def send(message):
    data = json.dumps(message).encode()
    sys.stdout.buffer.write(struct.pack(">I", len(data)) + data)
    sys.stdout.buffer.flush()


def read():
    header = sys.stdin.buffer.read(4)
    if len(header) < 4:
        sys.exit(0)
    return json.loads(sys.stdin.buffer.read(struct.unpack(">I", header)[0]))


def log(kind, value):
    with open(log_path, "a") as lines:
        print(json.dumps([kind, value]), file=lines, flush=True)


def finish(grant, value="Unit", loaded=True):
    send({"Finished": {"exchange_id": grant, "value": {"Ok": value}, "output": "",
                       "diagnostics": "", "render_requested": False, "loaded": loaded}})


read()
send({"Ready": {"exchange_id": 1, "version": 1, "capabilities": capabilities,
                "runner": {"name": "provider-peer", "version": "1"}}})
read()
finish(2, loaded=False)
while True:
    call = read()["Call"]
    grant, operation = call["exchange_id"], call["operation"]
    kind = operation if isinstance(operation, str) else next(iter(operation))
    if kind == "Load":
        for command in ({"Subscribe": ["AgentProvidersChanged"]},
                        {"RegisterAgentProvider": json.loads(provider)}):
            send({"HostCall": {"exchange_id": grant, "actor": call["actor"],
                               "permission_id": None, "command": command}})
            reply = read()["HostReply"]
            grant = reply["next_id"]
            log(next(iter(command)), reply["reply"])
    if kind == "Update":
        event = operation["Update"]["event"]
        if isinstance(event, dict) and "AgentProvidersChanged" in event:
            log("AgentProvidersChanged", event["AgentProvidersChanged"])
    if kind == "UnloadStatus":
        finish(grant, {"Status": {"finished": True}})
    else:
        finish(grant)
