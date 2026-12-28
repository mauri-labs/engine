"""Build the public calibration game with notices, then replay its ZIP elsewhere."""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from mauri_binary import game_route, mauri
from package import archive, notices, web_entries

trial, out = (Path(p).resolve() for p in sys.argv[1:])
report = json.loads((trial / "report.json").read_text())
if report["kind"] != "scripted" or not report["technicalPass"]:
    raise ValueError("Only package a passing public reference run")
sdk = trial / "sdk"
if subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=sdk, text=True).strip() != report["revision"]:
    raise ValueError("SDK revision changed")
with tempfile.TemporaryDirectory() as tmp:
    base = Path(tmp).resolve()
    clone = base / "sdk"
    subprocess.run(["git", "clone", "-q", "--no-hardlinks", str(sdk), str(clone)], check=True)
    subprocess.run(["bun", "install", "--frozen-lockfile", "--ignore-scripts"], cwd=clone / "tools", check=True)
    game = base / "game"
    shutil.copytree(trial / "game", game, ignore=shutil.ignore_patterns("target", "dist", ".engine-cache", "captures"))
    entries = web_entries(game, notices(game, "blank-game", clone), clone)
    if entries["author-revision.txt"][0].decode().strip() != report["gameRevision"]:
        raise ValueError("Game sources changed after grading")
    for name, (data, _) in entries.items():
        if any(str(p).encode() in data for p in (base, trial, Path.home())):
            raise ValueError(f"Local path in {name}")
    name = "lighthouse-cafe-web.zip"
    archive(base, name, entries)
    moved = base / "relocated"
    with zipfile.ZipFile(base / name) as z:
        if z.testzip():
            raise ValueError("CRC mismatch")
        z.extractall(moved / "dist")
    env = dict(os.environ)
    env["MAURI_SDK"] = str(clone)
    replay = game_route(
        mauri(clone),
        moved,
        trial / "tour.json",
        {"renderer": "webgl2", "trace": False},
        env=env,
        cwd=clone,
    )
    if not replay["passed"]:
        raise ValueError(replay["failure"])
    out.mkdir(parents=True, exist_ok=True)
    for path in [name, name + ".sha256"]:
        shutil.copyfile(base / path, out / path)
    result = dict(revision=report["revision"], files=len(entries), tick=replay["tick"],
                  environment=replay["environment"], sha256=(out / (name + ".sha256")).read_text().split()[0])
    (out / "relocated.json").write_text(json.dumps(result, indent=2) + "\n")
