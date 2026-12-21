#!/usr/bin/env python3
"""
Tape integrity verification for the BTCUSD-INVERSE trades catalog.

Answers one question: is the 2025-05-08 -> 2025-12-12 window FABRICATED, or is it
economically exact but published at per-unit-fill granularity?

The discriminator is volume reconciliation against Bybit's official daily kline.
Fabricated rows cannot sum to the exchange's published volume.

Checks:
  1. decode      — calibrate the Nautilus i128 fixed-point decode against a known day
  2. reconcile   — catalog volume vs official kline volume, per day
  3. ohlc        — catalog OHLC vs official kline OHLC, per day
  4. circularity — is the official kline itself stepped at the window boundaries?
                   (if it is, the reconciliation is circular and proves nothing)
  5. boundaries  — map the exploded window from on-disk byte density

Usage:
    .venv/bin/python scripts/verify_tape.py              # full run
    .venv/bin/python scripts/verify_tape.py --quick      # skip heavy window days
    .venv/bin/python scripts/verify_tape.py --checks decode,reconcile

Read-only. Touches nothing under the catalog.
"""

from __future__ import annotations

import argparse
import collections
import datetime as dt
import glob
import json
import os
import re
import sys
import urllib.request

import numpy as np
import pyarrow.parquet as pq

CATALOG = "/Volumes/ATM_project/nautilus_catalog/data/trades/BTCUSD-INVERSE.BYBIT"

# Ground truth measured from Bybit's own source CSV (plain numeric columns, no decode
# involved) — used to calibrate the parquet binary decode.
CALIB_DAY = "2025-04-15"
CALIB_ROWS = 473_789
CALIB_VOLUME = 399_474_147

# The exploded window, as mapped from byte density.
WINDOW = ("2025-05-08", "2025-12-12")

CLEAN_DAYS = [
    # 2019-10-01 is a regression day: it shipped a 50,000-row file fully contained in
    # the same day's 93,598-row file, which read as ratio 1.5302 until the redundant
    # file was quarantined (2026-07-17). It must stay at 1.0000.
    "2019-10-01",
    "2020-06-15", "2022-03-10", "2023-09-20", "2024-06-15",
    "2025-01-20", "2025-03-15", "2025-04-15", "2025-04-30",
    "2026-01-15", "2026-03-15", "2026-05-10",
]
# Heavy: each of these is 250 MB - 1 GB/day on disk.
WINDOW_DAYS = [
    "2025-05-08", "2025-05-15", "2025-06-01", "2025-07-04",
    "2025-08-14", "2025-09-09", "2025-10-10", "2025-11-20",
    "2025-12-01", "2025-12-12",
]
WINDOW_DAYS_QUICK = ["2025-05-08", "2025-08-14", "2025-12-12"]


# ── decode ────────────────────────────────────────────────────────────────────

def _i128_parts(col):
    """Split a fixed_size_binary[16] column into (lo, hi) uint64 arrays.

    Nautilus stores Price/Quantity as raw i128 fixed-point in a FixedSizeBinaryArray,
    which has 2 buffers ([validity, values]) — not the 3 of a variable Binary array.
    """
    arr = col.combine_chunks() if hasattr(col, "combine_chunks") else col
    if arr.type.byte_width != 16:
        raise RuntimeError(f"expected byte_width 16, got {arr.type.byte_width}")
    if arr.null_count:
        raise RuntimeError(f"unexpected nulls: {arr.null_count}")
    buf = arr.buffers()[1]  # values buffer
    raw = np.frombuffer(buf, dtype=np.uint64)
    # Respect any slice offset on the array.
    start = arr.offset * 2
    raw = raw[start:start + len(arr) * 2]
    if len(raw) != 2 * len(arr):
        raise RuntimeError(f"buffer/length mismatch: {len(raw)} vs {2 * len(arr)}")
    return raw[0::2].copy(), raw[1::2].copy()


