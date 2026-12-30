"""Independent Postcard peers for the two positional PaneUpdate formats.

Only implement this transcript. No import of the Rust registry or goldens.
The message profile also checks a native callback and a second Update.
"""
import json
import struct
import sys

# Frozen contracts. Each peer understands just one pane layout, but both
# understand the newer Load, Finished and callback protocols.
IDENTITIES = {
    (1, 1): "c601b8b1c8c7584b283983cba5f147866508de3a128749b69bfa1b9b37d8c188",
    (2, 4): "9923a7923b9437ec853f144009b8109716b89bddf5b174ec8cdf556a06652740",
    (3, 4): "efae70fb567d304d39973709c07a1240e61e4fcd4e6b8cfe314ad4c6e243b17c",
    (4, 2): "26c3a7f5878798a1e61d052474c425c8e2b3b72650ef46e373258aabe14fa937",
    (5, 2): "d27fc70047123a4401169d0b76355975b59ea74e181e6569f88c50fde02894ad",
    (6, 3): "0a35ef751a2dcf3e6464211e5dfee5304c572eb45f329d0121ba7f4a0e4ba133",
    (6, 4): "f33d7668e9b8433c747ee1ed67fdd86855f47f1fd410693a85f5cf8e4de367e4",
    (7, 1): "32376bfd20d54865f3a45c370899e51156cb0cbc55a56394c894862eb4173e83",
    (8, 1): "54ad41fbc12c023cfcc0f63b6727e01a218509a93213167ba9c81f8b50250028",
    (9, 1): "f2ce56629b0c0ad6d5f67ef3c199814c1cfb7f95053513e879ba7be2953f26a9",
    (10, 1): "5404167656f824b5532393bd8adfc0dec4084c853fb2747fa14a7ccb9629d5aa",
    (11, 1): "83ddfa07d3bdb0c851e49440930696bacb9fb1f899c7c20e971764e8b90ccd89",
    (12, 1): "7a38c222579ee72ce0226b6f6c636574d1e519385c124b68640146fd74571d82",
    (30, 1): "150f464839f151012adced1272beffe3898fed6e655a1eed46fa7616aa2d2bf6",
    (33, 1): "07788593f2edf95cf0a564f4bf58323bf14b9d3fcb5bd9c118d1183efa4d3ddc",
    (36, 1): "02e01b5b523f6f47060d03d23bb6610e9916cc0a2b79e0184ae73e5547cd7870",
    (105, 1): "449c7a7ae768d9c4e9684e360114e164b8db847779ea7be69502eabdd8d2badb",
    (105, 2): "6f972f7576bb0aae305f3aa4114fa2d31b7578441ac71a904991f4fb0ba6294d",
    (109, 1): "5bc2ef3096b9dd7f2b50892084147b823457b788f6c9f48b8ce35c708cb3a65f",
    (1014, 1): "9212c27b83909f7c1dadf714fa648bd4384b546642d141e598ee50469a895797",
    (2014, 1): "bdcc68738391e813cf4a0ce02fd20f602fcdb036a2ea058dabf1e250450dc3d5",
    (3014, 1): "7c8c1f7bda1bc97a4e0333800b10544b854d8e2a92a44e6ad63bcf03062e4527",
}


def read():
    size, = struct.unpack(">I", sys.stdin.buffer.read(4))
    assert 0 < size <= 262144
    data = sys.stdin.buffer.read(size)
    assert len(data) == size
    return data


def send(data):
    sys.stdout.buffer.write(struct.pack(">I", len(data)) + data)
    sys.stdout.buffer.flush()


def control(body):
    send(json.dumps(body).encode())


def text(value):
    data = value.encode()
    assert len(data) < 128
    return bytes([len(data)]) + data


def pane_v1(kind, number, name):
    return bytes([kind, number]) + text(name) + empty_fields()


def pane_v2(kind, number, title, display_title):
    display = b"\0" if display_title is None else b"\1" + text(display_title)
    return bytes([kind, number]) + text(title) + display + empty_fields()


def empty_fields():
    # metadata, pane tabs, multipane, two rectangles and cursor, focus,
    # process (including settings and program status), group index and colors.
    return bytes(3 + 9 + 6 + 17 + 3)


