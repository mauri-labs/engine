"""Verify asset_kit through CLI and MCP with a generated GLB. No network or game data."""
import json
import struct


def sheet():
    # Two tetrahedra, both missing one face.
    v = [(x + dx, y, z) for dx in (-2, 1)
         for x, y, z in [(0, 0, 0), (1, 0, 0), (0, 1, 0), (0, 0, 1)]]
    raw = b"".join(struct.pack("<3f", *p) for p in v)
    raw += struct.pack("<18H", *(i + d for d in (0, 4) for i in (0, 1, 3, 1, 2, 3, 2, 0, 3)))
    doc = dict(asset=dict(version="2.0"), scene=0, scenes=[dict(nodes=[0])],
               nodes=[dict(mesh=0)], buffers=[dict(byteLength=len(raw))],
               meshes=[dict(primitives=[dict(attributes={"POSITION": 0}, indices=1)])],
               bufferViews=[dict(buffer=0, byteLength=96), dict(buffer=0, byteOffset=96, byteLength=36)],
               accessors=[dict(bufferView=0, componentType=5126, count=8, type="VEC3",
                               min=[-2, 0, 0], max=[2, 1, 1]),
                          dict(bufferView=1, componentType=5123, count=18, type="SCALAR")])
    data = json.dumps(doc).encode()
    data += b" " * (-len(data) % 4)
    return (struct.pack("<4sIII4s", b"glTF", 2, 28 + len(data) + len(raw), len(data), b"JSON")
            + data + struct.pack("<I4s", len(raw), b"BIN\0") + raw)


def exercise(pair):
    def request(*steps, dry=False):
        return pair.call("asset_kit", dict(steps=steps, dryRun=dry))

    path = "input.glb"
    plan = dict(op="plan", path=path, ids=["box", "bag"], columns=2, triangleBudget=3000)
    result = request(plan)["steps"][0]
    assert result["meanTriangles"] == 1500 and "box, bag" in result["prompt"]
    pair.write(path, sheet())
    audit = result["audit"]
    before = request(audit)["steps"][0]
    assert [c['boundaryEdges'] for c in before['layout']['cells']] == [3, 3]
    split = dict(audit, op="split", directory="out", normalize=True, sha256=before["sourceSha256"])
    repair = dict(path="out/box.glb", op="repair", maxSpan=1.1, maxEdges=3, output="fixed.glb")
    preview = request(split, repair, dry=True)
    assert preview["written"] == 0 and preview["steps"][1]["after"]["boundaryEdges"] == 0
    assert all(not (p / "out/box.glb").exists() for p in pair.paths)
    for bad in [dict(split, directory="../out"), dict(split, ids=["item", "ITEM"]),
                dict(split, sha256="stale"), dict(split, ids=["box", "bag", "missing"], columns=3),
                dict(split, select=["bad"]), dict(split, nomalize=True),
                dict(op="audit", path="missing.glb"), dict(op="inspect", path="../outside.glb")]:
        pair.reject("asset_kit", dict(steps=[bad]))
    pair.reject("asset_kit", dict(steps=[split, dict(repair, output=path)]))
    assert all(not (p / "out/box.glb").exists() for p in pair.paths)
    result = request(split, repair)
    assert result["written"] == 3 and result["steps"] == preview["steps"]
    assert request(dict(op="audit", path="fixed.glb"))["steps"][0]["triangles"] == 4
    pair.reject("asset_kit", dict(steps=[split]))
    assert pair.read(path) == sheet()
    subset = dict(audit, op="split", select=["bag"], output="item.glb")
    assert request(subset)["written"] == 1
    assert request(dict(op="audit", path="item.glb"))["steps"][0]["triangles"] == 3
    assert request(dict(op="lod", path="fixed.glb", ratio=.75, output="low.glb"))["written"] == 1