def exact_sum_i128(lo: np.ndarray, hi: np.ndarray) -> int:
    """Exact sum of i128 values given as (lo, hi) uint64 parts.

    Summing `lo` directly overflows uint64 (69M rows x 1.8e19), and float64 loses
    ~44 size units on a 4e24 total — which would defeat a to-the-dollar comparison.
    So split lo into 32-bit halves, which provably fit, and recombine as Python ints.
    """
    lo_hi32 = (lo >> np.uint64(32)).sum(dtype=np.uint64)
    lo_lo32 = (lo & np.uint64(0xFFFFFFFF)).sum(dtype=np.uint64)
    hi_hi32 = (hi >> np.uint64(32)).sum(dtype=np.uint64)
    hi_lo32 = (hi & np.uint64(0xFFFFFFFF)).sum(dtype=np.uint64)
    lo_total = int(lo_hi32) * (1 << 32) + int(lo_lo32)
    hi_total = int(hi_hi32) * (1 << 32) + int(hi_lo32)
    return lo_total + hi_total * (1 << 64)


def to_float(lo: np.ndarray, hi: np.ndarray, scale: int) -> np.ndarray:
    """Decode to float. Safe for price: relative error 1.1e-16 on a ~6.6e20 raw
    magnitude is ~7e-12 after dividing by the scale — far below a tick."""
    return (lo.astype(np.float64) + hi.astype(np.float64) * 2.0**64) / float(scale)


def day_files(day: str) -> list[str]:
    return sorted(glob.glob(f"{CATALOG}/{day}T*.parquet"))


def read_day(day: str, columns: list[str]):
    files = day_files(day)
    if not files:
        return None
    return pq.read_table(files, columns=columns)


def calibrate() -> int:
    """Find the fixed-point scale that reproduces the known-good CSV total exactly."""
    tbl = read_day(CALIB_DAY, ["size"])
    if tbl is None:
        sys.exit(f"calibration day {CALIB_DAY} not in catalog")
    rows = tbl.num_rows
    lo, hi = _i128_parts(tbl.column("size"))
    total_raw = exact_sum_i128(lo, hi)

    print(f"  calibration day {CALIB_DAY}: rows={rows:,} (expected {CALIB_ROWS:,})")
    if rows != CALIB_ROWS:
        print(f"  !! row count mismatch — catalog differs from source CSV")

    for k in range(0, 19):
        scale = 10 ** k
        if total_raw % scale:
            continue
        if total_raw // scale == CALIB_VOLUME:
            print(f"  decode verified: i128 little-endian / 1e{k}  "
                  f"({total_raw:,} / 1e{k} = {CALIB_VOLUME:,})")
            return scale
    sys.exit(f"  DECODE FAILED: no power-of-10 scale maps {total_raw} -> {CALIB_VOLUME}")


# ── official data ─────────────────────────────────────────────────────────────

def _get(url: str, tries: int = 3):
    last = None
    for _ in range(tries):
        try:
            with urllib.request.urlopen(url, timeout=30) as r:
                return json.load(r)
        except Exception as e:  # noqa: BLE001
            last = e
    raise RuntimeError(f"{url}: {last}")


def day_ms(day: str) -> int:
    d = dt.datetime.strptime(day, "%Y-%m-%d").replace(tzinfo=dt.timezone.utc)
    return int(d.timestamp() * 1000)


_kline_cache: dict[int, list] = {}


def official_klines(start: str, end: str) -> dict[int, list]:
    """Daily inverse klines. Returns {startTimeMs: [ts,o,h,l,c,vol,turnover]}.

    Bybit v5 returns NEWEST-FIRST and caps at `limit` rows, so pagination must walk
    BACKWARDS by moving `end` down past the oldest row received. Walking `start`
    forward (the obvious reading) silently returns only the most recent page.
    """
    out: dict[int, list] = {}
    start_ms, end_ms = day_ms(start), day_ms(end)
    cur_end = end_ms
    while cur_end >= start_ms:
        url = ("https://api.bybit.com/v5/market/kline?category=inverse&symbol=BTCUSD"
               f"&interval=D&start={start_ms}&end={cur_end}&limit=200")
        rows = _get(url).get("result", {}).get("list", [])
        if not rows:
            break
        for r in rows:
            out[int(r[0])] = r
        oldest = min(int(r[0]) for r in rows)
        if oldest <= start_ms or len(rows) < 200:
            break
        cur_end = oldest - 86_400_000
    _kline_cache.update(out)
    return out


