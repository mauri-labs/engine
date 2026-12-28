#!/usr/bin/env python3
"""Compare two directory trees of newline-delimited per-tick JSON traces."""
from __future__ import annotations

import argparse
import contextlib
import io
import json
import os
import stat
import sys
import tempfile
from pathlib import Path

MAX_RECORD = 1 << 20
MAX_TRACE = 64 << 20
SEP = (",", ":")


class CompareError(Exception):
    def __init__(self, message: str, **extra: object) -> None:
        super().__init__(message)
        self.message = message
        self.extra = extra


def emit(payload: dict) -> None:
    sys.stdout.write(json.dumps(payload, separators=SEP, sort_keys=True, ensure_ascii=False) + "\n")


def fail(message: str, **extra: object) -> None:
    raise CompareError(message, **extra)


def reject_constant(value: str) -> None:
    fail("non-json", detail=value)


def object_pairs(pairs: list[tuple[str, object]]) -> dict:
    out: dict = {}
    for key, value in pairs:
        if key in out:
            fail("malformed", detail="duplicate-key")
        out[key] = value
    return out


def require_root(path: Path) -> Path:
    try:
        mode = path.lstat().st_mode
    except FileNotFoundError:
        fail("missing", path=str(path))
    except OSError:
        fail("missing", path=str(path), detail="unreadable")
    if stat.S_ISLNK(mode):
        fail("symlink", path=str(path))
    if not stat.S_ISDIR(mode):
        fail("malformed", path=str(path), detail="not-a-directory")
    return path


def collect_files(root: Path) -> dict[str, Path]:
    files: dict[str, Path] = {}

    def onerror(err: OSError) -> None:
        name = err.filename
        fail("missing", path=str(name) if name is not None else str(root), detail="unreadable")

    for dirpath, dirnames, filenames in os.walk(root, onerror=onerror, followlinks=False):
        dirnames.sort()
        filenames.sort()
        base = Path(dirpath)
        for name in dirnames + filenames:
            entry = base / name
            rel = entry.relative_to(root).as_posix()
            try:
                mode = entry.lstat().st_mode
            except OSError:
                fail("missing", path=rel)
            if stat.S_ISLNK(mode):
                fail("symlink", path=rel)
            if name in dirnames and not stat.S_ISDIR(mode):
                fail("malformed", path=rel, detail="not-a-directory")
        for name in filenames:
            entry = base / name
            rel = entry.relative_to(root).as_posix()
            try:
                mode = entry.lstat().st_mode
            except OSError:
                fail("missing", path=rel)
            if not stat.S_ISREG(mode):
                fail("malformed", path=rel, detail="not-a-file")
            files[rel] = entry
    if not files:
        fail("empty", path=str(root))
    return files


def parse_record(rec: bytes, rel: str, tick: int) -> dict:
    try:
        text = rec.decode("utf-8")
    except UnicodeDecodeError:
        fail("non-json", key=rel, tick=tick)
    try:
        value = json.loads(text, object_pairs_hook=object_pairs, parse_constant=reject_constant)
    except CompareError:
        raise
    except json.JSONDecodeError:
        fail("non-json", key=rel, tick=tick)
    if not isinstance(value, dict):
        fail("malformed", key=rel, tick=tick, detail="not-an-object")
    return value


def next_record(stream, rel: str, tick: int) -> bytes:
    raw = stream.readline(MAX_RECORD + 2)
    if stream.tell() > MAX_TRACE:
        fail("malformed", key=rel, tick=tick, detail="trace-too-large")
    if len(raw.removesuffix(b"\n")) > MAX_RECORD:
        fail("malformed", key=rel, tick=tick, detail="record-too-large")
    if raw == b"\n" or (not raw and tick == 0):
        fail("malformed", key=rel, tick=tick, detail="empty-record")
    return raw


def first_field(left: dict, right: dict) -> str | None:
    for key in sorted(set(left) | set(right)):
        if key not in left or key not in right or left[key] != right[key]:
            return key
    return None


