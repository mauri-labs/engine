#!/usr/bin/env python3
"""Compare two frames with matching RGB(A) pixels and emit a JSON report."""
from __future__ import annotations

import argparse
import hashlib
import io
import json
import math
import sys
import warnings

try:
    from PIL import Image
except ImportError:  # pragma: no cover - environment without Pillow
    Image = None  # type: ignore[assignment]

SEP = (",", ":")
TINY_SIDE = 2
DEFAULT_MEAN = 3.0
DEFAULT_FRACTION = 0.03
DEFAULT_THRESHOLD = 25.0


def emit(payload: dict) -> None:
    sys.stdout.write(json.dumps(payload, separators=SEP, sort_keys=True) + "\n")


def report(
    *,
    ok: bool,
    reasons: list[str],
    base_digest: str | None = None,
    candidate_digest: str | None = None,
    mean_absolute: float | None = None,
    differing_fraction: float | None = None,
    p95: int | None = None,
    p99: int | None = None,
) -> dict:
    return {
        "baseDigest": base_digest,
        "candidateDigest": candidate_digest,
        "differingFraction": differing_fraction,
        "meanAbsolute": mean_absolute,
        "ok": ok,
        "p95": p95,
        "p99": p99,
        "reasons": reasons,
    }


def finite_number(value: object) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value)


def coerce_number(value: object) -> object:
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        return value
    if isinstance(value, str):
        try:
            return float(value)
        except ValueError:
            return value
    return value


def validate_thresholds(mean: object, fraction: object, threshold: object) -> list[str]:
    reasons: list[str] = []
    if not finite_number(mean) or mean < 0 or mean > 255:
        reasons.append("invalid-mean")
    if not finite_number(fraction) or fraction < 0 or fraction > 1:
        reasons.append("invalid-fraction")
    if not finite_number(threshold) or threshold < 0 or threshold > 255:
        reasons.append("invalid-threshold")
    return reasons


def digest_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def has_alpha(image: Image.Image) -> bool:
    if image.mode in ("RGBA", "LA", "PA"):
        return True
    if image.mode == "P" and "transparency" in image.info:
        return True
    bands = image.getbands()
    return "A" in bands or "a" in bands


def normalize(image: Image.Image, rgba: bool) -> Image.Image:
    return image.convert("RGBA" if rgba else "RGB")


def load_image(data: bytes) -> Image.Image:
    if Image is None:
        raise RuntimeError("pillow-missing")
    bomb = Image.DecompressionBombError
    warn = Image.DecompressionBombWarning
    with warnings.catch_warnings():
        warnings.simplefilter("error", warn)
        try:
            with Image.open(io.BytesIO(data)) as opened:
                width, height = opened.size
                pixels = width * height
                limit = Image.MAX_IMAGE_PIXELS
                if width <= 0 or height <= 0:
                    raise ValueError("empty")
                if limit is not None and pixels > limit:
                    raise bomb(f"image size {pixels} exceeds {limit}")
                opened.load()
                image = opened.copy()
        except warn as exc:
            raise bomb(str(exc)) from exc
    return image


def pixel_bytes(image: Image.Image) -> bytes:
    return image.tobytes()