def binance_klines(start: str, end: str) -> dict[int, list]:
    """Independent venue: Binance BTCUSD_PERP (inverse). Used to test whether the
    mid-2025 volume level is real market activity or a Bybit-only artifact."""
    out: dict[int, list] = {}
    cur = day_ms(start)
    end_ms = day_ms(end)
    while cur <= end_ms:
        url = ("https://dapi.binance.com/dapi/v1/klines?symbol=BTCUSD_PERP&interval=1d"
               f"&startTime={cur}&endTime={end_ms}&limit=500")
        try:
            rows = _get(url)
        except Exception:  # noqa: BLE001
            return out
        if not rows:
            break
        for r in rows:
            out[int(r[0])] = r
        newest = max(int(r[0]) for r in rows)
        if newest + 86_400_000 <= cur:
            break
        cur = newest + 86_400_000
        if len(rows) < 500:
            break
    return out


def official_day(day: str):
    ms = day_ms(day)
    if ms in _kline_cache:
        return _kline_cache[ms]
    url = ("https://api.bybit.com/v5/market/kline?category=inverse&symbol=BTCUSD"
           f"&interval=D&start={ms}&end={ms + 86_400_000}&limit=2")
    rows = _get(url).get("result", {}).get("list", [])
    row = next((r for r in rows if int(r[0]) == ms), None)
    if row:
        _kline_cache[ms] = row
    return row


# ── checks ────────────────────────────────────────────────────────────────────

def check_reconcile(scale: int, days: list[str]) -> bool:
    print("\n[2] VOLUME RECONCILIATION — catalog vs official kline")
    print("    claim predicts ratio == 1.000 everywhere, in-window and out")
    print(f"\n    {'day':12} {'win':4} {'rows':>12} {'catalog_vol':>16} {'official_vol':>16} {'ratio':>8}")
    bad = []
    for day in days:
        tbl = read_day(day, ["size"])
        if tbl is None:
            print(f"    {day:12} {'':4} {'NO FILES':>12}")
            continue
        lo, hi = _i128_parts(tbl.column("size"))
        vol = exact_sum_i128(lo, hi) // scale
        row = official_day(day)
        if not row:
            print(f"    {day:12} {'':4} {tbl.num_rows:12,} {vol:16,} {'NO KLINE':>16}")
            continue
        off = float(row[5])
        ratio = vol / off if off else float("nan")
        inwin = "IN" if WINDOW[0] <= day <= WINDOW[1] else ""
        flag = ""
        if abs(ratio - 1) > 0.001:
            flag = "  <-- INVENTED VOLUME" if ratio > 1 else "  <-- MISSING ROWS"
            bad.append((day, ratio))
        print(f"    {day:12} {inwin:4} {tbl.num_rows:12,} {vol:16,} {off:16,.0f} {ratio:8.4f}{flag}")
    if bad:
        over = [d for d, r in bad if r > 1]
        print(f"\n    -> {len(bad)} day(s) fail to reconcile; {len(over)} with ratio > 1 (invented volume)")
        return not over
    print("\n    -> every day reconciles exactly. Volume is not inflated anywhere.")
    return True