def compare_trees(base: Path, candidate: Path) -> tuple[dict, int]:
    base_root = require_root(base)
    cand_root = require_root(candidate)
    base_files = collect_files(base_root)
    cand_files = collect_files(cand_root)
    base_keys = set(base_files)
    cand_keys = set(cand_files)
    if base_keys != cand_keys:
        missing = sorted(base_keys - cand_keys)
        extra = sorted(cand_keys - base_keys)
        key = (missing or extra)[0]
        fail("missing", key=key, files=len(base_keys | cand_keys))
    keys = sorted(base_keys)
    ticks = 0
    first: dict | None = None
    for rel in keys:
        with base_files[rel].open("rb") as left, cand_files[rel].open("rb") as right:
            tick = 0
            while True:
                a = next_record(left, rel, tick)
                b = next_record(right, rel, tick)
                if not a and not b:
                    break
                if not a or not b:
                    fail("unequal-ticks", key=rel, files=len(keys), ticks=ticks)
                parsed_a = parse_record(a, rel, tick)
                if a != b:
                    parsed_b = parse_record(b, rel, tick)
                    if first is None:
                        first = {"key": rel, "tick": tick, "field": first_field(parsed_a, parsed_b) or "raw"}
                ticks += 1
                tick += 1
    summary = {"equal": first is None, "files": len(keys), "ticks": ticks}
    if first is not None:
        summary.update(first)
        return summary, 1
    return summary, 0