def is_flat(raw: bytes, channels: int) -> bool:
    if not raw or channels <= 0 or len(raw) % channels:
        return True
    first = raw[:channels]
    return raw == first * (len(raw) // channels)


def is_fully_transparent(image: Image.Image) -> bool:
    if image.mode != "RGBA":
        return False
    alpha = image.getchannel("A").tobytes()
    return bool(alpha) and max(alpha) == 0


def classify_image(image: Image.Image, label: str) -> list[str]:
    reasons: list[str] = []
    width, height = image.size
    if width <= 0 or height <= 0:
        reasons.append(f"{label}-empty")
        return reasons
    if width < TINY_SIDE or height < TINY_SIDE:
        reasons.append(f"{label}-tiny")
    if is_fully_transparent(image):
        reasons.append(f"{label}-transparent")
    elif is_flat(pixel_bytes(image), len(image.getbands())):
        reasons.append(f"{label}-flat")
    return reasons


def percentile_from_hist(hist: list[int], count: int, pct: float) -> int:
    if count <= 0:
        return 0
    rank = max(0, min(count - 1, math.ceil(pct / 100.0 * count) - 1))
    seen = 0
    for value, freq in enumerate(hist):
        seen += freq
        if seen > rank:
            return value
    return 255


def compare_pixels(
    base: Image.Image,
    candidate: Image.Image,
    threshold: float,
) -> tuple[float, float, int, int]:
    channels = len(base.getbands())
    left = pixel_bytes(base)
    right = pixel_bytes(candidate)
    pixels = base.size[0] * base.size[1]
    total_abs = 0
    differing = 0
    hist = [0] * 256
    for index in range(pixels):
        offset = index * channels
        peak = 0
        for channel in range(channels):
            delta = abs(left[offset + channel] - right[offset + channel])
            total_abs += delta
            if delta > peak:
                peak = delta
        hist[peak] += 1
        if peak > threshold:
            differing += 1
    mean_absolute = total_abs / (pixels * channels)
    differing_fraction = differing / pixels
    return (
        mean_absolute,
        differing_fraction,
        percentile_from_hist(hist, pixels, 95),
        percentile_from_hist(hist, pixels, 99),
    )


def compare_bytes(
    base_data: bytes,
    candidate_data: bytes,
    mean: object,
    fraction: object,
    threshold: object,
) -> tuple[dict, int]:
    base_digest = digest_bytes(base_data)
    candidate_digest = digest_bytes(candidate_data)
    mean = coerce_number(mean)
    fraction = coerce_number(fraction)
    threshold = coerce_number(threshold)
    invalid = validate_thresholds(mean, fraction, threshold)
    if invalid:
        return report(ok=False, reasons=invalid, base_digest=base_digest, candidate_digest=candidate_digest), 1
    mean = float(mean)
    fraction = float(fraction)
    threshold = float(threshold)
    if Image is None:
        return report(
            ok=False,
            reasons=["pillow-missing"],
            base_digest=base_digest,
            candidate_digest=candidate_digest,
        ), 1

    reasons: list[str] = []
    loaded: dict[str, Image.Image] = {}
    for label, data in (("base", base_data), ("candidate", candidate_data)):
        if not data:
            reasons.append(f"{label}-empty")
            continue
        try:
            loaded[label] = load_image(data)
        except Image.DecompressionBombError:
            reasons.append(f"{label}-decompression-bomb")
        except ValueError as exc:
            reasons.append(f"{label}-empty" if str(exc) == "empty" else f"{label}-unreadable")
        except Exception:
            reasons.append(f"{label}-unreadable")
    if reasons:
        return report(
            ok=False,
            reasons=reasons,
            base_digest=base_digest,
            candidate_digest=candidate_digest,
        ), 1

    base_image = loaded["base"]
    candidate_image = loaded["candidate"]
    rgba = has_alpha(base_image) or has_alpha(candidate_image)
    base_image = normalize(base_image, rgba)
    candidate_image = normalize(candidate_image, rgba)
    reasons.extend(classify_image(base_image, "base"))
    reasons.extend(classify_image(candidate_image, "candidate"))
    if base_image.size != candidate_image.size:
        reasons.append("size-mismatch")
    if reasons:
        return report(
            ok=False,
            reasons=reasons,
            base_digest=base_digest,
            candidate_digest=candidate_digest,
        ), 1

    mean_absolute, differing_fraction, p95, p99 = compare_pixels(base_image, candidate_image, threshold)
    if mean_absolute > mean:
        reasons.append("mean")
    if differing_fraction > fraction:
        reasons.append("fraction")
    ok = not reasons
    payload = report(
        ok=ok,
        reasons=reasons,
        base_digest=base_digest,
        candidate_digest=candidate_digest,
        mean_absolute=mean_absolute,
        differing_fraction=differing_fraction,
        p95=p95,
        p99=p99,
    )
    return payload, 0 if ok else 1


def read_path(path: str) -> bytes:
    with open(path, "rb") as handle:
        return handle.read()


def encode_png(image: Image.Image) -> bytes:
    buffer = io.BytesIO()
    image.save(buffer, format="PNG")
    return buffer.getvalue()


def patterned(width: int, height: int, mode: str = "RGB") -> Image.Image:
    image = Image.new(mode, (width, height))
    pixels = image.load()
    for y in range(height):
        for x in range(width):
            color = ((x * 17) % 256, (y * 13) % 256, ((x + y) * 9) % 256)
            pixels[x, y] = color + ((255,) if mode == "RGBA" else ())
    return image


def self_test() -> int:
    if Image is None:
        emit({"ok": False, "reasons": ["pillow-missing"], "selfTest": True})
        return 1

    failures: list[str] = []

    def check(name: str, cond: bool) -> None:
        if not cond:
            failures.append(name)

    base = encode_png(patterned(16, 16))
    same = encode_png(patterned(16, 16))
    payload, code = compare_bytes(base, same, DEFAULT_MEAN, DEFAULT_FRACTION, DEFAULT_THRESHOLD)
    check("match", code == 0 and payload["ok"] is True and payload["reasons"] == [])
    check("match-metrics", payload["meanAbsolute"] == 0 and payload["differingFraction"] == 0)
    check("match-digests", payload["baseDigest"] == digest_bytes(base) and payload["candidateDigest"] == digest_bytes(same))
    check("match-percentiles", payload["p95"] == 0 and payload["p99"] == 0)

    changed = patterned(16, 16)
    pixel = changed.getpixel((3, 4))
    changed.putpixel((3, 4), (pixel[0] + 40 if pixel[0] <= 215 else pixel[0] - 40, pixel[1], pixel[2]))
    payload, code = compare_bytes(base, encode_png(changed), DEFAULT_MEAN, 0.0, DEFAULT_THRESHOLD)
    check(
        "one-pixel",
        code == 1
        and payload["reasons"] == ["fraction"]
        and payload["differingFraction"] == 1 / 256
        and payload["meanAbsolute"] == 40 / (256 * 3)
        and payload["p95"] == 0
        and payload["p99"] == 0,
    )

    payload, code = compare_bytes(base, encode_png(patterned(16, 15)), DEFAULT_MEAN, DEFAULT_FRACTION, DEFAULT_THRESHOLD)
    check("wrong-size", code == 1 and "size-mismatch" in payload["reasons"] and payload["meanAbsolute"] is None)

    transparent = Image.new("RGBA", (16, 16), (12, 34, 56, 0))
    payload, code = compare_bytes(base, encode_png(transparent), DEFAULT_MEAN, DEFAULT_FRACTION, DEFAULT_THRESHOLD)
    check("transparency", code == 1 and "candidate-transparent" in payload["reasons"])

    blank = encode_png(Image.new("RGB", (16, 16), (8, 8, 8)))
    payload, code = compare_bytes(blank, blank, DEFAULT_MEAN, DEFAULT_FRACTION, DEFAULT_THRESHOLD)
    check("blank", code == 1 and "base-flat" in payload["reasons"] and "candidate-flat" in payload["reasons"])

    tiny = encode_png(Image.new("RGB", (1, 1), (1, 2, 3)))
    payload, code = compare_bytes(tiny, tiny, DEFAULT_MEAN, DEFAULT_FRACTION, DEFAULT_THRESHOLD)
    check("tiny", code == 1 and "base-tiny" in payload["reasons"])

    payload, code = compare_bytes(base, same, -1, DEFAULT_FRACTION, DEFAULT_THRESHOLD)
    check("invalid-mean", code == 1 and payload["reasons"] == ["invalid-mean"])
    payload, code = compare_bytes(base, same, DEFAULT_MEAN, 1.5, DEFAULT_THRESHOLD)
    check("invalid-fraction", code == 1 and payload["reasons"] == ["invalid-fraction"])
    payload, code = compare_bytes(base, same, DEFAULT_MEAN, DEFAULT_FRACTION, 300)
    check("invalid-threshold", code == 1 and payload["reasons"] == ["invalid-threshold"])

    old_limit = Image.MAX_IMAGE_PIXELS
    try:
        Image.MAX_IMAGE_PIXELS = 16
        payload, code = compare_bytes(base, same, DEFAULT_MEAN, DEFAULT_FRACTION, DEFAULT_THRESHOLD)
        check("bomb", code == 1 and "base-decompression-bomb" in payload["reasons"])
    finally:
        Image.MAX_IMAGE_PIXELS = old_limit

    payload, code = compare_bytes(b"", b"", DEFAULT_MEAN, DEFAULT_FRACTION, DEFAULT_THRESHOLD)
    check("empty", code == 1 and "base-empty" in payload["reasons"] and "candidate-empty" in payload["reasons"])

    equal_delta = patterned(16, 16)
    pixel = equal_delta.getpixel((1, 1))
    equal_delta.putpixel((1, 1), (pixel[0], pixel[1], pixel[2] + 25))
    payload, code = compare_bytes(base, encode_png(equal_delta), DEFAULT_MEAN, 0.0, DEFAULT_THRESHOLD)
    check(
        "threshold-equal",
        code == 0 and payload["differingFraction"] == 0 and payload["ok"] is True,
    )

    payload, code = compare_bytes(base, same, float("nan"), DEFAULT_FRACTION, DEFAULT_THRESHOLD)
    check("nan-mean", code == 1 and payload["reasons"] == ["invalid-mean"])

    left = Image.new("RGB", (16, 16))
    right = Image.new("RGB", (16, 16))
    for y in range(16):
        for x in range(16):
            left.putpixel((x, y), (x, y, x + y))
            right.putpixel((x, y), (x + 10, y, x + y))
    payload, code = compare_bytes(
        encode_png(left),
        encode_png(right),
        DEFAULT_MEAN,
        DEFAULT_FRACTION,
        DEFAULT_THRESHOLD,
    )
    check("mean", code == 1 and payload["reasons"] == ["mean"] and payload["meanAbsolute"] == 10 / 3)

    if failures:
        emit({"ok": False, "failures": failures, "selfTest": True})
        return 1
    emit({"ok": True, "selfTest": True, "tests": 17})
    return 0


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", nargs="?")
    parser.add_argument("candidate", nargs="?")
    parser.add_argument("--mean", default=DEFAULT_MEAN)
    parser.add_argument("--fraction", default=DEFAULT_FRACTION)
    parser.add_argument("--threshold", default=DEFAULT_THRESHOLD)
    parser.add_argument("--self-test", action="store_true")
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    if args.self_test:
        return self_test()
    if not args.base or not args.candidate:
        emit(report(ok=False, reasons=["usage"]))
        return 2
    try:
        base_data = read_path(args.base)
        candidate_data = read_path(args.candidate)
    except OSError:
        emit(report(ok=False, reasons=["unreadable"]))
        return 1
    try:
        payload, code = compare_bytes(
            base_data,
            candidate_data,
            args.mean,
            args.fraction,
            args.threshold,
        )
    except Exception:
        emit(report(ok=False, reasons=["unreadable"]))
        return 1
    emit(payload)
    return code


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