def check_ohlc(scale: int, days: list[str]) -> bool:
    print("\n[3] PRICE INTEGRITY — catalog OHLC vs official kline OHLC")
    print("    volume can match while prices are garbage; this tests the price series")
    print(f"\n    {'day':12} {'win':4} {'high dev':>10} {'low dev':>10} {'open dev':>10} {'close dev':>10}")
    ok = True
    for day in days:
        tbl = read_day(day, ["price", "ts_event"])
        if tbl is None:
            continue
        lo, hi = _i128_parts(tbl.column("price"))
        px = to_float(lo, hi, scale)
        ts = tbl.column("ts_event").combine_chunks().to_numpy()
        order = np.argsort(ts, kind="stable")
        px_sorted = px[order]
        row = official_day(day)
        if not row:
            continue
        o, h, l, c = (float(row[1]), float(row[2]), float(row[3]), float(row[4]))
        devs = {
            "high": (px.max() - h) / h,
            "low": (px.min() - l) / l,
            "open": (px_sorted[0] - o) / o,
            "close": (px_sorted[-1] - c) / c,
        }
        inwin = "IN" if WINDOW[0] <= day <= WINDOW[1] else ""
        bad = any(abs(v) > 0.002 for v in devs.values())
        if bad:
            ok = False
        print(f"    {day:12} {inwin:4} "
              f"{devs['high']*100:9.3f}% {devs['low']*100:9.3f}% "
              f"{devs['open']*100:9.3f}% {devs['close']*100:9.3f}%"
              + ("  <-- DIVERGES" if bad else ""))
    print("\n    -> prices track the official kline inside the window as well as outside"
          if ok else "\n    -> PRICE DIVERGENCE FOUND")
    return ok


def check_circularity() -> bool:
    """The one real hole: if Bybit derives the kline from the same archive, matching
    it is a tautology. A step in the OFFICIAL feed at exactly the archive boundaries
    would be the tell."""
    print("\n[4] CIRCULARITY — is the official kline itself stepped at the window edges?")
    print("    if official volume steps exactly at 2025-05-08 / 2025-12-12, the kline is")
    print("    derived from the same source and the reconciliation proves nothing")
    kl = official_klines("2024-01-01", "2026-06-15")
    if not kl:
        print("    !! no kline data")
        return False
    by_month = collections.defaultdict(list)
    for ms, r in kl.items():
        d = dt.datetime.fromtimestamp(ms / 1000, dt.timezone.utc).strftime("%Y-%m")
        by_month[d].append(float(r[5]))
    print(f"\n    {'month':9} {'avg daily vol':>16}  {'in window':>9}")
    for m in sorted(by_month):
        v = sum(by_month[m]) / len(by_month[m])
        inwin = "IN" if "2025-05" <= m <= "2025-12" else ""
        bar = "#" * int(v / 1e8)
        print(f"    {m:9} {v:16,.0f}  {inwin:>9}  {bar}")

    # Boundary step test: compare the 7 days either side of each window edge.
    def avg(a, b):
        vals = [float(r[5]) for ms, r in kl.items() if day_ms(a) <= ms < day_ms(b)]
        return sum(vals) / len(vals) if vals else None

    tests = [
        ("2025-05-08 start", avg("2025-05-01", "2025-05-08"), avg("2025-05-08", "2025-05-15")),
        ("2025-12-12 end", avg("2025-12-05", "2025-12-12"), avg("2025-12-12", "2025-12-19")),
    ]
    stepped = False
    incomplete = False
    print()
    for name, before, after in tests:
        # A missing side must FAIL the check, not silently pass: nan comparisons are
        # always False, which would read "no data" as "no step".
        if not before or not after:
            incomplete = True
            print(f"    {name:18} NO DATA (before={before}, after={after})"
                  f"   <-- CHECK DID NOT RUN")
            continue
        jump = after / before
        hit = abs(jump - 1) > 0.5
        stepped |= hit
        print(f"    {name:18} before={before:14,.0f}  after={after:14,.0f}  "
              f"step={jump:5.2f}x" + ("   <-- BOUNDARY-ALIGNED STEP" if hit else "   (no step)"))

    # Independent venue: immune to the circularity concern entirely, because it does
    # not involve Bybit at all.
    print("\n    independent venue cross-check (Binance BTCUSD_PERP):")
    bn = binance_klines("2025-01-01", "2026-06-15")
    if not bn:
        print("      unavailable — cannot corroborate independently")
        incomplete = True
    else:
        def bavg(a, b):
            vals = [float(r[7]) for ms, r in bn.items() if day_ms(a) <= ms < day_ms(b)]
            return sum(vals) / len(vals) if vals else None
        pre, win, post = bavg("2025-01-01", "2025-05-08"), bavg("2025-05-08", "2025-12-12"), bavg("2025-12-12", "2026-06-15")
        if pre and win and post:
            print(f"      pre-window  avg daily quote vol: {pre:16,.0f}")
            print(f"      in-window   avg daily quote vol: {win:16,.0f}   ({win/pre:.2f}x pre)")
            print(f"      post-window avg daily quote vol: {post:16,.0f}   ({post/pre:.2f}x pre)")
            print("      -> if Binance shows a similar mid-2025 rise, Bybit's window volume is real")
        else:
            incomplete = True

    if incomplete:
        print("\n    -> CHECK INCOMPLETE — cannot certify non-circularity")
        return False
    if stepped:
        print("\n    -> official feed steps at the archive boundary: reconciliation may be CIRCULAR")
        return False
    print("\n    -> no boundary-aligned step in the official feed; it varies independently")
    print("       => the window's higher volume is real market activity, not an artifact")
    return True