def exchange(host, version):
    revisions = {1: 1, 2: 4, 3: 4, 4: 2, 5: 2, 6: version,
                 7: 1, 8: 1, 9: 1, 10: 1, 11: 1, 12: 1}
    individual = version <= 2
    if individual:
        revisions = {1: 1, 5: 2, 7: 1, 8: 1, 9: 1, 10: 1, 11: 1, 12: 1,
                     30: 1, 33: 1, 36: 1, 105: version, 109: 1,
                     1014: 1, 2014: 1, 3014: 1}
    capabilities = ["yinz-postcard/1"]
    if individual:
        capabilities.append("yinz-postcard-messages/1")
    offer = "PostcardMessages" if individual else "PostcardOffer"
    inventory = dict(exchange_id=1, envelope=1, revisions=[
        dict(id=k, revision=v, required=k < 100, identity=IDENTITIES[k, v])
        for k, v in revisions.items()
    ])
    selected = list(map(list, revisions.items()))
    if host:
        control({"Hello": dict(exchange_id=1, versions=[1],
                               limits=dict(max_frame=100663296, stderr_bound=65536,
                                           call_deadline=30000),
                               host=dict(name="pane-peer", version=str(version)))})
        assert set(capabilities) <= set(json.loads(read())["Ready"]["capabilities"])
        control({offer: inventory})
        choice = json.loads(read())["PostcardSelection"]
        assert choice["selected"] == selected
        other = choice["runner"]
    else:
        assert json.loads(read())["Hello"]["versions"] == [1]
        control({"Ready": dict(exchange_id=1, version=1,
                               runner=dict(name="pane-peer", version=str(version)),
                               capabilities=capabilities)})
        other = json.loads(read())[offer]
    assert other["exchange_id"] == other["envelope"] == 1
    assert all(row in other["revisions"] for row in inventory["revisions"])
    if not host:
        control({"PostcardSelection": dict(runner=inventory, selected=selected)})

    def frame(direction, key, body):
        data = struct.pack(">BBHH", 1, direction, key, revisions[key]) + body
        if host == (direction == 1):
            send(data)
        else:
            received = read()
            assert received == data, (received.hex(), data.hex())

    def finished(grant, loaded):
        frame(2, 30 if individual else 4, bytes([grant, 0, 0, loaded]) + bytes(6))

    def call(grant):
        return bytes([grant, 7, 1, 2, 0, 0, 0])

    frame(1, 1, bytes([2, 3]) + text('{"File":"/a"}') + bytes([7, 0, 1])
          + text("/a") + text("/") + text("yinz") + bytes(2) + text("null"))
    finished(2, False)
    frame(1, 5, call(3) + bytes([0, 1]))
    finished(3, True)
    if version in (1, 3):
        panes = [pane_v1(0, 4, "alpha"), pane_v1(1, 4, "beta"), pane_v1(0, 9, "gamma")]
    else:
        panes = [pane_v2(0, 4, "alpha", "A"), pane_v2(1, 4, "beta", None),
                 pane_v2(0, 9, "gamma", "Last")]
    if individual:
        # PaneUpdate/1 is a bare manifest. Revision 2 carries native event tags.
        tags = b"" if version == 1 else bytes([0, 0])
        frame(1, 105, call(4) + tags + bytes([1, 5, 3]) + b"".join(panes))
        # Actor, no permission ID, (2014,1), (3014,1), no completions,
        # direct command 1. The success echoes command 1014.
        frame(2, 1014, bytes([4, 1, 1, 2, 0, 0, 222, 15, 1, 198, 23, 1, 0, 0, 1]))
        frame(1, 2014, bytes([4, 5, 246, 7, 0, 1]) + text("1.0"))
        finished(5, True)
        # Same Update stream, Timer 0.25 as varint f64 bits.
        frame(1, 109, call(6) + bytes([0, 1, 11]) + bytes.fromhex("80808080808080e83f"))
        finished(6, True)
        return
    frame(1, 6, call(4) + bytes([0, 1, 5, 3]) + b"".join(panes))
    # Explicit actor 2 and a revision 4 model-bound callback.
    frame(2, 2, bytes([4, 1, 1, 2, 0, 0, 0, 0, 2]) + text('"GetYinzVersion"'))
    frame(1, 3, bytes([4, 5, 0, 0, 0, 2]) + text('"1.0"'))
    finished(5, True)
    frame(1, 7, call(6))
    finished(6, True)


exchange(sys.argv[1] == "host", int(sys.argv[2]))
