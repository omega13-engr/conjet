import ConjetCore
import CryptoKit
import XCTest

@testable import ConjetVZ

final class AMD64ApplianceTests: XCTestCase {
    private let fm = FileManager.default
    private let kernel = Data("test kernel".utf8)
    private let image = Data("compressed root".utf8)

    private func fixture() throws -> (ConjetPaths, URL) {
        let home = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        addTeardownBlock { try FileManager.default.removeItem(at: home) }
        let paths = ConjetPaths(home: home)
        try fm.createDirectory(at: paths.qemuInstance, withIntermediateDirectories: true)
        let assets = home.appendingPathComponent(AMD64Appliance.directoryName)
        let bin = assets.appendingPathComponent("bin")
        try fm.createDirectory(at: bin, withIntermediateDirectories: true)
        let tool = bin.appendingPathComponent("limactl")
        try Data("stub".utf8).write(to: tool)
        try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: tool.path)
        try image.write(to: assets.appendingPathComponent(AMD64Appliance.imageName))
        try kernel.write(to: assets.appendingPathComponent(AMD64Appliance.kernelName))
        func sha(_ bytes: Data) -> String {
            SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined()
        }
        let manifest = AMD64Appliance.Manifest(schema: 1, imageSHA256: sha(image), kernelSHA256: sha(kernel))
        try JSONEncoder().encode(manifest).write(to: assets.appendingPathComponent(AMD64Appliance.manifestName))
        return (paths, assets)
    }

    private func downloads() throws -> (ConjetPaths, URL, AMD64Downloads) {
        let (paths, assets) = try fixture()
        func archive(_ kind: String, _ names: Set<String>) throws -> AMD64Downloads.Archive {
            let folder = paths.home.appendingPathComponent(kind)
            var files: [String: String] = [:]
            for name in names {
                let file = folder.appendingPathComponent(name)
                try fm.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
                if name.hasPrefix("share/") {
                    try Data(name.utf8).write(to: file)
                } else {
                    try fm.copyItem(at: assets.appendingPathComponent(name), to: file)
                }
                files[name] = try ConjetRootFSClosureCache.sha256Hex(fileURL: file)
            }
            let zip = paths.home.appendingPathComponent("conjet-3.2.15-amd64-\(kind).zip")
            let result = try ProcessRunner.run("/usr/bin/ditto", ["-c", "-k", "--norsrc", folder.path, zip.path])
            XCTAssertTrue(result.succeeded, result.stderr)
            return try .init(sha256: ConjetRootFSClosureCache.sha256Hex(fileURL: zip),
                             bytes: Int64(Data(contentsOf: zip).count), files: files)
        }
        let pins = try AMD64Downloads(schema: 1, version: "3.2.15",
                                      tools: archive("tools", AMD64Downloads.toolFiles),
                                      guest: archive("guest", AMD64Downloads.guestFiles))
        try JSONEncoder().encode(pins).write(to: paths.home.appendingPathComponent(AMD64Downloads.catalogName))
        return (paths, assets, pins)
    }

    func testDownloadsOnceAndValidatesOfflineCacheAcrossProfiles() throws {
        let (paths, bundle, pins) = try downloads()
        var requests: [String] = []
        let fetch: AMD64Downloads.Fetch = { url, dest, _, _ in
            requests.append(url)
            let name = try XCTUnwrap(URL(string: url)?.lastPathComponent)
            try self.fm.copyItem(at: paths.home.appendingPathComponent(name), to: dest)
        }
        XCTAssertThrowsError(try AMD64Downloads.prepare(paths: paths, bundle: bundle, fetch: nil))
        let result = try AMD64Downloads.prepare(paths: paths, bundle: bundle, fetch: fetch)
        XCTAssertEqual(requests, ["tools", "guest"].map {
            "https://github.com/omega13-engr/conjet/releases/download/conjet-v3.2.15/conjet-3.2.15-amd64-\($0).zip"
        })
        let controller = try XCTUnwrap(result.controller)
        XCTAssertTrue(controller.hasSuffix("/amd64/\(pins.tools.sha256)/bin/limactl"))
        XCTAssertEqual(result.appliance?.directory.lastPathComponent, pins.guest.sha256)
        let other = ConjetPaths(home: paths.rootHome, profileName: "another")
        XCTAssertEqual(try AMD64Downloads.prepare(paths: other, bundle: bundle, fetch: fetch).controller, controller)
        XCTAssertEqual(requests.count, 2)
        try Data("tamper".utf8).write(to: URL(fileURLWithPath: controller))
        XCTAssertThrowsError(try AMD64Downloads.prepare(paths: paths, bundle: bundle, fetch: nil))
    }

    func testDirectDiskUpgradeOnlyDownloadsToolsAndFirmwareNeverDownloads() throws {
        let (paths, bundle, _) = try downloads()
        let boot = try XCTUnwrap(AMD64Appliance.resolve(paths: paths, diskExists: false, bundle: bundle))
        try image.write(to: paths.qemuDisk)
        let legacy = try AMD64Downloads.prepare(paths: paths, bundle: bundle, fetch: { _, _, _, _ in
            XCTFail("Firmware disk requested an asset")
        })
        XCTAssertNil(legacy.controller)
        XCTAssertNil(legacy.appliance)
        try boot.pinNewDisk(paths: paths)
        try kernel.write(to: paths.qemuInstance.appendingPathComponent("kernel"))
        try Data(AMD64Appliance.commandLine.utf8).write(to: paths.qemuInstance.appendingPathComponent("kernel.cmdline"))
        var count = 0
        let upgrade = try AMD64Downloads.prepare(paths: paths, bundle: bundle, fetch: { url, dest, _, _ in
            count += 1
            XCTAssertTrue(url.hasSuffix("-tools.zip"))
            try self.fm.copyItem(at: paths.home.appendingPathComponent("conjet-3.2.15-amd64-tools.zip"), to: dest)
        })
        XCTAssertEqual(count, 1)
        XCTAssertEqual(upgrade.appliance?.manifest, boot.manifest)
        XCTAssertEqual(try AMD64Downloads.prepare(paths: paths, bundle: bundle, fetch: nil).controller, upgrade.controller)
        XCTAssertEqual(try Data(contentsOf: paths.qemuDisk), image)
    }

    func testInvalidOrInterruptedDownloadNeverProvisionsOrFallsBack() throws {
        let (paths, bundle, pins) = try downloads()
        let cache = paths.home.appendingPathComponent("amd64")
        for interrupted in [false, true] {
            XCTAssertThrowsError(try AMD64Downloads.prepare(paths: paths, bundle: bundle, fetch: { _, zip, size, _ in
                try Data(repeating: 0, count: Int(size)).write(to: zip)
                if interrupted { throw CancellationError() }
            }))
            XCTAssertEqual(try fm.contentsOfDirectory(atPath: cache.path), [])
            XCTAssertFalse(try ManagedQEMUDocker.hasDisk(paths: paths))
            XCTAssertNil(try AMD64Appliance.attributes(paths.qemuDirectory.appendingPathComponent(AMD64Appliance.manifestName)))
        }
        let index = paths.home.appendingPathComponent(AMD64Downloads.catalogName)
        let bad = AMD64Downloads(schema: 1, version: "../latest", tools: pins.tools, guest: pins.guest)
        try JSONEncoder().encode(bad).write(to: index)
        XCTAssertThrowsError(try AMD64Downloads.prepare(paths: paths, bundle: bundle, fetch: { _, _, _, _ in
            XCTFail("Invalid version triggered a request")
        }))
    }

    func testDirectBootUsesPinnedPairWithoutCloudInit() throws {
        let (paths, assets) = try fixture()
        XCTAssertNil(try AMD64Appliance.resolve(paths: paths, diskExists: false, bundle: nil))
        let boot = try XCTUnwrap(AMD64Appliance.resolve(paths: paths, diskExists: false, bundle: assets))
        XCTAssertEqual(try AMD64Appliance.controller(paths: paths, bundle: assets),
                       assets.appendingPathComponent("bin/limactl").path)
        let config = ConjetConfig(vmCPUs: 2, memoryMiB: 4096, architecture: "x86_64", vmBackend: .qemu)
        for hybrid in [true, false] {
            let data = try ManagedQEMUDocker.configuration(
                paths: paths, config: config, image: "firmware", usesHybrid: hybrid, appliance: boot)
            let spec = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
            let images = try XCTUnwrap(spec["images"] as? [[String: Any]])
            let kernel = try XCTUnwrap(images.first?["kernel"] as? [String: String])
            XCTAssertEqual(images.first?["digest"] as? String, "sha256:" + boot.manifest.imageSHA256)
            XCTAssertEqual(kernel["digest"], "sha256:" + boot.manifest.kernelSHA256)
            XCTAssertEqual(kernel["cmdline"], AMD64Appliance.commandLine)
            XCTAssertTrue(AMD64Appliance.commandLine.contains("page_reporting.report_delay_ms=150"))
            XCTAssertEqual((spec["firmware"] as? [String: Bool])?["legacyBIOS"], true)
            let seed = try XCTUnwrap(spec["provision"] as? [[String: String]])
            XCTAssertEqual(seed.map { $0["mode"] }, ["data"])
            XCTAssertEqual(seed[0]["content"], hybrid ? "hybrid 512\n" : "tcg\n")
        }
    }

    func testExistingFirmwareDiskIgnoresBundledImageAndController() throws {
        let (paths, assets) = try fixture()
        try image.write(to: paths.qemuDisk)
        XCTAssertNil(try AMD64Appliance.resolve(paths: paths, diskExists: true, bundle: assets))
        XCTAssertNil(try AMD64Appliance.controller(paths: paths, bundle: assets))
        XCTAssertFalse(fm.fileExists(atPath: paths.qemuDirectory.appendingPathComponent(AMD64Appliance.manifestName).path))
        try kernel.write(to: paths.qemuInstance.appendingPathComponent("kernel"))
        XCTAssertThrowsError(try AMD64Appliance.resolve(paths: paths, diskExists: true, bundle: assets))
        XCTAssertEqual(try Data(contentsOf: paths.qemuDisk), image)
    }

    func testRestartRequiresOriginalLocalKernelAndDiskEvenAcrossAppUpgrades() throws {
        let (paths, assets) = try fixture()
        let boot = try XCTUnwrap(AMD64Appliance.resolve(paths: paths, diskExists: false, bundle: assets))
        let pin = boot.manifest
        XCTAssertFalse(fm.fileExists(atPath: paths.qemuDirectory.appendingPathComponent(AMD64Appliance.manifestName).path))
        try boot.pinNewDisk(paths: paths)
        XCTAssertThrowsError(try boot.pinNewDisk(paths: paths))
        XCTAssertThrowsError(try AMD64Appliance.resolve(paths: paths, diskExists: false, bundle: assets))
        try image.write(to: paths.qemuDisk)
        let local = paths.qemuInstance.appendingPathComponent("kernel")
        let cmdline = paths.qemuInstance.appendingPathComponent("kernel.cmdline")
        XCTAssertThrowsError(try AMD64Appliance.resolve(paths: paths, diskExists: true, bundle: assets))
        try kernel.write(to: local)
        try Data(AMD64Appliance.commandLine.utf8).write(to: cmdline)
        try Data("different image".utf8).write(to: assets.appendingPathComponent(AMD64Appliance.imageName))
        XCTAssertEqual(try AMD64Appliance.resolve(paths: paths, diskExists: true, bundle: assets)?.manifest, pin)
        try Data("modified".utf8).write(to: local)
        XCTAssertThrowsError(try AMD64Appliance.resolve(paths: paths, diskExists: true, bundle: assets))
        try kernel.write(to: local)
        try Data("init=/bin/sh".utf8).write(to: cmdline)
        XCTAssertThrowsError(try AMD64Appliance.resolve(paths: paths, diskExists: true, bundle: assets))
        XCTAssertEqual(try Data(contentsOf: paths.qemuDisk), image)
    }

    func testLegacyLayoutRemainsAvailableForLimaMigration() throws {
        let (paths, assets) = try fixture()
        let disk = paths.qemuInstance.appendingPathComponent("diffdisk")
        try image.write(to: disk)
        XCTAssertNil(try AMD64Appliance.resolve(paths: paths, diskExists: false, bundle: assets))
        XCTAssertNil(try AMD64Appliance.controller(paths: paths, bundle: assets))
        XCTAssertEqual(try Data(contentsOf: disk), image)
    }

    func testRejectsCorruptImageAndSymlinkBeforePinning() throws {
        let (paths, assets) = try fixture()
        let root = assets.appendingPathComponent(AMD64Appliance.imageName)
        try kernel.write(to: root)
        XCTAssertThrowsError(try AMD64Appliance.resolve(paths: paths, diskExists: false, bundle: assets))
        try fm.removeItem(at: root)
        let replacement = assets.appendingPathComponent("other")
        try image.write(to: replacement)
        try fm.createSymbolicLink(at: root, withDestinationURL: replacement)
        XCTAssertThrowsError(try AMD64Appliance.resolve(paths: paths, diskExists: false, bundle: assets))
        XCTAssertFalse(fm.fileExists(atPath: paths.qemuDirectory.appendingPathComponent(AMD64Appliance.manifestName).path))
    }

    func testSeedCarriesPathsAsData() throws {
        let target = "/Users/guest/space $(touch nope)"
        let seed = try AMD64Appliance.bootData(
            mounts: [["location": "/src", "mountPoint": target, "writable": false]],
            hybrid: true, memoryMiB: 4096)
        XCTAssertFalse(seed.contains("touch"))
        let parts = seed.split(separator: "\n")[1].split(separator: " ")
        XCTAssertEqual(parts[2], "ro")
        XCTAssertEqual(Data(base64Encoded: String(parts[3])), Data(target.utf8))
        XCTAssertThrowsError(try AMD64Appliance.bootData(
            mounts: [["location": "/src", "mountPoint": "/src\ntcg", "writable": true]],
            hybrid: false, memoryMiB: 4096))
    }

    func testMenuBarAndMainAppShareAssets() {
        let app = "/Applications/Conjet.app/Contents"
        let helper = app + "/Library/LoginItems/Conjet Menu Bar.app/Contents"
        func assets(_ bundle: String) -> String {
            AMD64Appliance.directory(for: URL(fileURLWithPath: bundle + "/Resources/ConjetTools/conjetd")).path
        }
        XCTAssertEqual(assets(helper), assets(app))
    }
}