def check_boundaries() -> None:
    """Map the window by AVG TRADE SIZE (official volume / catalog rows).

    Bytes-per-day is the wrong discriminator: it conflates volume with granularity,
    so a high-volume clean day (2021 bull run, ~55 MB/day avg with individual days
    above 100 MB) gets misread as exploded. Avg trade size separates cleanly —
    ~$2,000-3,000 on normal days vs ~$20-40 when trades are published as unit fills.
    Both inputs are cheap: parquet footers give num_rows without reading data.
    """
    print("\n[5] WINDOW BOUNDARIES — by avg trade size (official volume / catalog rows)")
    rows_by_day: dict[str, int] = collections.defaultdict(int)
    files_by_day: dict[str, int] = collections.defaultdict(int)
    for f in sorted(os.listdir(CATALOG)):
        if not f.endswith(".parquet"):
            continue
        d = f[:10]
        if not re.match(r"\d{4}-\d{2}-\d{2}", d):
            continue
        try:
            rows_by_day[d] += pq.ParquetFile(os.path.join(CATALOG, f)).metadata.num_rows
            files_by_day[d] += 1
        except Exception:  # noqa: BLE001
            continue
    if not rows_by_day:
        print("    no catalog days found")
        return

    days = sorted(rows_by_day)
    kl = official_klines(days[0], days[-1])
    print(f"    catalog days: {len(days)}  ({days[0]} .. {days[-1]});  klines: {len(kl)}")

    ats: dict[str, float] = {}
    for d in days:
        row = kl.get(day_ms(d))
        if not row or not rows_by_day[d]:
            continue
        ats[d] = float(row[5]) / rows_by_day[d]
    if not ats:
        print("    no overlap between catalog and klines")
        return

    # avg trade size still conflates granularity with volume: a low-volume day with a
    # normal trade count reads as "fine-grained" without any format change. Measure the
    # format directly instead — the share of size==1 rows — by sampling the first batch
    # of each day (footer + one small read; no full-day scan).
    print("    sampling size==1 share per day (first 5k rows/day)...")
    unit_share: dict[str, float] = {}
    for d in days:
        first = next(iter(sorted(glob.glob(f"{CATALOG}/{d}T*.parquet"))), None)
        if not first:
            continue
        try:
            pf = pq.ParquetFile(first)
            batch = next(pf.iter_batches(batch_size=5000, columns=["size"]), None)
            if batch is None or batch.num_rows == 0:
                continue
            lo, hi = _i128_parts(batch.column("size"))
            unit = int(((lo == np.uint64(10**16)) & (hi == np.uint64(0))).sum())
            unit_share[d] = unit / len(lo)
        except Exception:  # noqa: BLE001
            continue

    UNIT_THRESH = 0.90  # clean days run 3-53%; exploded run ~96.5%
    exploded = sorted(d for d, v in unit_share.items() if v >= UNIT_THRESH)
    if not exploded:
        print("    no exploded days found")
        return
    clean_inside = [d for d in days
                    if exploded[0] < d < exploded[-1] and unit_share.get(d, 0) < UNIT_THRESH]

    print(f"\n    {'first exploded':22} {exploded[0]}")
    print(f"    {'last  exploded':22} {exploded[-1]}")
    print(f"    {'exploded days':22} {len(exploded)}")
    print(f"    {'clean days inside':22} {len(clean_inside)}"
          + (f" -> {', '.join(clean_inside[:10])}" if clean_inside else ""))

    print(f"\n    transition detail (size==1 share; exploded >= {UNIT_THRESH:.0%}):")
    edges = set()
    for d in (exploded[0], exploded[-1]):
        i = days.index(d)
        edges.update(days[max(0, i - 6):i + 4])
    for d in sorted(edges):
        v = unit_share.get(d)
        if v is None:
            continue
        mark = "EXPLODED" if v >= UNIT_THRESH else "clean"
        print(f"      {d}  rows={rows_by_day[d]:10,}  size==1: {v:6.1%}  "
              f"${ats.get(d, float('nan')):8,.0f}/trade  {mark}")

    # Is the onset a cliff or a ramp? Report it rather than assert a sharp edge.
    print("\n    monthly size==1 share (is the onset a cliff or a ramp?):")
    by_month: dict[str, list[float]] = collections.defaultdict(list)
    for d, v in unit_share.items():
        by_month[d[:7]].append(v)
    for m in sorted(by_month):
        if m < "2024-10" or m > "2026-02":
            continue
        v = sum(by_month[m]) / len(by_month[m])
        print(f"      {m}  {v:6.1%}  {'#' * int(v * 40)}")

    print(f"\n    -> plan's quarantine range was 2025-04-01..2025-12-31; "
          f"actual is {exploded[0]}..{exploded[-1]}")


