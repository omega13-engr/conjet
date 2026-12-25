"""Run the native checks against the pinned, patched HybridHypervisor release build."""

import argparse
import re
import subprocess
import tempfile
from pathlib import Path


def monitor_functions(source):
    for name in ("view_lookup", "verw_read", "kernel_verw"):
        start = re.search(rf"^static (?:u64|bool) {name}\(", source, re.MULTILINE)
        if not start:
            raise ValueError(f"missing monitor routine {name}")
        yield source[start.start() : source.index("\n}", start.end()) + 2]


def check(engine, work):
    tests = Path(__file__).parent / "translation"
    source = engine / "Sources/CEngine"
    objects = sorted((engine / ".build/release/CEngine.build").glob("*.c.o"))
    if not objects:
        raise FileNotFoundError(
            "Build the patched engine with ./build.sh release --library-only first"
        )
    monitor = engine / "Monitor"
    functions = monitor_functions((monitor / "monitor.c").read_text())
    (work / "monitor.inc").write_text("\n".join(functions))
    stub = (monitor / "vectors.s").read_text()
    (mask,) = re.findall(r"^\.set HASH_MASK,\s*(0x\w+)", stub, re.MULTILINE)
    clang = [
        "xcrun",
        "clang",
        "-march=armv8.5-a+crc",
        "-O2",
        "-Wall",
        "-Wextra",
        "-Werror",
    ]
    includes = ["-I", source, "-I", source / "include", "-I", work]
    translate = work / "translate"
    subprocess.run(
        [
            *clang,
            *includes,
            f"-DHASH_MASK={mask}",
            tests / "translate.c",
            *objects,
            "-o",
            translate,
        ],
        check=True,
    )
    # The translator is initialized once per process. Check each pair of
    # CPU feature settings independently, including enabled and disabled.
    for mode in range(3):
        subprocess.run([translate, str(mode)], stdout=subprocess.DEVNULL, check=True)
    assembly = work / "popcnt.s"
    with assembly.open("wb") as output:
        subprocess.run([translate, "3"], stdout=output, check=True)
    print("PASS view lookup, descriptor checks, decode, and fallback")
    verify = work / "verify"
    subprocess.run([*clang, tests / "popcnt.c", assembly, "-o", verify], check=True)
    subprocess.run([verify], check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "engine", type=Path, help="Patched Source/HybridHypervisor directory"
    )
    with tempfile.TemporaryDirectory() as temp:
        check(parser.parse_args().engine, Path(temp))