def write_trace(path: Path, rows: list[dict]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(b"".join(json.dumps(row, separators=SEP, sort_keys=True).encode("utf-8") + b"\n" for row in rows))


def self_test() -> int:
    failures: list[str] = []

    def check(name: str, cond: bool) -> None:
        if not cond:
            failures.append(name)

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        base = root / "base"
        cand = root / "cand"
        write_trace(base / "a.jsonl", [{"tick": 0, "x": 1}, {"tick": 1, "x": 2}])
        write_trace(base / "sub" / "b.jsonl", [{"tick": 0, "y": 3}])
        write_trace(cand / "a.jsonl", [{"tick": 0, "x": 1}, {"tick": 1, "x": 2}])
        write_trace(cand / "sub" / "b.jsonl", [{"tick": 0, "y": 3}])
        summary, code = compare_trees(base, cand)
        check("match", code == 0 and summary == {"equal": True, "files": 2, "ticks": 3})

        write_trace(cand / "a.jsonl", [{"tick": 0, "x": 1}, {"tick": 1, "x": 9}])
        summary, code = compare_trees(base, cand)
        check(
            "field",
            code == 1
            and summary.get("equal") is False
            and summary.get("key") == "a.jsonl"
            and summary.get("tick") == 1
            and summary.get("field") == "x",
        )

        write_trace(cand / "a.jsonl", [{"tick": 0, "x": 1}, {"tick": 1, "x": 2}])
        (cand / "a.jsonl").write_bytes(b'{"tick":0,"x":1}\n{"x":2,"tick":1}\n')
        summary, code = compare_trees(base, cand)
        check("raw", code == 1 and summary.get("field") == "raw" and summary.get("key") == "a.jsonl")

        (cand / "a.jsonl").write_bytes(b'{"tick":0,"x":1}\nnot-json\n')
        try:
            compare_trees(base, cand)
            check("non-json", False)
        except CompareError as exc:
            check("non-json", exc.message == "non-json")

        write_trace(cand / "a.jsonl", [{"tick": 0, "x": 1}])
        try:
            compare_trees(base, cand)
            check("ticks", False)
        except CompareError as exc:
            check("ticks", exc.message == "unequal-ticks")

        write_trace(cand / "a.jsonl", [{"tick": 0, "x": 1}, {"tick": 1, "x": 2}])
        (cand / "extra.jsonl").write_bytes(b'{"tick":0}\n')
        try:
            compare_trees(base, cand)
            check("extra", False)
        except CompareError as exc:
            check("extra", exc.message == "missing")
        (cand / "extra.jsonl").unlink()

        (cand / "sub" / "b.jsonl").unlink()
        try:
            compare_trees(base, cand)
            check("missing-file", False)
        except CompareError as exc:
            check("missing-file", exc.message == "missing")
        write_trace(cand / "sub" / "b.jsonl", [{"tick": 0, "y": 3}])

        empty = root / "empty"
        empty.mkdir()
        try:
            compare_trees(empty, cand)
            check("empty", False)
        except CompareError as exc:
            check("empty", exc.message == "empty")

        for folder in base, cand:
            (folder / "blank").touch()
        try:
            compare_trees(base, cand)
            check("empty-record", False)
        except CompareError as exc:
            check("empty-record", exc.extra.get("detail") == "empty-record")
        for folder in base, cand:
            (folder / "blank").unlink()

        huge = root / "huge-base"
        huge_c = root / "huge-cand"
        write_trace(huge / "t.jsonl", [{"tick": 0}])
        (huge_c / "t.jsonl").parent.mkdir(parents=True, exist_ok=True)
        (huge_c / "t.jsonl").write_bytes(b'{"pad":"' + (b"a" * (MAX_RECORD)) + b'"}\n')
        try:
            compare_trees(huge, huge_c)
            check("limit", False)
        except CompareError as exc:
            check("limit", exc.message == "malformed")

        link_base = root / "link-base"
        link_cand = root / "link-cand"
        write_trace(link_base / "t.jsonl", [{"tick": 0}])
        write_trace(link_cand / "t.jsonl", [{"tick": 0}])
        os.symlink("t.jsonl", link_cand / "alias.jsonl")
        try:
            compare_trees(link_base, link_cand)
            check("symlink", False)
        except CompareError as exc:
            check("symlink", exc.message == "symlink")

        try:
            compare_trees(root / "no-such-base", cand)
            check("missing-root", False)
        except CompareError as exc:
            check("missing-root", exc.message == "missing")

        write_trace(cand / "a.jsonl", [{"tick": 0, "x": 1}, {"tick": 1, "x": 2}])
        raw = (cand / "a.jsonl").read_bytes()
        check("newline-fixture", raw.endswith(b"\n"))
        (cand / "a.jsonl").write_bytes(raw[:-1])
        summary, code = compare_trees(base, cand)
        check(
            "trailing-newline",
            code == 1
            and summary.get("equal") is False
            and summary.get("key") == "a.jsonl"
            and summary.get("field") == "raw",
        )
        write_trace(cand / "a.jsonl", [{"tick": 0, "x": 1}, {"tick": 1, "x": 2}])

        write_trace(cand / "sub" / "b.jsonl", [{"tick": 0, "y": 4}])
        summary, code = compare_trees(base, cand)
        check(
            "nested",
            code == 1
            and summary.get("key") == "sub/b.jsonl"
            and summary.get("tick") == 0
            and summary.get("field") == "y",
        )
        write_trace(cand / "sub" / "b.jsonl", [{"tick": 0, "y": 3}])

        def invoke(argv: list[str]) -> tuple[int, str]:
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                code = main(argv)
            return code, buf.getvalue()

        code, out = invoke([str(base), str(cand)])
        payload = json.loads(out)
        compact = json.dumps(payload, separators=SEP, sort_keys=True, ensure_ascii=False) + "\n"
        check("cli-match", code == 0 and payload == {"equal": True, "files": 2, "ticks": 3} and out == compact)

        code, out = invoke([str(base), str(root / "no-such-base")])
        payload = json.loads(out)
        check("cli-missing", code == 1 and payload.get("equal") is False and payload.get("error") == "missing")

    if failures:
        emit({"equal": False, "failed": failures, "selfTest": True})
        return 1
    emit({"equal": True, "selfTest": True, "tests": 17})
    return 0


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", nargs="?")
    parser.add_argument("candidate", nargs="?")
    parser.add_argument("--self-test", action="store_true")
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    if args.self_test:
        return self_test()
    if not args.base or not args.candidate:
        emit({"equal": False, "error": "usage"})
        return 2
    try:
        summary, code = compare_trees(Path(args.base), Path(args.candidate))
    except CompareError as exc:
        payload = {"equal": False, "error": exc.message}
        payload.update(exc.extra)
        emit(payload)
        return 1
    except Exception:
        emit({"equal": False, "error": "malformed"})
        return 1
    emit(summary)
    return code


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
