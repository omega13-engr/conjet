"""Run the diskless x86_64 guest on macOS. Supply a trusted QEMU binary, kernel and initramfs."""

import argparse
import ctypes
import json
import os
import select
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path
from statistics import median

LIB = ctypes.CDLL(None, use_errno=True)
PROC_PIDTASKINFO = 4


def resident(pid):
    # proc_taskinfo starts with virtual_size and resident_size (uint64_t).
    info = (ctypes.c_uint64 * 24)()
    if LIB.proc_pidinfo(pid, PROC_PIDTASKINFO, 0, info, ctypes.sizeof(info)) < 16:
        return None
    return info[1] / (1024 * 1024)


def group_alive(pid):
    try:
        os.killpg(pid, 0)
    except ProcessLookupError:
        return False
    return True


def boot(args, workload, hybrid, *, previous=False, reference=False):
    start = time.monotonic()
    deadline = start + 15
    stop_at = deadline - (0.8 if workload == "heavy" else 2)
    tuned = hybrid and not previous
    powerdown = workload == "powerdown"
    lists_only = previous and args.compare_page_lists
    mode = " hybrid" if tuned else " lists" if lists_only else ""
    cmd = [
        args.compare_build if reference else args.qemu,
        "-accel",
        f"tcg,thread=multi,tb-size=128,hybrid={'on' if hybrid else 'off'}",
        "-machine",
        "q35,vmport=off",
        "-cpu",
        "Nehalem",
        "-smp",
        "2",
        "-m",
        "4096",
        "-device",
        "virtio-balloon-pci,free-page-reporting=on,deflate-on-oom=on",
        "-display",
        "none",
        "-nic",
        "none",
        "-no-reboot",
        "-serial",
        "stdio",
        "-monitor",
        "none",
        "-kernel",
        args.kernel,
        "-initrd",
        args.initrd,
        "-append",
        f"console=ttyS0 quiet panic=-1 -- {workload}{mode}",
    ]
    result = {"workload": workload, "hybrid": hybrid, "tuned": tuned, "timeout": False, "peak_mib": 0}
    result["fraction"] = 256 if tuned or lists_only else 0
    result["order"] = 5 if tuned else 9
    if reference:
        result["reference_build"] = True
    if powerdown:
        control, monitor = socket.socketpair()
        cmd.extend(["-chardev", f"socket,id=control,fd={monitor.fileno()}"])
        cmd.extend(["-object", "monitor-qmp,id=qmp,chardev=control"])
    log = bytearray()
    try:
        child = subprocess.Popen(
            cmd,
            stdin=subprocess.DEVNULL,
            pass_fds=(monitor.fileno(),) if powerdown else (),
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            start_new_session=True,
            env={"PATH": "/usr/bin:/bin"},
        )
    except BaseException:
        if powerdown:
            monitor.close()
            control.close()
        raise
    try:
        if powerdown:
            monitor.close()
            control.settimeout(max(0, stop_at - time.monotonic()))
            control.sendall(b'{"execute":"qmp_capabilities"}\n')
        tail = b""
        while True:
            remaining = stop_at - time.monotonic()
            if remaining <= 0:
                result["timeout"] = True
                break
            readable, _, _ = select.select([child.stdout], [], [], min(remaining, 0.035))
            rss = resident(child.pid)
            if rss is not None:
                result["peak_mib"] = max(result["peak_mib"], rss)
            if not readable:
                continue
            chunk = os.read(child.stdout.fileno(), 65536)
            if not chunk:
                try:
                    child.wait(timeout=max(0, stop_at - time.monotonic()))
                except subprocess.TimeoutExpired:
                    result["timeout"] = True
                break
            log.extend(chunk)
            if len(log) > 1024 * 1024:
                break
            *lines, tail = (tail + chunk).split(b"\n")
            for line in lines:
                at = time.monotonic() - start
                if line.strip() == b"CPU_START":
                    result["boot_s"] = at
                    if powerdown:
                        control.settimeout(max(0, stop_at - time.monotonic()))
                        control.sendall(b'{"execute":"system_powerdown"}\n')
                elif line.startswith(b"CPU_END ") and "boot_s" in result:
                    result["cpu_s"] = at - result["boot_s"]
                elif powerdown and line.startswith(b"POWERDOWN_TICKS "):
                    # The pinned QEMU Nehalem model uses a 1 GHz TSC.
                    ticks = line.split()[-1]
                    if ticks.isdigit():
                        result["tsc_s"] = int(ticks) / 1e9
                elif (
                    line.strip()
                    in (b"MEM_READY", b"MEM_RELEASED", b"MEM_IDLE", b"MEM_RELEASED_2", b"MEM_IDLE_2")
                    and rss is not None
                ):
                    result[line.strip().decode()] = rss
    except TimeoutError:
        result["timeout"] = True
    finally:
        if powerdown:
            control.close()
        child.stdout.close()
        for sig, reserve in [(signal.SIGTERM, 0.5), (signal.SIGKILL, 0.1)]:
            child.poll()
            if not group_alive(child.pid):
                break
            try:
                os.killpg(child.pid, sig)
            except ProcessLookupError:
                break
            while time.monotonic() < deadline - reserve:
                child.poll()
                if not group_alive(child.pid):
                    break
                time.sleep(0.01)
        result["cleanup"] = child.poll() is not None and not group_alive(child.pid)
        result["wall_s"] = time.monotonic() - start

    markers = [b"ONLINE 0-1", b"GUEST_OK", b"Power down"]
    if hybrid:
        markers += [b"hvdbt: the engine takes over", b"hvdbt: vCPU 1 joins"]
    transition = b"hvdbt: powerdown on TCG after translation flush"
    if powerdown:
        markers.append(transition)
    markers += [f"PCP {result['fraction']}".encode(), f"ORDER {result['order']}".encode()]
    if workload in ("memory", "heavy"):
        markers += [b"hvdbt: reclaimed reported RAM", b"MEM_REUSED"]
        if workload == "heavy":
            markers += [b"MEM_LIVE_OK 1", b"MEM_LIVE_OK 2"]
        meets_target = "MEM_READY" in result
        for suffix in ("", "_2") if workload == "heavy" else ("",):
            released, idle = "MEM_RELEASED" + suffix, "MEM_IDLE" + suffix
            if released in result and idle in result:
                result["rss_drop_mib" + suffix] = result[released] - result[idle]
            meets_target &= result.get("rss_drop_mib" + suffix, 0) >= 384 * 0.9
    else:
        markers.append(b"CPU_END 365596" if workload == "one" else b"CPU_END 731192")
        meets_target = result.get("cpu_s", 0) > 0
        if powerdown:
            # Allow for host scheduling and serial delivery, reject clock jumps.
            meets_target = (
                meets_target and result.get("tsc_s", 0) > 0 and abs(result["tsc_s"] - result["cpu_s"]) < 0.5
            )
    passed = (
        result["cleanup"]
        and log.count(transition) == int(powerdown)
        and (not powerdown or log.find(b"CPU_START") < log.find(transition) < log.find(b"CPU_END"))
        and not result["timeout"]
        and child.returncode == 0
        and result["wall_s"] < 15
        and all(marker in log for marker in markers)
        and not any(
            error in log
            for error in (
                b"monitor fault",
                b"staying on TCG",
                b"failed to report alive",
                b"cannot detach reported RAM",
                b"failed to restore reported RAM",
                b"failed to remap reported RAM",
            )
        )
        and (hybrid or b"hvdbt:" not in log)
        and meets_target
    )
    print(json.dumps(dict(result, passed=passed)), flush=True)
    if not passed:
        sys.stderr.buffer.write(log[-2000:])
        raise SystemExit(1)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("qemu", "kernel", "initrd"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--pairs", type=int, default=1, help="pairs per CPU workload")
    parser.add_argument("--memory", type=int, default=1, help="independent memory boots")
    parser.add_argument("--heavy", type=int, default=0, help="boots with two releases and live data")
    parser.add_argument("--powerdown", type=int, default=0, help="request host poweroff during two-CPU work")
    parser.add_argument(
        "--compare-build", type=Path, help="also time an older Hybrid binary with identical tuning"
    )
    control = parser.add_mutually_exclusive_group()
    control.add_argument(
        "--compare-previous", action="store_true", help="also time Hybrid with guest defaults"
    )
    control.add_argument(
        "--compare-page-lists", action="store_true", help="also time Hybrid with fraction 256 and order 9"
    )
    args = parser.parse_args()
    counts = (args.pairs, args.memory, args.heavy, args.powerdown)
    if min(counts) < 0 or not any(counts):
        parser.error("choose non-negative counts and at least one case")
    missed = 0
    controls = []
    if args.compare_previous or args.compare_page_lists:
        controls.append("previous")
    if args.compare_build:
        controls.append("reference")
    comparisons = {}
    for sample in range(args.pairs):
        for workload in ("one", "two"):
            order = ["tcg", "hybrid", *controls]
            if sample % 2:
                order.reverse()
            runs = {}
            for name in order:
                runs[name] = boot(
                    args, workload, name != "tcg", previous=name == "previous", reference=name == "reference"
                )
            for name in controls:
                comparisons.setdefault((workload, name), []).append((runs[name], runs["hybrid"]))
            ratio = runs["tcg"]["cpu_s"] / runs["hybrid"]["cpu_s"]
            pair = {"pair": sample + 1, "workload": workload, "speedup": ratio, "passed": ratio >= 3}
            print(json.dumps(pair), flush=True)
            if ratio < 3:
                missed += 1
    for (workload, name), timings in comparisons.items():
        for metric in ("boot_s", "cpu_s"):
            before = median(old[metric] for old, _ in timings)
            after = median(new[metric] for _, new in timings)
            passed = after <= before * 1.03
            summary = {
                "workload": workload,
                "control": name,
                "median": metric,
                "previous": before,
                "tuned": after,
                "passed": passed,
            }
            print(json.dumps(summary), flush=True)
            if not passed:
                missed += 1
    for _ in range(args.memory):
        boot(args, "memory", True)
    for _ in range(args.heavy):
        boot(args, "heavy", True)
    for _ in range(args.powerdown):
        boot(args, "powerdown", True)
    if missed:
        raise SystemExit(f"{missed} CPU speedup or Hybrid timing checks failed")


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    signal.signal(signal.SIGHUP, lambda *_: sys.exit(129))
    main()
