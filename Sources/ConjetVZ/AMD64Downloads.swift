import ConjetCore
import Darwin
import Foundation

/// The signed app supplies the pins. Only full-system x86_64 startup can fetch
/// assets. The cache is shared by profiles, never by different Conjet homes.
struct AMD64Downloads: Codable {
    struct Archive: Codable {
        let sha256: String
        let bytes: Int64
        let files: [String: String]

        func valid(names: Set<String>) -> Bool {
            (1...(512 << 20)).contains(bytes) && AMD64Appliance.validSHA256(sha256)
                && Set(files.keys) == names && files.values.allSatisfy(AMD64Appliance.validSHA256)
        }

        func verify(_ directory: URL) throws {
            try AMD64Appliance.check(directory, limit: 0, directory: true)
            for (name, digest) in files {
                let file = directory.appendingPathComponent(name)
                var parent = directory
                for part in name.split(separator: "/").dropLast() {
                    parent.appendPathComponent(String(part), isDirectory: true)
                    try AMD64Appliance.check(parent, limit: 0, directory: true)
                }
                try AMD64Appliance.check(file, limit: bytes)
                guard try ConjetRootFSClosureCache.sha256Hex(fileURL: file) == digest else {
                    throw ConjetError.decoding("Invalid cached Conjet Core AMD64 file \(name)")
                }
            }
        }
    }

    static let catalogName = "amd64-downloads.json"
    static let toolFiles: Set<String> = [
        "bin/limactl", "share/lima/LICENSE", "share/lima/NOTICE", "share/lima/lima-guestagent.Linux-x86_64",
    ]
    static let guestFiles: Set<String> = [
        AMD64Appliance.manifestName, AMD64Appliance.imageName, AMD64Appliance.kernelName,
    ]
    let schema: Int
    let version: String
    let tools: Archive
    let guest: Archive
    typealias Fetch = (String, URL, Int64, () throws -> Void) throws -> Void

    static func prepare(
        paths: ConjetPaths, bundle: URL? = AMD64Appliance.bundledDirectory,
        fetch: Fetch?, progress: (String) -> Void = { _ in }, checkCancellation: () throws -> Void = {}
    ) throws -> (controller: String?, appliance: AMD64Appliance?) {
        let disk = try ManagedQEMUDocker.hasDisk(paths: paths)
        let existing = try AMD64Appliance.resolve(paths: paths, diskExists: disk, bundle: nil)
        if existing == nil, try AMD64Appliance.hasExistingStorage(paths: paths) {
            return (nil, nil) // Preserve the firmware controller and disk together.
        }
        guard let index = bundle?.deletingLastPathComponent().appendingPathComponent(catalogName),
              try AMD64Appliance.attributes(index) != nil else {
            // Standalone development builds can still use a local distribution.
            return try (AMD64Appliance.controller(paths: paths, bundle: bundle),
                        existing ?? AMD64Appliance.resolve(paths: paths, diskExists: disk, bundle: bundle))
        }
        try AMD64Appliance.check(index, limit: 16 << 10)
        let pins = try JSONDecoder().decode(Self.self, from: Data(contentsOf: index))
        guard pins.schema == 1, pins.version.wholeMatch(of: /[0-9]+\.[0-9]+\.[0-9]+/) != nil,
              pins.tools.valid(names: toolFiles), pins.guest.valid(names: guestFiles) else {
            throw ConjetError.decoding("Invalid Conjet Core AMD64 download catalog")
        }
        let cache = paths.rootHome.appendingPathComponent("amd64", isDirectory: true)
        if fetch != nil { try makePrivateDirectory(cache) }
        try AMD64Appliance.check(cache, limit: 0, directory: true)
        func install(_ archive: Archive, _ kind: String) throws -> URL {
            try checkCancellation()
            let destination = cache.appendingPathComponent(archive.sha256, isDirectory: true)
            if try AMD64Appliance.attributes(destination) != nil {
                try archive.verify(destination)
                return destination
            }
            guard let fetch else { throw ConjetError.unavailable("Start the AMD64 profile to cache its tools") }
            let stage = cache.appendingPathComponent(UUID().uuidString, isDirectory: true)
            try makePrivateDirectory(stage)
            defer { try? FileManager.default.removeItem(at: stage) }
            let zip = stage.appendingPathComponent("download.zip")
            let folder = stage.appendingPathComponent("contents", isDirectory: true)
            let url = "https://github.com/omega13-engr/conjet/releases/download/conjet-v\(pins.version)/"
                + "conjet-\(pins.version)-amd64-\(kind).zip"
            progress("Downloading Conjet Core AMD64 \(kind) (\(archive.bytes / 1_000_000) MB)")
            try fetch(url, zip, archive.bytes, checkCancellation)
            try checkCancellation()
            try AMD64Appliance.check(zip, limit: archive.bytes)
            guard try AMD64Appliance.attributes(zip)?.st_size == archive.bytes,
                  try ConjetRootFSClosureCache.sha256Hex(fileURL: zip) == archive.sha256 else {
                throw ConjetError.decoding("Conjet Core AMD64 \(kind) download failed verification")
            }
            try makePrivateDirectory(folder)
            guard try ProcessRunner.run("/usr/bin/ditto", ["-x", "-k", zip.path, folder.path],
                                        timeoutSeconds: 60).succeeded else {
                throw ConjetError.filesystem("Cannot extract Conjet Core AMD64 \(kind)")
            }
            try archive.verify(folder)
            try checkCancellation()
            // Concurrent starts may finish in either order. Never replace a
            // directory another profile might already be executing from.
            if renamex_np(folder.path, destination.path, UInt32(RENAME_EXCL)) != 0 {
                guard errno == EEXIST else { throw ConjetError.filesystem("Cannot cache AMD64 \(kind)") }
                try archive.verify(destination)
            }
            return destination
        }
        let tools = try install(pins.tools, "tools")
        guard let controller = try AMD64Appliance.controller(paths: paths, bundle: tools) else {
            throw ConjetError.unavailable("The AMD64 controller is unavailable")
        }
        if let existing { return (controller, existing) }
        let guest = try install(pins.guest, "guest")
        guard let appliance = try AMD64Appliance.resolve(paths: paths, diskExists: false, bundle: guest) else {
            throw ConjetError.unavailable("The AMD64 guest is unavailable")
        }
        return (controller, appliance)
    }

    static func download(_ url: String, _ file: URL, _ size: Int64, _ checkCancellation: () throws -> Void) throws {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/curl")
        process.arguments = [
            "-q", "--fail", "--silent", "--show-error", "--location", "--proto", "=https", "--proto-redir",
            "=https", "--connect-timeout", "20", "--max-time", "900", "--max-filesize", String(size),
            "--output", file.path, url,
        ]
        process.standardInput = FileHandle.nullDevice
        try process.run()
        while process.isRunning {
            do { try checkCancellation() } catch {
                process.terminate()
                process.waitUntilExit()
                throw error
            }
            Thread.sleep(forTimeInterval: 0.1)
        }
        guard process.terminationStatus == 0 else {
            throw ConjetError.unavailable("Could not download \(url) (curl \(process.terminationStatus)). Retry start.")
        }
    }
}
