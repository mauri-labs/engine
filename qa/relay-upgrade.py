"""Replay an old game after swapping the SDK, preserving its exact source and save."""
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sdk = Path(__file__).resolve().parents[1]
def git(*args):
    return subprocess.check_output(["git", *args], cwd=sdk)

old, new = [git("rev-parse", ref + "^{commit}").decode().strip() for ref in sys.argv[1:3]]
with tempfile.TemporaryDirectory() as tmp:
    base = Path(tmp)
    for name, commit in [("old", old), ("new", new)]:
        root = base / name
        root.mkdir()
        for rev, paths in [(commit, ["crates", "tools", "web", "Cargo.toml", "Cargo.lock"]), (old, ["examples/relay"])]:
            subprocess.run(["tar","-x","-C",root],input=git("archive",rev,*paths),check=True)
        (root / "tools/node_modules").symlink_to(sdk / "tools/node_modules",target_is_directory=True)
        game = root / "examples/relay"
        (game / "examples").mkdir()
        shutil.copyfile(sdk / "qa/relay-upgrade.rs",game / "examples/upgrade.rs")
        subprocess.run(["bun","-e",
            "import {prepareSceneContent} from './tools/project.mjs';import {resolve} from 'node:path';await prepareSceneContent(resolve('examples/relay'),resolve('examples/relay/cooked'))"],
            cwd=root,check=True)
        args = ["cargo","+stable","run","--quiet","--example","upgrade"]
        if name == "new":
            args.extend(["--",checkpoint])
        subprocess.run(args,cwd=game,check=True)
        finish = json.loads((game/"finish.json").read_text())
        if name == "old":
            checkpoint = game/"checkpoint.json"
            expected = finish
        elif finish != expected:
            raise ValueError("Restored game diverged from uninterrupted play")
    saved = json.loads(checkpoint.read_text())
    if not saved["state"]["lit"] or saved["tick"] != 19 or finish["tick"] != 37:
        raise ValueError("Unexpected checkpoint or finish")
    print(json.dumps(dict(old=old,new=new,checkpoint=saved,finish=finish,status="won",
                          futureRejected=True,matchedUninterrupted=True),indent=2))
