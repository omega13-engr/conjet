#!/usr/bin/env python3
"""Export a staged Conjet.app using Xcode automatic Developer ID signing."""
import argparse
import datetime
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
TEAM = "239LH9W975"
ORGANIZATION = "CodeChum Software Solutions Inc."
SCRATCH = Path("/Volumes/ExternalSSD/dev_workspace/tmp")


def run(*args):
    subprocess.run(args, check=True)


def verify(app, team):
    run("/usr/bin/codesign", "--verify", "--deep", "--strict", app)
    for path in app.rglob("*"):
        if path.is_symlink() or not path.is_file():
            continue
        with path.open("rb") as stream:
            magic = stream.read(4).hex()
        if magic not in {"cffaedfe", "feedfacf", "cafebabe", "cafebabf", "bebafeca", "bfbafeca"}:
            continue
        sig = subprocess.check_output(["/usr/bin/codesign", "-dvv", path],
                                      stderr=subprocess.STDOUT, text=True)
        if (f"TeamIdentifier={team}" not in sig.splitlines()
                or f"Authority=Developer ID Application: {ORGANIZATION} ({team})" not in sig.splitlines()
                or "runtime" not in sig or "Timestamp=" not in sig):
            raise ValueError(f"Expected Developer ID Application: {ORGANIZATION} ({team}), timestamp and hardened runtime on {path}")
        payload = subprocess.check_output(["/usr/bin/codesign", "-d", "--entitlements", ":-", path],
                                          stderr=subprocess.DEVNULL)
        entitlements = plistlib.loads(payload) if payload else {}
        if entitlements.get("com.apple.security.get-task-allow"):
            raise ValueError(f"Debug entitlement in exported executable: {path}")
        if path.name == "Conjet Core":
            for capability in ("hypervisor", "virtualization"):
                if entitlements.get("com.apple.security." + capability) is not True:
                    raise ValueError(f"Missing {capability} entitlement: {path}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("app", type=Path, help="existing staged native Conjet.app")
    parser.add_argument("--output", type=Path, default=ROOT / "dist/cloud-signed",
                        help="new directory for the verified export")
    args = parser.parse_args()
    app, output = args.app.resolve(), args.output.resolve()
    if output.exists() or app == output or app in output.parents:
        parser.error("output must be a new directory outside the input app")
    with (app / "Contents/Info.plist").open("rb") as stream:
        info = plistlib.load(stream)
    core = app / "Contents/Resources/ConjetTools/ConjetCoreVMM"
    if (app.name != "Conjet.app" or info["CFBundleIdentifier"] != "dev.conjet.app"
            or not (core / "Conjet Core").is_file() or not (core / "NativeCore").is_dir()):
        parser.error("input must be a staged native Conjet.app with bundled Core assets")
    run("/usr/bin/codesign", "--verify", "--deep", "--strict", app)
    with tempfile.TemporaryDirectory(prefix="conjet-cloud-sign-", dir=SCRATCH) as temp:
        work = Path(temp)
        archive = work / "Conjet.xcarchive"
        apps = archive / "Products/Applications"
        apps.mkdir(parents=True)
        run("/usr/bin/ditto", app, apps / app.name)
        metadata = dict(ArchiveVersion=2, Name="Conjet", SchemeName="Conjet",
                        CreationDate=datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None),
                        ApplicationProperties=dict(ApplicationPath="Applications/Conjet.app",
                                                   **{key: info[key] for key in (
                                                       "CFBundleIdentifier", "CFBundleShortVersionString",
                                                       "CFBundleVersion")}))
        (archive / "Info.plist").write_bytes(plistlib.dumps(metadata))
        options = work / "ExportOptions.plist"
        options.write_bytes(plistlib.dumps(dict(method="developer-id", signingStyle="automatic",
                                                teamID=TEAM, destination="export")))
        export = work / "export"
        run("/usr/bin/xcrun", "xcodebuild", "-exportArchive", "-archivePath", archive,
            "-exportPath", export, "-exportOptionsPlist", options, "-allowProvisioningUpdates")
        verify(export / app.name, TEAM)
        output.parent.mkdir(parents=True, exist_ok=True)
        output.mkdir()
        try:
            run("/usr/bin/ditto", export / app.name, output / app.name)
            verify(output / app.name, TEAM)
        except BaseException:
            shutil.rmtree(output)
            raise
        print(output / app.name)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        sys.exit(f"Conjet signing failed: {error}")
