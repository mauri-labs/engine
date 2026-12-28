"""Run from Engine with Sculta, Chrome and the Web build toolchain installed."""

import json
import os
import subprocess
import sys
import tempfile
import base64
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from mauri_binary import ENGINE, mauri

with tempfile.TemporaryDirectory() as folder:
    root = Path(folder)
    env = dict(os.environ)
    env.setdefault("CARGO_TARGET_DIR", str(Path("target").resolve()))
    env["MAURI_SDK"] = str(ENGINE)
    binary = mauri()
    with subprocess.Popen(
        [binary, "mcp", folder],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
        env=env,
    ) as proc:
        proc.stdin.write(
            json.dumps(
                {
                    "jsonrpc": "2.0",
                    "id": 0,
                    "method": "initialize",
                    "params": {
                        "protocolVersion": "2025-11-25",
                        "capabilities": {},
                        "clientInfo": {"name": "agent-sculta", "version": "1"},
                    },
                }
            )
            + "\n"
        )
        proc.stdin.flush()
        json.loads(proc.stdout.readline())
        proc.stdin.write(
            json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}})
            + "\n"
        )
        proc.stdin.flush()

        def call(name, fail=False, **args):
            proc.stdin.write(
                json.dumps(
                    dict(
                        jsonrpc="2.0",
                        id=1,
                        method="tools/call",
                        params=dict(name=name, arguments=args),
                    )
                )
                + "\n"
            )
            proc.stdin.flush()
            result = json.loads(proc.stdout.readline())["result"]
            assert bool(result.get("isError")) == fail, str(result)[:300]
            if fail:
                assert "conflict" in result["content"][0]["text"].lower()
                return
            if name == "game_capture":
                image, meta = result["content"]
                assert base64.b64decode(image["data"]).startswith(b"\x89PNG")
                return json.loads(meta["text"])
            return json.loads(result["content"][0]["text"])

        call("project_new")
        path = "sources/frame.sculta"
        call(
            "write_file", path=path, content=Path("qa/fixtures/frame.sculta").read_text()
        )
        call("asset_import", path=path, preview=True)
        call("game_build")
        call("game_run")
        original = (root / "scene.json").read_bytes()
        doc = call("scene_inspect", id="player")
        args = dict(
            expectedRevision=doc["revision"],
            operations=[
                dict(
                    op="patch",
                    id="player",
                    values=dict(
                        shape="mesh", asset="assets/frame.glb", color=[1, 1, 1, 1]
                    ),
                )
            ],
        )
        plan = call("scene_apply", dryRun=True, **args)
        assert original == (root / "scene.json").read_bytes()
        change = call("scene_apply", **args)
        assert plan["proposedRevision"] == change["revision"]
        call("scene_apply", fail=True, **args)
        assert call("game_capture")["buildStatus"] == "stale"
        call("game_build")
        state = call("game_revision")
        assert (state["buildStatus"], state["sessionStatus"]) == ("matching", "stale")
        game = call("game_run")
        assert call("game_capture")["sessionStatus"] == "matching"
        assert '"triangles": 64' in json.dumps(game["stats"])
        other = call(
            "scene_apply",
            expectedRevision=change["revision"],
            operations=[dict(op="patch", id="player", values=dict(position=[1, 0, 0]))],
        )
        call("scene_undo", fail=True, checkpoint=change["checkpoint"])
        call("scene_undo", checkpoint=other["checkpoint"])
        call("scene_undo", checkpoint=change["checkpoint"])
        assert original == (root / "scene.json").read_bytes()
        print(
            "PASS",
            game["backend"],
            "64 triangles, stale export/session, conflicts, exact restore",
        )