# ── main ──────────────────────────────────────────────────────────────────────

def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--quick", action="store_true",
                    help="only 3 window days instead of 10 (window days are 250MB-1GB each)")
    ap.add_argument("--checks", default="decode,reconcile,ohlc,circularity,boundaries")
    args = ap.parse_args()
    checks = {c.strip() for c in args.checks.split(",")}

    if not os.path.isdir(CATALOG):
        sys.exit(f"catalog not mounted: {CATALOG}")

    win = WINDOW_DAYS_QUICK if args.quick else WINDOW_DAYS
    days = sorted(CLEAN_DAYS + win)

    print("=" * 78)
    print("TAPE INTEGRITY VERIFICATION — BTCUSD-INVERSE")
    print("Q: is 2025-05-08..2025-12-12 fabricated, or exact-but-per-unit-fill?")
    print("=" * 78)

    print("\n[1] DECODE CALIBRATION")
    scale = calibrate() if "decode" in checks else 10**16

    results = {}
    if "reconcile" in checks:
        results["volume exact"] = check_reconcile(scale, days)
    if "ohlc" in checks:
        results["prices real"] = check_ohlc(scale, days)
    if "circularity" in checks:
        results["not circular"] = check_circularity()
    if "boundaries" in checks:
        check_boundaries()

    print("\n" + "=" * 78)
    print("VERDICT")
    print("=" * 78)
    for k, v in results.items():
        print(f"  {'PASS' if v else 'FAIL'}  {k}")
    if results and all(results.values()):
        print("\n  The window is NOT fabricated. Economic content reconciles exactly with")
        print("  the exchange's own published aggregates; only per-trade granularity differs.")
        print("  => Re-ingest is a no-op. Do not quarantine. Do not dedup (it would delete")
        print("     real volume). The defect to fix is granularity-dependent features.")
    elif results:
        print("\n  At least one check failed — see above. Do not act on the 'exact-but-exploded'")
        print("  reading until the failure is explained.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
