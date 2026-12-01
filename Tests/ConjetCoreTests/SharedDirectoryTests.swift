import ConjetCore
import XCTest

final class SharedDirectoryTests: XCTestCase {
    func testSharedDirectoriesPersistCanonicalPathsAndPermissions() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let folder = root.appendingPathComponent("migrations # \"quoted\" \\ folder")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let link = root.appendingPathComponent("alias")
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: folder)
        let paths = ConjetPaths(home: root.appendingPathComponent("home"))
        var config = ConjetConfig.default
        config.sharedDirectories = [.init(path: link.path, readOnly: true)]
        try config.save(paths: paths)
        let loaded = try ConjetConfig.loadOrCreate(paths: paths)
        XCTAssertEqual(loaded.sharedDirectories, [.init(path: folder.resolvingSymlinksInPath().path, readOnly: true)])
        XCTAssertEqual(try JSONDecoder().decode(ConjetConfig.self, from: JSONEncoder().encode(loaded)), loaded)
        // Offline removable folders remain visible after loading.
        try FileManager.default.removeItem(at: folder)
        XCTAssertEqual(try ConjetConfig.loadOrCreate(paths: paths), loaded)
    }

    func testSharedDirectoriesRejectRootMissingRelativeAndDuplicates() throws {
        for path in ["/", "/Users/..", "relative", "/nonexistent-conjet-\(UUID().uuidString)"] {
            XCTAssertThrowsError(try ConjetSharedDirectory(path: path, readOnly: true).validated())
        }
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        let entry = ConjetSharedDirectory(path: root.path, readOnly: true)
        XCTAssertThrowsError(try ConjetSharedDirectory.validated([entry, entry]))
        XCTAssertEqual(try ConjetSharedDirectory.validated([entry]).count, 1)
    }

    func testSharedDirectoriesDefaultEmptyAndRejectMalformedTables() throws {
        XCTAssertEqual(try ConjetConfig.parseTOML("").sharedDirectories, [])
        for text in ["[[shared_directories]]\nread_only = true", "[[shared_directories]]\npath = \"/\"", "[shared_directories]\npath = \"/tmp\""] {
            XCTAssertThrowsError(try ConjetConfig.parseTOML(text))
        }
        let config = try ConjetConfig.parseTOML("[[shared_directories]]\npath = \"/offline/migrations\"\nread_only = false")
        XCTAssertEqual(config.sharedDirectories, [.init(path: "/offline/migrations", readOnly: false)])
    }
}
