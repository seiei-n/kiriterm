#!/usr/bin/env python3
"""Reproducible terminal emulator benchmark for KiriTerm vs iTerm2 (and others).

Usage:
  # Run inside the current terminal:
  python3 scripts/bench.py run

  # Run automated side-by-side comparison (KiriTerm vs iTerm2, optional Ghostty):
  python3 scripts/bench.py compare
  python3 scripts/bench.py compare --include-ghostty
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import select
import statistics
import subprocess
import sys
import tempfile
import termios
import time
import tty
from pathlib import Path

FIXTURE_DIR = Path(tempfile.gettempdir()) / "kiriterm-bench-fixtures"


def ensure_fixtures() -> dict[str, Path]:
    FIXTURE_DIR.mkdir(parents=True, exist_ok=True)
    specs: dict[str, Path] = {
        "ascii": FIXTURE_DIR / "ascii.bin",
        "truecolor": FIXTURE_DIR / "truecolor.bin",
        "unicode": FIXTURE_DIR / "unicode.bin",
        "scroll_sgr": FIXTURE_DIR / "scroll_sgr.bin",
    }

    if not specs["ascii"].exists():
        # 120,000 lines x 80 bytes (~9.6 MB) plain ASCII flood
        line = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ!@#$%^&*()-+=_\r\n"
        data = (line * 120_000).encode("ascii")
        specs["ascii"].write_bytes(data)

    if not specs["truecolor"].exists():
        # 40,000 lines of 24-bit Truecolor SGR escapes (~5.5 MB)
        lines = []
        for i in range(40_000):
            r = (i * 7) % 256
            g = (i * 13) % 256
            b = (i * 29) % 256
            lines.append(
                f"\x1b[38;2;{r};{g};{b}m\x1b[48;2;{255-r};{(g//2)};{(b//2)}m"
                f"line {i:06d} truecolor benchmark payload 0123456789abcdef\x1b[0m\r\n"
            )
        specs["truecolor"].write_bytes("".join(lines).encode("ascii"))

    if not specs["unicode"].exists():
        # 40,000 lines of mixed Japanese CJK, ASCII, and Emoji (~4.5 MB)
        lines = []
        sample = "日本語ターミナル性能計測ベンチマーク 🚀✨ KiriTerm 霧/切り 0123456789"
        for i in range(40_000):
            lines.append(f"{i:06d} {sample}\r\n")
        specs["unicode"].write_bytes("".join(lines).encode("utf-8"))

    if not specs["scroll_sgr"].exists():
        # 25,000 lines with mixed attributes (bold, italic, underline, 256-color)
        lines = []
        for i in range(25_000):
            c1 = 16 + (i % 216)
            c2 = 16 + ((i * 5) % 216)
            lines.append(
                f"\x1b[1;38;5;{c1}mBOLD\x1b[0m "
                f"\x1b[3;4;38;5;{c2}mitalic-underline\x1b[0m "
                f"item={i:06d} status=OK latency=0.12ms\r\n"
            )
        specs["scroll_sgr"].write_bytes("".join(lines).encode("ascii"))

    return specs


def wait_dsr(tty_fd: int, timeout: float = 15.0) -> bool:
    """Send DSR (ESC[6n) and wait for the terminal's ESC[row;colR reply.

    This guarantees the terminal has finished consuming and processing every
    byte written prior to the query rather than merely buffering in the kernel
    PTY queue.
    """
    os.write(tty_fd, b"\x1b[6n")
    buf = bytearray()
    deadline = time.perf_counter() + timeout
    while time.perf_counter() < deadline:
        remaining = max(0.01, deadline - time.perf_counter())
        r, _, _ = select.select([tty_fd], [], [], remaining)
        if not r:
            continue
        chunk = os.read(tty_fd, 4096)
        if not chunk:
            break
        buf.extend(chunk)
        if b"\x1b[" in buf and b"R" in buf[buf.rfind(b"\x1b[") :]:
            return True
    return False


def drain_tty(tty_fd: int) -> None:
    while select.select([tty_fd], [], [], 0.01)[0]:
        if not os.read(tty_fd, 4096):
            break


def write_all(fd: int, data: bytes) -> None:
    view = memoryview(data)
    offset = 0
    total = len(view)
    while offset < total:
        n = os.write(fd, view[offset : offset + 65536])
        offset += n


def get_rss_mb(pid: int | None) -> float | None:
    if not pid:
        return None
    try:
        out = subprocess.check_output(["ps", "-o", "rss=", "-p", str(pid)], text=True).strip()
        return round(int(out) / 1024.0, 1)
    except Exception:
        return None


def get_phys_footprint_mb(pid: int | None) -> float | None:
    """Read macOS `footprint` phys_footprint (same metric as Activity Monitor)."""
    if not pid:
        return None
    try:
        out = subprocess.check_output(
            ["footprint", "-p", str(pid)], text=True, stderr=subprocess.DEVNULL
        )
        for line in out.splitlines():
            if "phys_footprint:" in line:
                # Example: "phys_footprint: 42 MB" or "phys_footprint: 42100 KB"
                parts = line.split("phys_footprint:", 1)[1].strip().split()
                val = float(parts[0])
                unit = parts[1].upper() if len(parts) > 1 else "MB"
                if unit == "KB":
                    val /= 1024.0
                elif unit == "GB":
                    val *= 1024.0
                return round(val, 1)
    except Exception:
        pass
    return None


def find_terminal_pid(name_hint: str | None) -> int | None:
    """Locate the enclosing GUI terminal app process for RSS measurement."""
    # iTerm2 spawns shells via a separate small `iTermServer` helper, so look
    # up the main `iTerm2` GUI process directly when benchmarking iTerm2.
    if name_hint and name_hint.lower() == "iterm2":
        try:
            out = subprocess.check_output(["pgrep", "-x", "iTerm2"], text=True).strip()
            if out:
                return int(out.splitlines()[0])
        except Exception:
            pass
    pid = os.getpid()
    seen: set[int] = set()
    while pid > 1 and pid not in seen:
        seen.add(pid)
        try:
            out = subprocess.check_output(
                ["ps", "-o", "ppid=,comm=", "-p", str(pid)], text=True
            ).strip()
            parts = out.split(None, 1)
            ppid = int(parts[0])
            comm = parts[1] if len(parts) > 1 else ""
            base = os.path.basename(comm).lower()
            if name_hint and name_hint.lower() == base:
                return pid
            if base in ("kiriterm", "iterm2", "ghostty", "wezterm-gui", "alacritty"):
                return pid
            pid = ppid
        except Exception:
            break
    return None


def run_benchmark(
    label: str | None,
    runs: int,
    out_path: Path | None,
    term_pid: int | None,
) -> dict:
    fixtures = ensure_fixtures()
    tty_fd = os.open("/dev/tty", os.O_RDWR)
    old_attrs = termios.tcgetattr(tty_fd)

    if term_pid is None:
        term_pid = find_terminal_pid(label)
    rss_before = get_rss_mb(term_pid)
    phys_before = get_phys_footprint_mb(term_pid)

    results: dict[str, dict] = {}
    try:
        tty.setraw(tty_fd)
        # Clear screen & sync once before measuring.
        os.write(tty_fd, b"\x1b[2J\x1b[H")
        drain_tty(tty_fd)
        dsr_ok = wait_dsr(tty_fd, timeout=3.0)

        for key, path in fixtures.items():
            payload = path.read_bytes()
            size_mb = len(payload) / (1024 * 1024)

            # Warmup
            os.write(tty_fd, b"\x1b[2J\x1b[H")
            write_all(tty_fd, payload)
            if dsr_ok:
                wait_dsr(tty_fd)

            samples_ms: list[float] = []
            for _ in range(runs):
                os.write(tty_fd, b"\x1b[2J\x1b[H")
                drain_tty(tty_fd)
                if dsr_ok:
                    wait_dsr(tty_fd)
                t0 = time.perf_counter()
                write_all(tty_fd, payload)
                if dsr_ok:
                    wait_dsr(tty_fd)
                t1 = time.perf_counter()
                samples_ms.append((t1 - t0) * 1000.0)

            med_ms = statistics.median(samples_ms)
            throughput = size_mb / (med_ms / 1000.0) if med_ms > 0 else 0.0
            results[key] = {
                "size_mb": round(size_mb, 2),
                "median_ms": round(med_ms, 1),
                "min_ms": round(min(samples_ms), 1),
                "max_ms": round(max(samples_ms), 1),
                "mb_per_s": round(throughput, 1),
            }
    finally:
        termios.tcsetattr(tty_fd, termios.TCSADRAIN, old_attrs)
        os.write(tty_fd, b"\x1b[0m\x1b[2J\x1b[H")
        os.close(tty_fd)

    rss_after = get_rss_mb(term_pid)
    phys_after = get_phys_footprint_mb(term_pid)
    report = {
        "terminal": label or os.environ.get("TERM_PROGRAM", "unknown"),
        "dsr_sync": dsr_ok,
        "runs": runs,
        "phys_before_mb": phys_before,
        "phys_after_mb": phys_after,
        "rss_before_mb": rss_before,
        "rss_after_mb": rss_after,
        "benchmarks": results,
    }

    if out_path:
        out_path.write_text(json.dumps(report, indent=2))
    else:
        print(json.dumps(report, indent=2))
    return report


def wait_for_file(path: Path, timeout: float = 90.0) -> dict:
    deadline = time.time() + timeout
    while time.time() < deadline:
        if path.exists() and path.stat().st_size > 0:
            try:
                return json.loads(path.read_text())
            except json.JSONDecodeError:
                pass
        time.sleep(0.15)
    raise TimeoutError(f"timed out waiting for benchmark result at {path}")


def bench_kiriterm(script: Path, runs: int, workdir: Path) -> dict:
    out_file = workdir / "kiriterm.json"
    app_bin = Path("/Applications/KiriTerm.app/Contents/MacOS/kiriterm")
    if not app_bin.exists():
        app_bin = Path(__file__).resolve().parent.parent / "target/release/kiriterm"
    proc = subprocess.Popen(
        [
            str(app_bin),
            "--command",
            sys.executable,
            str(script),
            "run",
            "--label",
            "KiriTerm",
            "--runs",
            str(runs),
            "--out",
            str(out_file),
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        return wait_for_file(out_file, timeout=90.0)
    finally:
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.terminate()


def bench_iterm2(script: Path, runs: int, workdir: Path) -> dict:
    out_file = workdir / "iterm2.json"
    # Launch a single temporary iTerm2 window that runs the benchmark and closes itself.
    cmd = (
        f"{sys.executable} {script} run --label iTerm2 --runs {runs} --out {out_file}"
    )
    applescript = f'''
tell application "iTerm"
    create window with default profile command "{cmd}"
end tell
'''
    subprocess.run(["osascript", "-e", applescript], check=True)
    return wait_for_file(out_file, timeout=120.0)


def bench_ghostty(script: Path, runs: int, workdir: Path) -> dict:
    out_file = workdir / "ghostty.json"
    app_bin = Path("/Applications/Ghostty.app/Contents/MacOS/ghostty")
    proc = subprocess.Popen(
        [
            str(app_bin),
            "-e",
            sys.executable,
            str(script),
            "run",
            "--label",
            "Ghostty",
            "--runs",
            str(runs),
            "--out",
            str(out_file),
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        return wait_for_file(out_file, timeout=90.0)
    finally:
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.terminate()


def print_markdown_table(reports: list[dict]) -> None:
    chip = subprocess.check_output(["sysctl", "-n", "machdep.cpu.brand_string"], text=True).strip()
    macos = subprocess.check_output(["sw_vers", "-productVersion"], text=True).strip()
    print(f"\n### Benchmark Results ({chip}, macOS {macos}, median of {reports[0]['runs']} runs, DSR-synced)\n")

    names = [r["terminal"] for r in reports]
    has_speedup = (
        len(reports) >= 2
        and reports[0]["terminal"] == "KiriTerm"
        and reports[1]["terminal"] == "iTerm2"
    )
    cols_header = names + (["Speedup vs iTerm2"] if has_speedup else [])
    header = "| Benchmark | " + " | ".join(cols_header) + " |"
    sep = "|---|" + "|".join(["---:"] * len(cols_header)) + "|"
    print(header)
    print(sep)

    labels = [
        ("ascii", "ASCII flood (120k lines)"),
        ("truecolor", "24-bit Truecolor SGR (40k lines)"),
        ("unicode", "Japanese CJK + Emoji (40k lines)"),
        ("scroll_sgr", "Mixed SGR Attributes (25k lines)"),
    ]
    for key, title in labels:
        size_mb = reports[0]["benchmarks"][key]["size_mb"]
        cols = []
        for r in reports:
            b = r["benchmarks"][key]
            cols.append(f"**{b['median_ms']:.0f} ms** ({b['mb_per_s']:.0f} MB/s)")
        if has_speedup:
            k_ms = reports[0]["benchmarks"][key]["median_ms"]
            i_ms = reports[1]["benchmarks"][key]["median_ms"]
            ratio = i_ms / k_ms if k_ms > 0 else 0.0
            cols.append(f"**{ratio:.1f}x faster**")
        print(f"| {title} ({size_mb:.1f} MB) | " + " | ".join(cols) + " |")

    phys_cols = []
    for r in reports:
        before = r.get("phys_before_mb")
        after = r.get("phys_after_mb")
        if before is not None and after is not None:
            phys_cols.append(f"{before:.0f} MB → {after:.0f} MB")
        else:
            phys_cols.append("n/a")
    if has_speedup:
        phys_cols.append("—")
    print("| Physical Footprint (`footprint`) | " + " | ".join(phys_cols) + " |")

    rss_cols = []
    for r in reports:
        before = r.get("rss_before_mb")
        after = r.get("rss_after_mb")
        if before is not None and after is not None:
            rss_cols.append(f"{before:.0f} MB → {after:.0f} MB")
        else:
            rss_cols.append("n/a")
    if has_speedup:
        rss_cols.append("—")
    print("| Memory RSS (before → after) | " + " | ".join(rss_cols) + " |")


def main() -> None:
    parser = argparse.ArgumentParser(description="KiriTerm terminal benchmark")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_run = sub.add_parser("run", help="Run benchmark inside the current terminal")
    p_run.add_argument("--label", default=None)
    p_run.add_argument("--runs", type=int, default=3)
    p_run.add_argument("--out", type=Path, default=None)
    p_run.add_argument("--pid", type=int, default=None)

    p_cmp = sub.add_parser("compare", help="Compare KiriTerm vs iTerm2 (and optionally Ghostty)")
    p_cmp.add_argument("--runs", type=int, default=3)
    p_cmp.add_argument("--include-ghostty", action="store_true")

    args = parser.parse_args()
    if args.cmd == "run":
        run_benchmark(args.label, args.runs, args.out, args.pid)
    elif args.cmd == "compare":
        ensure_fixtures()
        script = Path(__file__).resolve()
        with tempfile.TemporaryDirectory(prefix="kiriterm-cmp-") as tmp:
            workdir = Path(tmp)
            reports = []
            print("Running KiriTerm benchmark...", flush=True)
            reports.append(bench_kiriterm(script, args.runs, workdir))
            if Path("/Applications/iTerm.app").exists():
                print("Running iTerm2 benchmark...", flush=True)
                reports.append(bench_iterm2(script, args.runs, workdir))
            if args.include_ghostty and Path("/Applications/Ghostty.app").exists():
                print("Running Ghostty benchmark...", flush=True)
                reports.append(bench_ghostty(script, args.runs, workdir))
            print_markdown_table(reports)


if __name__ == "__main__":
    main()
